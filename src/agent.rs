//! Driving the tool-calling loop.

use crate::{
    Context, Conversation, Dialect, Error, GenerateRequest, GenerateResponse, Message,
    OutputContent, ReasoningEffort, ResponseStatus, Storage, StreamEvent, Tool, ToolChoice,
    ToolDefinition, Usage,
};
use futures_util::StreamExt;
use serde_json::Value;
use std::future::Future;
use std::sync::Arc;

/// How many tool calls one turn may run at once.
///
/// A turn's requested calls all ran concurrently, and how many a turn requests
/// is the model's choice, not the caller's. A tool that opens a socket, a file
/// handle or a database connection turns that choice into pressure on the
/// caller's process, and a model looping on a bad plan can request a great
/// many.
///
/// Eight is above what any real turn asks for and low enough to be a ceiling.
/// Nothing is refused: calls past the limit wait for a slot and answer in the
/// order they were requested.
const MAX_CONCURRENT_TOOL_CALLS: usize = 8;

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
/// `metadata` and `response_format` are simply not exposed yet, and adding
/// either later breaks nothing.
#[derive(Clone)]
pub struct Agent {
    model: Arc<dyn crate::Model>,
    tools: Vec<Arc<dyn Tool>>,
    definitions: Vec<ToolDefinition>,
    template: GenerateRequest,
    max_turns: usize,
    guard: Option<Arc<GuardFn>>,
    hooks: Vec<Arc<dyn crate::Hook>>,
    system: Option<String>,
    memory: Option<Arc<dyn crate::Memory>>,
    token_budget: Option<u64>,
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
}

/// One thing that happened during [`Conversation::send_streaming`], as it
/// happens.
///
/// The enum is `#[non_exhaustive]`: match with a trailing `_ => {}` arm.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    /// Something the model streamed, exactly as [`Model::stream`](crate::Model::stream) yields it.
    /// A tool call arrives here as [`StreamEvent::ToolCall`], before it runs.
    Model(StreamEvent),
    /// A tool finished, and its output is about to go back to the model.
    ///
    /// Sent once every call the turn requested has finished, in the order the
    /// model requested them. A denied or failed call is reported too, with the
    /// text the model will see.
    ToolResult {
        /// The id of the call this answers.
        id: String,
        /// The tool that ran.
        name: String,
        /// What the model will read.
        output: String,
    },
}

/// Where a streaming run sends its events.
pub(crate) type EventSink<'a> = &'a mut (dyn FnMut(AgentEvent) + Send);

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
    /// A [`crate::Hook`] ended the run, for the reason it gave.
    Stopped(String),
    /// The run's summed `total_tokens` reached the budget set with
    /// [`Agent::token_budget`].
    OverBudget,
    /// The guard answered [`Decision::Ask`]. The turn's tool calls wait for
    /// [`crate::Conversation::resume`].
    Paused,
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
            template: GenerateRequest::new(),
            max_turns: 5,
            guard: None,
            hooks: Vec::new(),
            system: None,
            memory: None,
            token_budget: None,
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

    /// Adds tools whose types are already erased, as a runtime source hands them over.
    ///
    /// Each replaces any already registered under the same name.
    pub fn tools(mut self, tools: impl IntoIterator<Item = Arc<dyn Tool>>) -> Self {
        for tool in tools {
            self.insert(tool);
        }
        self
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

    /// Sets how many requests one run may make before giving up.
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
    /// has the whole budget again. Unset, a run has no budget.
    pub fn token_budget(mut self, tokens: u64) -> Self {
        self.token_budget = Some(tokens);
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

    /// Runs the tool loop over `messages`. See `run_inner`.
    pub(crate) async fn run_loop(
        &self,
        messages: &mut Vec<Message>,
        cx: &Context,
        sink: Option<EventSink<'_>>,
    ) -> Result<Run, Error> {
        let zero = Usage {
            input_tokens: 0,
            output_tokens: 0,
            total_tokens: 0,
        };
        Self::spanned(self.run_inner(messages, cx, sink, zero, false)).await
    }

    /// Runs `run` as it is.
    #[cfg(not(feature = "tracing"))]
    pub(crate) async fn spanned<F>(run: F) -> Result<Run, Error>
    where
        F: Future<Output = Result<Run, Error>>,
    {
        run.await
    }

    /// Runs `run` inside a `run` span, target `freyja`, and records the
    /// outcome on it: `stop`, `turns` and the token counts when the run
    /// returns, or `error` when it fails. Every event emitted during the run,
    /// tool calls included, nests under the span.
    #[cfg(feature = "tracing")]
    pub(crate) async fn spanned<F>(run: F) -> Result<Run, Error>
    where
        F: Future<Output = Result<Run, Error>>,
    {
        use tracing::Instrument;
        use tracing::field::{Empty, debug, display};

        let span = tracing::info_span!(
            target: "freyja",
            "run",
            stop = Empty,
            turns = Empty,
            input_tokens = Empty,
            output_tokens = Empty,
            total_tokens = Empty,
            error = Empty,
        );
        let result = run.instrument(span.clone()).await;
        match &result {
            Ok(run) => {
                span.record("stop", debug(&run.stop));
                span.record("turns", run.turns);
                span.record("input_tokens", run.usage.input_tokens);
                span.record("output_tokens", run.usage.output_tokens);
                span.record("total_tokens", run.usage.total_tokens);
            }
            Err(error) => {
                span.record("error", display(error));
            }
        }
        result
    }

    /// Runs the tool loop over `messages`, extending it in place.
    ///
    /// Crate-private: the public way in is [`crate::Conversation::send`],
    /// which owns the transcript rather than borrowing the caller's. This
    /// function's own argument is moved in and moved back out, so no copy is
    /// made here, but a conversation over a borrowed vector still clones it
    /// once per turn in [`crate::Storage::load`]. On error it is restored to
    /// its original length, so a failed call never leaves a dangling turn
    /// behind.
    ///
    /// `ToolChoice::Required` is sent on the first turn only and downgraded to
    /// `ToolChoice::Auto` afterwards. Left in place it would force a tool call
    /// every round, and the model could never produce a final answer.
    ///
    /// `cx` is handed to every tool call and is never sent to the model.
    ///
    /// With a sink, every request streams and its events go to the sink as
    /// they arrive. Without one, every request is a plain `generate`.
    ///
    /// `spent` is the usage already counted against the budget, which is what
    /// a resumed run's tools used before the loop began.
    ///
    /// `resumed` says the run continues a turn that already made its forced
    /// call, so `Required` is sent as `Auto` from the first request.
    pub(crate) async fn run_inner(
        &self,
        messages: &mut Vec<Message>,
        cx: &Context,
        mut sink: Option<EventSink<'_>>,
        spent: Usage,
        resumed: bool,
    ) -> Result<Run, Error> {
        let original_len = messages.len();
        let mut request = self.template.clone();
        if resumed && request.tool_choice == Some(ToolChoice::Required) {
            request.tool_choice = Some(ToolChoice::Auto);
        }
        request.messages = core::mem::take(messages);
        request.tools = self.definitions.clone();

        let mut usage = spent;
        let mut answer = String::new();
        let mut stop = StopReason::MaxTurns;
        let mut turns = 0usize;

        for turn in 0..self.max_turns {
            // Prepended to the transcript and taken off again, rather than
            // swapped for a copy carrying it. The copy was a deep clone of
            // every message on every turn, and this moves the same pointers
            // twice instead.
            //
            // Taken off whether the request succeeded or failed, so no path
            // hands the caller a vector with the instruction in it. Nothing
            // returns between the two, which is what makes that true.
            if let Some(system) = &self.system {
                request
                    .messages
                    .insert(0, Message::text(crate::Role::System, system.clone()));
            }

            if let Some(reason) =
                crate::hook::first_stop(&self.hooks, |hook| hook.before_model(&request, cx))
            {
                if self.system.is_some() {
                    request.messages.remove(0);
                }
                stop = StopReason::Stopped(reason);
                break;
            }
            let started = std::time::Instant::now();

            let response = match sink.as_deref_mut() {
                Some(sink) => self.stream_turn(&request, sink).await,
                None => self.model.generate(&request).await,
            };

            if self.system.is_some() {
                request.messages.remove(0);
            }

            let response = match response {
                Ok(response) => response,
                Err(error) => {
                    *messages = core::mem::take(&mut request.messages);
                    messages.truncate(original_len);
                    return Err(error);
                }
            };

            turns += 1;
            if let Some(turn_usage) = response.usage {
                usage.input_tokens += turn_usage.input_tokens;
                usage.output_tokens += turn_usage.output_tokens;
                usage.total_tokens += turn_usage.total_tokens;
            }

            let refusal = response.content.iter().find_map(|content| match content {
                OutputContent::Refusal(text) => Some(text.clone()),
                _ => None,
            });

            request.messages.push(response.to_message());

            let elapsed = started.elapsed();
            if let Some(reason) = crate::hook::first_stop(&self.hooks, |hook| {
                hook.after_model(&response, elapsed, cx)
            }) {
                answer = response.output_text();
                stop = StopReason::Stopped(reason);
                break;
            }

            if self.over_budget(usage.total_tokens) {
                answer = response.output_text();
                stop = StopReason::OverBudget;
                break;
            }

            if let Some(text) = refusal {
                answer = text;
                stop = StopReason::Refused;
                break;
            }

            match response.status {
                ResponseStatus::Completed | ResponseStatus::RequiresAction => {}
                ResponseStatus::Incomplete => {
                    answer = response.output_text();
                    stop = StopReason::Incomplete;
                    break;
                }
                ResponseStatus::Failed | ResponseStatus::Other(_) => {
                    stop = StopReason::Failed;
                    break;
                }
            }

            if !response.has_tool_calls() {
                answer = response.output_text();
                stop = StopReason::Answered;
                break;
            }

            if turn == 0 && request.tool_choice == Some(ToolChoice::Required) {
                request.tool_choice = Some(ToolChoice::Auto);
            }

            // Owned, so the futures below do not borrow `response`.
            let calls: Vec<ToolCall> = response
                .tool_calls()
                .map(|(id, name, arguments)| ToolCall {
                    id: id.to_string(),
                    name: name.to_string(),
                    arguments: arguments.to_string(),
                })
                .collect();

            let decisions: Vec<Decision> = calls.iter().map(|call| self.decide(call, cx)).collect();
            if decisions.contains(&Decision::Ask) {
                answer = response.output_text();
                stop = StopReason::Paused;
                break;
            }
            let denials = decisions
                .into_iter()
                .map(|decision| match decision {
                    Decision::Deny(reason) => Some(reason),
                    _ => None,
                })
                .collect();
            let (results, tool_stop) = self
                .run_calls(&calls, denials, cx, &mut usage, sink.as_deref_mut())
                .await;
            request.messages.extend(results);
            if let Some(reason) = tool_stop {
                stop = StopReason::Stopped(reason);
                break;
            }

            // Tools that call a model spend too, so the budget is checked
            // again before the next request.
            if self.over_budget(usage.total_tokens) {
                answer = response.output_text();
                stop = StopReason::OverBudget;
                break;
            }
        }

        *messages = core::mem::take(&mut request.messages);

        Ok(Run {
            answer,
            stop,
            usage,
            turns,
        })
    }

    /// Whether `total` tokens reach the budget, when one is set.
    pub(crate) fn over_budget(&self, total: u64) -> bool {
        self.token_budget.is_some_and(|budget| total >= budget)
    }

    /// The guard's answer for one call, `Allow` when there is no guard.
    pub(crate) fn decide(&self, call: &ToolCall, cx: &Context) -> Decision {
        self.guard
            .as_ref()
            .map_or(Decision::Allow, |guard| guard(call, cx))
    }

    /// Runs one turn's calls, concurrently and in order, and returns their
    /// result messages and the first hook stop. `denials` holds, for each
    /// call, why it may not run.
    pub(crate) async fn run_calls(
        &self,
        calls: &[ToolCall],
        denials: Vec<Option<String>>,
        cx: &Context,
        usage: &mut Usage,
        mut sink: Option<&mut (dyn FnMut(AgentEvent) + Send + '_)>,
    ) -> (Vec<Message>, Option<String>) {
        // Bounded rather than `join_all`, which starts every requested
        // call at once. How many a turn requests is the model's choice,
        // and a tool that opens a socket or a file handle turns that
        // choice into pressure on the caller's process. `buffered` yields
        // in input order, so nothing is refused or reordered, only
        // staggered.
        //
        // The futures are collected before they are streamed. Streaming
        // the `map` itself kept a closure over borrowed tuples alive across
        // the await, which rustc cannot prove `Send` for every lifetime, so
        // no `send` future could be spawned onto a multi-threaded runtime.
        let pending: Vec<_> = calls
            .iter()
            .zip(denials)
            .map(|(call, denial)| self.dispatch(call, denial, cx))
            .collect();
        let outputs: Vec<(String, Option<String>, Option<Usage>)> =
            futures_util::stream::iter(pending)
                .buffered(MAX_CONCURRENT_TOOL_CALLS)
                .collect()
                .await;

        let mut messages = Vec::with_capacity(outputs.len());
        let mut tool_stop = None;
        for (call, (output, stopped, tool_usage)) in calls.iter().zip(outputs) {
            if let Some(tool_usage) = tool_usage {
                usage.input_tokens += tool_usage.input_tokens;
                usage.output_tokens += tool_usage.output_tokens;
                usage.total_tokens += tool_usage.total_tokens;
            }
            if tool_stop.is_none() {
                tool_stop = stopped;
            }
            if let Some(sink) = sink.as_deref_mut() {
                sink(AgentEvent::ToolResult {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    output: output.clone(),
                });
            }
            messages.push(Message::tool_result(call.id.clone(), output));
        }
        (messages, tool_stop)
    }

    /// Streams one request, handing each event to `sink`, and assembles the
    /// response the loop goes on with.
    async fn stream_turn(
        &self,
        request: &GenerateRequest,
        sink: &mut (dyn FnMut(AgentEvent) + Send),
    ) -> Result<GenerateResponse, Error> {
        let mut stream = self.model.stream(request).await?;
        while let Some(event) = stream.next().await? {
            sink(AgentEvent::Model(event));
        }
        stream.into_response()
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
    pub async fn ask(&self, message: impl Into<Message>) -> Result<Run, Error> {
        self.conversation(Vec::new()).send(message).await
    }

    /// Wraps a backend failure, which has no endpoint of its own.
    pub(crate) fn storage_error(&self, message: String) -> Error {
        Error::InvalidRequest {
            endpoint: self.model.name().into(),
            message,
        }
    }

    /// Runs one requested call, turning every refusal and failure into text
    /// for the model.
    ///
    /// The caller evaluates the guard and passes a denial, so no call reaches
    /// a tool without passing it.
    async fn dispatch(
        &self,
        call: &ToolCall,
        denial: Option<String>,
        cx: &Context,
    ) -> (String, Option<String>, Option<Usage>) {
        let ToolCall {
            name, arguments, ..
        } = call;
        if let Some(reason) = denial {
            let output = format!("denied: {reason}");
            let stop = crate::hook::first_stop(&self.hooks, |hook| {
                hook.after_tool(call, &output, std::time::Duration::ZERO, cx)
            });
            return (output, stop, None);
        }
        if let Some(reason) =
            crate::hook::first_stop(&self.hooks, |hook| hook.before_tool(call, cx))
        {
            return (format!("stopped: {reason}"), Some(reason), None);
        }
        let started = std::time::Instant::now();
        let (output, usage) = match self.tools.iter().find(|tool| tool.name() == name.as_str()) {
            Some(tool) => {
                let (result, usage) = tool.call_metered(arguments, cx).await;
                (
                    result.unwrap_or_else(|error| format!("error: {error}")),
                    usage,
                )
            }
            None => (format!("error: unknown tool '{name}'"), None),
        };
        let elapsed = started.elapsed();
        let stop = crate::hook::first_stop(&self.hooks, |hook| {
            hook.after_tool(call, &output, elapsed, cx)
        });
        (output, stop, usage)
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
        Client::custom(
            Dialect::OpenAiChat,
            "local",
            "http://127.0.0.1:1",
            "sk-test",
        )
    }

    #[test]
    fn defaults_to_a_bounded_loop() {
        assert_eq!(Agent::new(client()).max_turns, 5);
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
