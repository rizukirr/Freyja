//! Driving the tool-calling loop.

mod budget;
mod cancel;
mod conversation;
mod cost;
mod hook;
mod inbox;
#[cfg(feature = "tracing")]
mod otel;
pub(crate) mod repair;
mod run;
mod shorten;
mod skill;
mod summary;
mod team;
mod tool;
#[cfg(feature = "tracing")]
mod tracing;

pub use budget::Budget;
pub use cancel::Cancel;
pub use conversation::{Asking, Compact, Conversation, Resuming, Sending};
pub use cost::Cost;
pub use hook::{Flow, Hook};
pub use inbox::Inbox;
pub use team::Team;
pub use tool::AgentTool;
#[cfg(feature = "tracing")]
pub use tracing::Tracing;

use crate::{
    Context, Dialect, Error, GenerateRequest, Message, ReasoningEffort, ResponseFormat, Storage,
    StreamEvent, Tool, ToolChoice, ToolDefinition, Usage,
};
use serde_json::Value;
use std::sync::Arc;

/// The closure an [`Agent`] consults before running a tool.
type GuardFn = dyn Fn(&ToolCall, &Context) -> Decision + Send + Sync;

/// Runs the tool-calling loop against a set of tools.
///
/// `Agent` holds configuration only. The transcript belongs to the caller, so
/// one `Agent` can serve any number of conversations at once.
///
/// `previous_response_id` is deliberately unreachable from here: it means the
/// vendor holds the conversation, and an `Agent` run holds it in the caller's
/// vector, so setting both would give one run two disagreeing transcripts.
/// `metadata` is simply not exposed yet, and adding it later breaks nothing.
#[derive(Clone)]
pub struct Agent {
    model: Arc<dyn crate::Model>,
    tools: Vec<Arc<dyn Tool>>,
    definitions: Vec<ToolDefinition>,
    skills: Vec<Arc<skill::Skill>>,
    template: GenerateRequest,
    max_turns: usize,
    guard: Option<Arc<GuardFn>>,
    hooks: Vec<Arc<dyn crate::Hook>>,
    system: Option<String>,
    memory: Option<Arc<dyn crate::Memory>>,
    token_budget: Option<u64>,
    output_limits: shorten::Limits,
    summarize: Option<summary::Setting>,
    /// The members a team lets this agent hand the conversation to.
    pub(crate) transfers: Vec<String>,
}

/// What one turn of a [`Conversation`] produced.
///
/// The transcript is not here: sending a turn extends the caller's storage in
/// place.
///
/// More fields may be added later.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Run {
    /// The final assistant text, empty when the loop ended without one.
    pub answer: String,
    /// Why the loop stopped.
    pub stop: StopReason,
    /// Token usage summed across every turn.
    pub usage: Usage,
    /// How many requests this run made.
    pub turns: usize,
    /// The team member that gave the final answer, `None` outside a team.
    pub agent: Option<String>,
    /// The model that answered, named in a parse error.
    pub(crate) endpoint: Arc<str>,
}

impl Run {
    /// The answer deserialized into `T`.
    ///
    /// The companion to [`Agent::response_format`]: with
    /// [`ResponseFormat::of`] the model answers in the shape of `T`, and this
    /// hands back a `T` instead of text.
    ///
    /// ```no_run
    /// # async fn run(client: freyja::Client) -> Result<(), freyja::Error> {
    /// use freyja::{Agent, ResponseFormat};
    /// use schemars::JsonSchema;
    /// use serde::Deserialize;
    ///
    /// #[derive(Deserialize, JsonSchema)]
    /// struct Invoice {
    ///     number: String,
    ///     total_cents: u64,
    /// }
    ///
    /// let agent = Agent::new(client).response_format(ResponseFormat::of::<Invoice>());
    /// let run = agent.ask("Invoice 42 comes to $12.50. Extract it.").await?;
    /// let invoice: Invoice = run.parse()?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::OutputMismatch`] when the answer is not a `T`. It keeps the
    /// answer's text, and is flagged `truncated` when the run stopped with
    /// [`StopReason::Incomplete`], since a cut-off answer is the usual cause
    /// and a larger [`Agent::max_tokens`] the usual fix.
    pub fn parse<T: serde::de::DeserializeOwned>(&self) -> Result<T, Error> {
        serde_json::from_str(&self.answer).map_err(|error| Error::OutputMismatch {
            endpoint: self.endpoint.clone(),
            message: error.to_string(),
            text: self.answer.clone(),
            truncated: self.stop == StopReason::Incomplete,
        })
    }
}

/// One thing that happened during [`Sending::stream`], as it
/// happens.
///
/// The enum is `#[non_exhaustive]`: match with a trailing `_ => {}` arm.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    /// Something the model streamed, exactly as [`Model::stream`](crate::Model::stream) yields it.
    /// A tool call arrives here as [`StreamEvent::ToolCall`], before it runs.
    Model(StreamEvent),
    /// A tool is about to run.
    ///
    /// Sent when the call gets its turn, so one waiting for other calls to
    /// finish is not reported yet. A call that runs no tool, because it was
    /// denied, stopped or names no tool, gets only a
    /// [`AgentEvent::ToolResult`].
    ToolStart {
        /// The id of the call, which its [`AgentEvent::ToolResult`] repeats.
        id: String,
        /// The tool that runs.
        name: String,
        /// The model's raw JSON arguments.
        arguments: String,
    },
    /// A tool finished.
    ///
    /// Sent as soon as this call finishes, while other calls of the same turn
    /// may still run, so the order is the one they finish in. The model gets
    /// every result of the turn at once, in the order it requested them. A
    /// denied or failed call is reported too, with the text the model will
    /// see.
    ToolResult {
        /// The id of the call this answers.
        id: String,
        /// The tool that ran.
        name: String,
        /// The whole output, even where [`Agent::tool_output_limit`] or
        /// [`Agent::old_tool_output_limit`] sends the model less of it.
        output: String,
    },
    /// A team member handed the conversation to another, which is about to
    /// continue the same send.
    Handoff {
        /// The member that handed over.
        from: String,
        /// The member that continues.
        to: String,
    },
}

/// Why a [`Conversation`] turn stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum StopReason {
    /// The model answered without requesting more tools.
    Answered,
    /// The turn bound was reached first.
    MaxTurns,
    /// The model refused.
    Refused,
    /// The provider cut the generation short.
    Incomplete,
    /// The provider reported a failed or unmodelled status.
    Failed,
    /// A [`crate::Hook`] ended the run, or a [`crate::Cancel`] in the
    /// context was tripped, for the reason it gave.
    Stopped(String),
    /// The run's summed `total_tokens` reached the budget set with
    /// [`Agent::token_budget`], or a [`crate::Budget`] or a
    /// [`crate::Cost`] limit in the context was reached.
    OverBudget,
    /// The guard answered [`Decision::Ask`]. The turn's tool calls wait for
    /// [`crate::Conversation::resume`].
    Paused,
    /// More than three handoffs happened in one send. The next message goes
    /// to the named agent.
    HandedOff(String),
}

/// What a guard decided about one requested tool call.
///
/// A `Deny` reaches the model as tool-result text, so the reason is the
/// model's only route to recovering, apologising, asking for permission, or
/// trying something else. A denial with no usable reason burns turns.
///
/// An `Ask` pauses the run with [`StopReason::Paused`] before any tool of
/// that turn runs, until [`crate::Conversation::resume`] settles it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Decision {
    /// Run the tool.
    Allow,
    /// Refuse, and tell the model why.
    Deny(String),
    /// Wait for someone to decide.
    Ask,
}

/// A tool call the model asked for. The guard and hooks see it, and `Conversation::pending` lists the ones still waiting.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ToolCall {
    /// The call's correlation id.
    pub id: String,
    /// The tool's name.
    pub name: String,
    /// The model's raw JSON arguments.
    pub arguments: String,
}

impl ToolCall {
    /// A call with `id`, tool `name` and raw JSON `arguments`, for testing a
    /// guard or a hook.
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        arguments: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            arguments: arguments.into(),
        }
    }
}

impl Agent {
    /// Creates an agent with no tools and a turn bound of five.
    ///
    /// Takes any [`crate::Model`], such as a [`Client`](crate::Client).
    pub fn new(model: impl crate::Model + 'static) -> Self {
        Self {
            model: Arc::new(model),
            tools: Vec::new(),
            definitions: Vec::new(),
            skills: Vec::new(),
            template: GenerateRequest::new(),
            max_turns: 10,
            guard: None,
            hooks: Vec::new(),
            system: None,
            memory: None,
            token_budget: None,
            output_limits: shorten::Limits::default(),
            summarize: None,
            transfers: Vec::new(),
        }
    }

    /// Adds a tool, replacing any already registered under the same name.
    ///
    /// Its provider-facing definition is built here, once, rather than on every
    /// run.
    pub fn tool(mut self, tool: impl Tool + 'static) -> Self {
        self.insert(Arc::new(tool));
        self
    }

    /// Adds several tools: `#[tool]` functions, as in `.tools([read, write])`, or
    /// `Arc<dyn Tool>` values, as a runtime source hands them over.
    ///
    /// Each replaces any already registered under the same name.
    pub fn tools(mut self, tools: impl IntoIterator<Item = impl Into<Arc<dyn Tool>>>) -> Self {
        for tool in tools {
            self.insert(tool.into());
        }
        self
    }

    /// Adds the skill in `folder`, in the [Agent Skills](https://agentskills.io)
    /// format: a folder with a `SKILL.md`.
    ///
    /// The model sees the skill's name and description, and reads the rest
    /// when a task needs it, through one tool named `read_skill` that every
    /// skill shares. A guard sees those calls like any other, so a guard that
    /// allows tools by name has to allow `read_skill`.
    ///
    /// ```no_run
    /// # fn build(client: freyja::Client) -> std::io::Result<freyja::Agent> {
    /// use freyja::Agent;
    ///
    /// let agent = Agent::new(client).skill("skills/refunds")?;
    /// # Ok(agent)
    /// # }
    /// ```
    ///
    /// **Read a skill before you add it.** Its text instructs the model, and
    /// Freyja cannot tell whether those instructions are safe. It limits what
    /// a skill reaches:
    ///
    /// - Only the folders named here are used. None is searched for.
    /// - The model can read any file in the folder, except hidden ones such as
    ///   `.env`, and none outside it, also not through a symbolic link.
    /// - Nothing in the folder is run, and `allowed-tools` in the header gives
    ///   no permission. What the model can do is still set by the tools you
    ///   add and by [`Agent::guard`].
    /// - A file over 256 KiB, or with characters a reviewer would not see, is
    ///   refused.
    ///
    /// A skill the model has read stays whole for the rest of the
    /// conversation. The tool output limits never cut it, and once a
    /// [`crate::Memory`] or [`Agent::summarize_at`] leaves it out, its
    /// instructions are sent after the system instruction instead. Its tokens
    /// therefore count on every later request, on top of a window's budget,
    /// though a provider's prompt cache makes them cheap. This needs a storage
    /// that keeps the message that loaded the skill.
    ///
    /// `SKILL.md` is read here, once. Any other file is read when the model
    /// asks for it, with a blocking `std::fs` call, so keep the folder
    /// read-only where the app runs. A relative path starts at the directory
    /// the app was started in.
    ///
    /// # Errors
    ///
    /// Fails when `SKILL.md` cannot be read, breaks the format or is refused
    /// by the rules above, when a skill of the same name was added, and when
    /// another tool is already named `read_skill`.
    pub fn skill(mut self, folder: impl AsRef<std::path::Path>) -> std::io::Result<Self> {
        let folder = folder.as_ref();
        let added = skill::Skill::read(folder)?;
        let taken = |what: &str| {
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("{}: {what}", folder.display()),
            )
        };
        if self.skills.iter().any(|skill| skill.name == added.name) {
            return Err(taken(&format!(
                "a skill named {} was already added",
                added.name
            )));
        }
        if self.skills.is_empty() && self.tools.iter().any(|t| t.name() == skill::TOOL_NAME) {
            return Err(taken("a tool named read_skill was already added"));
        }
        self.skills.push(Arc::new(added));
        self.insert(Arc::new(skill::ReadSkill(self.skills.clone())));
        Ok(self)
    }

    /// Adds several skills, as in `.skills(["skills/refunds", "skills/returns"])?`.
    ///
    /// See [`Agent::skill`], including what to check before adding one.
    pub fn skills(
        self,
        folders: impl IntoIterator<Item = impl AsRef<std::path::Path>>,
    ) -> std::io::Result<Self> {
        folders.into_iter().try_fold(self, Self::skill)
    }

    fn insert(&mut self, tool: Arc<dyn Tool>) {
        let definition = tool.definition();
        match self
            .tools
            .iter()
            .position(|existing| existing.name() == tool.name())
        {
            Some(index) => {
                self.tools[index] = tool;
                self.definitions[index] = definition;
            }
            None => {
                self.tools.push(tool);
                self.definitions.push(definition);
            }
        }
    }

    /// Sets the model every turn asks for.
    ///
    /// Leaving it unset uses the endpoint's default model.
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.template = core::mem::take(&mut self.template).model(model);
        self
    }

    /// Caps the tokens the model may generate on each turn.
    pub fn max_tokens(mut self, value: u32) -> Self {
        self.template = core::mem::take(&mut self.template).max_tokens(value);
        self
    }

    /// Sets the sampling temperature for every turn.
    pub fn temperature(mut self, value: f32) -> Self {
        self.template = core::mem::take(&mut self.template).temperature(value);
        self
    }

    /// Sets nucleus sampling for every turn.
    pub fn top_p(mut self, value: f32) -> Self {
        self.template = core::mem::take(&mut self.template).top_p(value);
        self
    }

    /// Sets how much internal reasoning the model spends before answering.
    pub fn reasoning_effort(mut self, effort: ReasoningEffort) -> Self {
        self.template = core::mem::take(&mut self.template).reasoning_effort(effort);
        self
    }

    /// Constrains the shape of every answer, such as
    /// [`ResponseFormat::of`] for a type, and [`Run::parse`] reads it back.
    ///
    /// The model can still call tools first. The format applies to its
    /// answers, so the final one comes back in the shape asked for.
    pub fn response_format(mut self, format: ResponseFormat) -> Self {
        self.template = core::mem::take(&mut self.template).response_format(format);
        self
    }

    /// The name a parse error gives for this agent's model.
    pub(crate) fn endpoint(&self) -> Arc<str> {
        Arc::from(self.model.name())
    }

    /// Constrains which tools the model may call.
    ///
    /// [`ToolChoice::Required`] is sent on the first turn only and downgraded
    /// to [`ToolChoice::Auto`] afterwards. Left in place it would force a tool
    /// call every round and the model could never produce a final answer.
    pub fn tool_choice(mut self, choice: ToolChoice) -> Self {
        self.template = core::mem::take(&mut self.template).tool_choice(choice);
        self
    }

    /// Adds dialect-scoped fields deep-merged into the wire body of every turn.
    ///
    /// Reaching a vendor-only field without forking, for an agent as much as
    /// for a single request.
    ///
    /// # Panics
    ///
    /// Panics when `fields` is not a JSON object, matching
    /// [`GenerateRequest::extra_for`].
    pub fn extra_for(mut self, dialect: Dialect, fields: Value) -> Self {
        self.template = core::mem::take(&mut self.template).extra_for(dialect, fields);
        self
    }

    /// Sets a system instruction sent ahead of the transcript on every turn.
    ///
    /// It is not part of the caller's transcript, so it is never written to
    /// storage and never counted in the caller's vector. It is always
    /// prepended just before the request is sent, so nothing else here can
    /// drop it or see it first.
    pub fn system(mut self, instruction: impl Into<String>) -> Self {
        self.system = Some(instruction.into());
        self
    }

    /// Sets how many requests one run may make before giving up. Ten by
    /// default.
    ///
    /// A run that reaches the limit is still an `Ok`, with
    /// [`crate::StopReason::MaxTurns`] and whatever answer it had, often
    /// none, so check [`crate::Run::stop`] before trusting
    /// [`crate::Run::answer`].
    pub fn max_turns(mut self, turns: usize) -> Self {
        self.max_turns = turns;
        self
    }

    /// Stops a run once the tokens its model calls report add up to
    /// `tokens`.
    ///
    /// Checked after each model call, against the sum of every call's
    /// `total_tokens` so far in this run, plus what tools report through
    /// [`Tool::call_metered`]. When a model call reaches it, the run ends
    /// with [`StopReason::OverBudget`], no requested tool runs, and the
    /// answer is that call's text. It is checked again after a turn's tools,
    /// and when tools take the run over, those tools have run and no further
    /// model call is made. A call that reports no usage counts as
    /// zero. Each run starts from zero, so a conversation's second message
    /// has the whole budget again. Unset, a run has no budget. A
    /// [`crate::Budget`] in the context applies as well, and the smaller stops
    /// the run.
    pub fn token_budget(mut self, tokens: u64) -> Self {
        self.token_budget = Some(tokens);
        self
    }

    /// Sends the model at most `bytes` of each tool output.
    ///
    /// A longer output is sent as its start and its end around a note saying
    /// how many bytes are missing, so one large result cannot fill the
    /// context. The note comes on top of `bytes`, and an output it would make
    /// no shorter is sent whole. English text runs at about four bytes a
    /// token. Unset, every output is sent whole, and what [`Agent::skill`]'s
    /// tool returns always is.
    ///
    /// Only what the model sees is shortened. Storage, [`crate::Hook`]s that
    /// watch tools and [`AgentEvent::ToolResult`] get the whole output, and a
    /// [`crate::Memory`] is given it too.
    ///
    /// ```no_run
    /// # fn build(client: freyja::Client) -> freyja::Agent {
    /// freyja::Agent::new(client)
    ///     .max_turns(100)
    ///     .tool_output_limit(40_000)
    ///     .old_tool_output_limit(5, 1_000)
    /// # }
    /// ```
    pub fn tool_output_limit(mut self, bytes: usize) -> Self {
        self.output_limits.every = Some(bytes);
        self
    }

    /// Sends the model at most `bytes` of each old tool output, shortened as
    /// [`Agent::tool_output_limit`] does.
    ///
    /// An output is old once `keep` later turns ran tools, where a turn is one
    /// model reply and the results of every tool it asked for. The newest
    /// turn's output is never old, even with a `keep` of 0, since the model
    /// has not read it yet. With `bytes` of 0 only the note is sent. With both
    /// limits set, the smaller one applies to an old output.
    ///
    /// Each turn makes one more turn's output old, which changes the request
    /// from that point on. A provider's prompt cache still serves everything
    /// before it, and the `keep` newest turns are read again at full price.
    pub fn old_tool_output_limit(mut self, keep: usize, bytes: usize) -> Self {
        self.output_limits.old = Some((keep, bytes));
        self
    }

    /// Summarizes the older steps of a run once its next request would reach
    /// `tokens`, so a long run does not fill the model's context.
    ///
    /// Checked before every model call. The size is what the provider
    /// reported for the last call plus an estimate of what was added since,
    /// and an estimate alone before the first reply. Set `tokens` below the
    /// model's context limit by at least one reply and one turn's tool
    /// output, such as 150,000 for a limit of 200,000, and well above what the
    /// system instruction and the tool definitions take.
    ///
    /// The request then holds one summary in place of the older steps. The
    /// system instruction, `System` and `Developer` messages, the latest user
    /// message and the newest steps, about half of `tokens`, are sent as they
    /// are. The next summary is made from this one and the steps since.
    ///
    /// Each summary is one extra model call by `summarizer`, which can use a
    /// cheaper model. Its tokens count in [`Run::usage`] and against every
    /// budget, and [`crate::Hook`]s do not see it. If it fails, the request is
    /// sent unsummarized and a summary is tried again before the next one.
    ///
    /// Storage keeps every step whole. The summary is kept in the
    /// conversation's state, so a later send or [`Conversation::resume`] uses
    /// it instead of sending everything again, provided the storage returns
    /// the whole conversation. With an [`Agent::memory`] set, the memory
    /// decides what a run starts from, and a summary made here lasts for that
    /// run.
    ///
    /// ```no_run
    /// # fn build(client: freyja::Client) -> freyja::Agent {
    /// use freyja::{Agent, Summarizer};
    ///
    /// let summarizer = Summarizer::new(client.clone()).model("a-cheaper-model");
    /// Agent::new(client)
    ///     .max_turns(200)
    ///     .tool_output_limit(40_000)
    ///     .summarize_at(150_000, summarizer)
    /// # }
    /// ```
    pub fn summarize_at(mut self, tokens: u64, summarizer: crate::Summarizer) -> Self {
        self.summarize = Some(summary::Setting { tokens, summarizer });
        self
    }

    /// Decides what the model sees of each conversation.
    ///
    /// Unset, every stored turn is sent. Pass a [`crate::Window`] to bound
    /// it, or [`crate::Window::summarize`] to send a summary of what the
    /// window drops. Any [`crate::Memory`] works with any
    /// [`crate::Storage`]. The last memory set is the one used.
    pub fn memory(mut self, memory: impl crate::Memory + 'static) -> Self {
        self.memory = Some(Arc::new(memory));
        self
    }

    /// The memory this agent's conversations use, if one is set.
    pub(crate) fn memory_handle(&self) -> Option<Arc<dyn crate::Memory>> {
        self.memory.clone()
    }

    /// Sets a guard consulted before every tool call.
    ///
    /// It receives the requested [`ToolCall`] and the run context. Returning [`Decision::Deny`] stops the call and sends the
    /// reason to the model instead of running anything.
    ///
    /// The guard sees every requested name, including names registered through
    /// [`Agent::tools`] and names matching no tool at all, so a policy written
    /// here cannot be bypassed by a tool someone forgot to wrap. It is
    /// synchronous: there is nothing to await, and keeping it so keeps it out
    /// of the boxed-future machinery.
    pub fn guard(
        mut self,
        guard: impl Fn(&ToolCall, &Context) -> Decision + Send + Sync + 'static,
    ) -> Self {
        self.guard = Some(Arc::new(guard));
        self
    }

    /// Adds a hook that runs around every model call and tool call, in every
    /// conversation. Hooks run in the order they were added.
    pub fn hook(mut self, hook: impl crate::Hook + 'static) -> Self {
        self.hooks.push(Arc::new(hook));
        self
    }

    /// Starts a conversation held in `storage`.
    ///
    /// Pass [`crate::InMemoryStorage`] for one held in this process,
    /// [`crate::JsonlStorage`] for one held in a file that a later process
    /// reopens, `&mut history` to run over a transcript you already hold,
    /// which is extended in place, or a backend of your own.
    ///
    /// ```no_run
    /// # async fn run(agent: freyja::Agent) -> Result<(), freyja::Error> {
    /// use freyja::InMemoryStorage;
    ///
    /// let mut chat = agent.conversation(InMemoryStorage::new());
    /// println!("{}", chat.send("hello").await?.answer);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// Takes `&self`, so one agent hands out as many conversations as you
    /// like. The agent is configuration, and configuration is shareable. The
    /// storage is taken by value, so the conversation owns it, which is what
    /// makes the exclusive borrow on [`crate::Conversation::send`] a true
    /// statement rather than a convention.
    pub fn conversation<S: Storage>(&self, storage: S) -> Conversation<S> {
        Conversation::new(self.clone(), storage)
    }

    /// Turns this agent into a tool that another agent can call.
    ///
    /// The calling model sees `name` and `description` and passes one string,
    /// `task`. See [`crate::AgentTool`] for what a call does.
    ///
    /// ```no_run
    /// # async fn run(client: freyja::Client) -> Result<(), freyja::Error> {
    /// use freyja::Agent;
    ///
    /// let researcher = Agent::new(client.clone())
    ///     .system("You research one question and report what you found.")
    ///     .into_tool("research", "Researches a question and returns the findings");
    ///
    /// let run = Agent::new(client)
    ///     .tool(researcher)
    ///     .ask("What changed in the last Rust release?")
    ///     .await?;
    /// println!("{}", run.answer);
    /// # Ok(())
    /// # }
    /// ```
    pub fn into_tool(
        self,
        name: impl Into<String>,
        description: impl Into<String>,
    ) -> crate::AgentTool {
        crate::AgentTool::new(self, name.into(), description.into())
    }

    /// Answers one message with no history.
    ///
    /// Sends the agent's configuration and `message`, runs the tool loop, and
    /// keeps nothing, so a second call knows nothing of the first. For a
    /// chat, start a [`Agent::conversation`].
    ///
    /// ```no_run
    /// # async fn run(agent: freyja::Agent) -> Result<(), freyja::Error> {
    /// println!("{}", agent.ask("What is 20 + 22?").await?.answer);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// It takes [`Asking::context`] and [`Asking::stream`] as
    /// [`Conversation::send`] does:
    ///
    /// ```no_run
    /// # async fn run(agent: freyja::Agent) -> Result<(), freyja::Error> {
    /// use freyja::{Budget, Context};
    ///
    /// let mut cx = Context::new();
    /// cx.insert(Budget::tokens(10_000));
    /// println!("{}", agent.ask("What is 20 + 22?").context(&cx).await?.answer);
    /// # Ok(())
    /// # }
    /// ```
    pub fn ask(&self, message: impl Into<Message>) -> Asking<'_> {
        Asking {
            agent: self,
            message: Some(message.into()),
            options: conversation::Options::default(),
            running: None,
        }
    }

    /// Wraps a backend failure, which has no endpoint of its own.
    pub(crate) fn storage_error(&self, message: String) -> Error {
        Error::InvalidRequest {
            endpoint: self.model.name().into(),
            message,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Agent, ToolCall};
    use crate::{Client, Context, Decision, Dialect, Tool, ToolDefinition, ToolFuture};

    struct Add;

    impl Tool for Add {
        fn name(&self) -> &str {
            "add"
        }

        fn definition(&self) -> ToolDefinition {
            ToolDefinition::new("add", "adds two numbers")
        }

        fn call<'a>(&'a self, _arguments: &'a str, _cx: &'a Context) -> ToolFuture<'a> {
            Box::pin(async { Ok("42".to_string()) })
        }
    }

    /// A second tool under the same name, to prove registration replaces.
    struct AddAgain;

    impl Tool for AddAgain {
        fn name(&self) -> &str {
            "add"
        }

        fn definition(&self) -> ToolDefinition {
            ToolDefinition::new("add", "adds two numbers, again")
        }

        fn call<'a>(&'a self, _arguments: &'a str, _cx: &'a Context) -> ToolFuture<'a> {
            Box::pin(async { Ok("43".to_string()) })
        }
    }

    fn client() -> Client {
        Client::new(Dialect::OpenAIChat, "http://127.0.0.1:1").label("local")
    }

    #[test]
    fn defaults_to_a_bounded_loop() {
        assert_eq!(Agent::new(client()).max_turns, 10);
    }

    #[test]
    fn tools_builds_definitions_once() {
        let agent = Agent::new(client()).tool(Add);
        assert_eq!(agent.definitions.len(), agent.tools.len());
        assert_eq!(agent.definitions[0].name, "add");
    }

    #[test]
    fn registering_the_same_name_replaces_rather_than_shadows() {
        let agent = Agent::new(client()).tool(Add).tool(AddAgain);
        assert_eq!(agent.tools.len(), agent.definitions.len());
        assert_eq!(
            agent.definitions[0].description.as_deref(),
            Some("adds two numbers, again")
        );
    }

    #[test]
    fn an_agent_without_a_guard_holds_none() {
        assert!(Agent::new(client()).guard.is_none());
    }

    #[test]
    fn a_guard_is_stored_and_callable() {
        let agent = Agent::new(client()).guard(|call, _cx| {
            if call.name == "wipe" {
                Decision::Deny("no".to_string())
            } else {
                Decision::Allow
            }
        });
        let guard = agent.guard.as_ref().expect("a guard was set");
        let cx = Context::new();
        assert_eq!(
            guard(&ToolCall::new("1", "wipe", "{}"), &cx),
            Decision::Deny("no".to_string())
        );
        assert_eq!(
            guard(&ToolCall::new("2", "add", "{}"), &cx),
            Decision::Allow
        );
    }
}
