//! One conversation, and the storage holding it.

use super::run::Steps;
use crate::{
    Agent, AgentEvent, Context, Decision, Error, Inbox, InputContent, Message, Role, Run,
    StopReason, Storage, ToolCall, Usage,
};

/// One conversation, driven one turn at a time.
///
/// Built by [`Agent::conversation`]. It owns an
/// [`Agent`] clone and the backend holding the transcript, which is what makes
/// the exclusive borrow on [`Conversation::send`] sit on the thing that is
/// genuinely exclusive rather than on the agent.
///
/// Deliberately not `Clone`. Two handles to one conversation would both load
/// before either appended, so the second would answer against a transcript
/// missing the first.
pub struct Conversation<S: Storage> {
    agent: Agent,
    storage: S,
    cache: std::collections::HashMap<String, serde_json::Value>,
    team: Option<TeamPart>,
    inbox: Inbox,
}

/// Handoffs one send may make before it stops with `HandedOff`.
const MAX_HANDOFFS: usize = 3;

/// The prepared members of a [`crate::Team`] and the one that starts.
struct TeamPart {
    members: Vec<(String, Agent)>,
    start: String,
}

/// A summary made now rather than when the window needs one. Built by
/// [`Conversation::compact`], and run by awaiting it.
#[must_use = "a compaction does nothing until it is awaited"]
pub struct Compact<'c, S: Storage> {
    chat: &'c mut Conversation<S>,
    keep: Option<usize>,
}

impl<S: Storage> Compact<'_, S> {
    /// Keep the newest `groups` turn groups as they are, and summarize the
    /// rest. Unset, the memory keeps what its own automatic summary would.
    pub fn keep(mut self, groups: usize) -> Self {
        self.keep = Some(groups);
        self
    }
}

impl<'c, S: Storage + 'c> std::future::IntoFuture for Compact<'c, S> {
    type Output = Result<(), Error>;
    type IntoFuture =
        std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), Error>> + Send + 'c>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move { self.chat.compact_now(self.keep).await })
    }
}

/// What [`Sending`], [`Resuming`] and [`Asking`] add to a run.
#[derive(Default)]
pub(crate) struct Options<'c> {
    cx: Option<&'c Context>,
    on_event: Option<Box<dyn FnMut(AgentEvent) + Send + 'c>>,
}

/// How a resume decides each waiting call.
type Decide<'c> = Box<dyn FnMut(&ToolCall) -> Decision + Send + 'c>;

/// A run in progress.
type RunFuture<'c> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Run, Error>> + Send + 'c>>;

/// The builder methods every run shares, and the [`Future`] that starts the
/// run on its first poll, so a builder is awaited, joined or spawned like any
/// future.
///
/// [`Future`]: std::future::Future
macro_rules! run_builder {
    ($what:literal, $builder:ty, [$($generics:tt)*]) => {
        impl<$($generics)*> $builder {
            #[doc = concat!("Hands every tool call of this ", $what, " `cx`.")]
            ///
            /// The context is where a shared [`crate::Budget`], a
            /// [`crate::Cancel`] or request state rides, so several runs
            /// borrowing one context, in a chain or at once, charge one budget
            /// and stop together.
            pub fn context(mut self, cx: &'c Context) -> Self {
                self.options.cx = Some(cx);
                self
            }

            #[doc = concat!("Streams every request of this ", $what, ".")]
            ///
            /// `on_event` sees the model's text, reasoning and tool calls as
            /// they arrive, and each tool call as it starts and as it
            /// finishes. The run waits while `on_event` runs, so keep it
            /// quick. The returned [`Run`] and what is stored are the same as
            /// without streaming.
            pub fn stream(mut self, on_event: impl FnMut(AgentEvent) + Send + 'c) -> Self {
                self.options.on_event = Some(Box::new(on_event));
                self
            }
        }

        impl<$($generics)*> std::future::Future for $builder {
            type Output = Result<Run, Error>;

            fn poll(
                mut self: std::pin::Pin<&mut Self>,
                task: &mut std::task::Context<'_>,
            ) -> std::task::Poll<Self::Output> {
                let this = &mut *self;
                if this.running.is_none() {
                    let options = std::mem::take(&mut this.options);
                    this.running = Some(this.start(options));
                }
                this.running.as_mut().expect("started above").as_mut().poll(task)
            }
        }
    };
}

/// One question to an agent, with no history. Built by [`Agent::ask`], and
/// run by awaiting it.
#[must_use = "an ask does nothing until it is awaited"]
pub struct Asking<'c> {
    pub(crate) agent: &'c Agent,
    pub(crate) message: Option<Message>,
    pub(crate) options: Options<'c>,
    pub(crate) running: Option<RunFuture<'c>>,
}

run_builder!("ask", Asking<'c>, ['c]);

impl<'c> Asking<'c> {
    fn start(&mut self, options: Options<'c>) -> RunFuture<'c> {
        let agent = self.agent;
        let message = self.message.take().expect("an ask starts once");
        Box::pin(async move {
            let mut chat = agent.conversation(Vec::new());
            chat.run_with(message, options).await
        })
    }
}

/// One turn of a conversation. Built by [`Conversation::send`], and run by
/// awaiting it.
#[must_use = "a send does nothing until it is awaited"]
pub struct Sending<'c, S: Storage> {
    chat: Option<&'c mut Conversation<S>>,
    message: Option<Message>,
    options: Options<'c>,
    running: Option<RunFuture<'c>>,
}

run_builder!("send", Sending<'c, S>, ['c, S: Storage + 'c]);

impl<'c, S: Storage + 'c> Sending<'c, S> {
    fn start(&mut self, options: Options<'c>) -> RunFuture<'c> {
        let chat = self.chat.take().expect("a send starts once");
        let message = self.message.take().expect("a send starts once");
        Box::pin(chat.run_with(message, options))
    }
}

/// Continuing an unfinished run. Built by
/// [`Conversation::resume`], and run by awaiting it.
#[must_use = "a resume does nothing until it is awaited"]
pub struct Resuming<'c, S: Storage> {
    chat: Option<&'c mut Conversation<S>>,
    decide: Option<Decide<'c>>,
    options: Options<'c>,
    running: Option<RunFuture<'c>>,
}

run_builder!("resume", Resuming<'c, S>, ['c, S: Storage + 'c]);

impl<'c, S: Storage + 'c> Resuming<'c, S> {
    fn start(&mut self, options: Options<'c>) -> RunFuture<'c> {
        let chat = self.chat.take().expect("a resume starts once");
        let decide = self.decide.take().expect("a resume starts once");
        Box::pin(async move {
            let Options { cx, mut on_event } = options;
            let empty = Context::new();
            chat.resume_run(cx.unwrap_or(&empty), decide, on_event.as_deref_mut())
                .await
        })
    }
}

impl<S: Storage> Conversation<S> {
    pub(crate) fn new(agent: Agent, storage: S) -> Self {
        Self {
            agent,
            storage,
            cache: std::collections::HashMap::new(),
            team: None,
            inbox: Inbox::default(),
        }
    }

    pub(crate) fn with_team(members: Vec<(String, Agent)>, start: String, storage: S) -> Self {
        let agent = member(&members, &start);
        let mut chat = Self::new(agent, storage);
        chat.team = Some(TeamPart { members, start });
        chat
    }

    /// Points `self.agent` at the member `stored` says is active, and names
    /// it. `None` outside a team.
    fn activate(&mut self, stored: &[Message]) -> Option<String> {
        let team = self.team.as_ref()?;
        let name = active_member(stored, team);
        self.agent = member(&team.members, &name);
        Some(name)
    }

    /// Follows `HandedOff` stops, up to the limit, and sums the segments.
    /// Returns `run` as it is outside a team.
    async fn hand_off(
        &mut self,
        mut run: Run,
        active: Option<String>,
        cx: &Context,
        mut sink: Option<&mut (dyn FnMut(AgentEvent) + Send + '_)>,
    ) -> Result<Run, Error> {
        let Some(mut active) = active else {
            return Ok(run);
        };
        let (mut usage, mut turns) = (run.usage, run.turns);
        for _ in 0..MAX_HANDOFFS {
            let StopReason::HandedOff(to) = run.stop.clone() else {
                break;
            };
            if let Some(sink) = sink.as_deref_mut() {
                sink(AgentEvent::Handoff {
                    from: active.clone(),
                    to: to.clone(),
                });
            }
            if let Some(team) = &self.team {
                self.agent = member(&team.members, &to);
            }
            active = to;
            let stored = self
                .storage
                .load()
                .await
                .map_err(|error| self.agent.storage_error(format!("storage load: {error}")))?;
            let (mut history, loaded) = self.recall(stored).await?;
            super::repair::repair(&mut history);
            let steps = Steps {
                storage: &mut self.storage,
                cache: &mut self.cache,
                unsaved: Vec::new(),
                inbox: &self.inbox,
                loaded,
            };
            run = Agent::spanned(self.agent.run_inner(
                history,
                steps,
                cx,
                sink.as_deref_mut(),
                Usage::default(),
                false,
            ))
            .await?;
            usage += run.usage;
            turns += run.turns;
        }
        run.usage = usage;
        run.turns = turns;
        run.agent = Some(active);
        Ok(run)
    }

    /// A handle that sends messages to this conversation while it runs, and
    /// queues follow-ups for when it would stop. See [`Inbox`].
    pub fn inbox(&self) -> Inbox {
        self.inbox.clone()
    }

    /// The backend holding this conversation.
    ///
    /// Everything it holds, which is not always everything that was sent: a
    /// window shapes what goes on the wire and leaves the backend untouched.
    pub fn storage(&self) -> &S {
        &self.storage
    }

    /// The summary the agent's memory made last for this conversation, if
    /// there is one.
    ///
    /// `None` when the memory does not summarize, or has not needed to yet.
    pub async fn summary(&mut self) -> Result<Option<String>, Error> {
        let mut state = crate::State::cached(&mut self.storage, &mut self.cache);
        let value = state
            .get(crate::memory::SUMMARY_KEY)
            .await
            .map_err(|error| self.agent.storage_error(format!("storage state: {error}")))?;
        Ok(value.and_then(|value| value.get("text")?.as_str().map(str::to_owned)))
    }

    /// Summarizes the older part of the conversation now.
    ///
    /// The next [`Conversation::send`] sends the summary in place of the
    /// summarized turns, even when the window would not have needed to drop
    /// them. Every turn stays in storage. Needs a memory that summarizes,
    /// built with [`crate::Window::summarize`]: any other memory, or none,
    /// returns an error and makes no request.
    ///
    /// ```no_run
    /// # async fn run(mut chat: freyja::Conversation<freyja::InMemoryStorage>) -> Result<(), freyja::Error> {
    /// chat.compact().keep(4).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn compact(&mut self) -> Compact<'_, S> {
        Compact {
            chat: self,
            keep: None,
        }
    }

    async fn compact_now(&mut self, keep: Option<usize>) -> Result<(), Error> {
        let Some(memory) = self.agent.memory_handle() else {
            return Err(self.agent.storage_error(
                "compact: this agent has no memory; set one with Agent::memory".into(),
            ));
        };
        let stored = self
            .storage
            .load()
            .await
            .map_err(|error| self.agent.storage_error(format!("storage load: {error}")))?;
        let mut state = crate::State::cached(&mut self.storage, &mut self.cache);
        memory
            .compact(&stored, &mut state, keep)
            .await
            .map_err(|error| self.agent.storage_error(format!("compact: {error}")))
    }

    /// Empties the conversation, in the backend as well as in this handle.
    ///
    /// The conversation stays usable: the next [`Conversation::send`] loads an
    /// empty transcript and continues with the same agent, the same backend
    /// and the same window. Messages waiting in the [`Inbox`] are dropped
    /// too. This is a reset, not a teardown.
    ///
    /// Dropping a `Conversation` is not a substitute. It is one for a
    /// transcript held in this process, which dies with the value, and it is
    /// not one for a backend that persists: rows keyed by a conversation id
    /// outlive the `Conversation`, and building a new one over that id loads
    /// them straight back.
    ///
    /// A failure leaves the backend in whatever state it reached. `Storage`
    /// has no transaction, so a store that deletes some rows and then fails
    /// leaves the conversation half cleared, and this returns `Err` without
    /// being able to say which half. Treat the conversation as indeterminate
    /// and clear it again rather than assuming either outcome.
    ///
    /// Calling it again is the recourse: [`crate::Storage::clear`] requires an
    /// implementation to succeed on an already-empty conversation, so a retry
    /// after a failure is safe on any backend honouring that.
    ///
    /// Two `Conversation` values over one deliberately shared backend can
    /// interleave a clear with a send, the same way they can interleave two
    /// sends. `&mut self` only stops that within one `Conversation`. See the
    /// storage reference for the hazard in full.
    pub async fn clear(&mut self) -> Result<(), Error> {
        self.storage
            .clear()
            .await
            .map_err(|error| self.agent.storage_error(format!("storage clear: {error}")))?;
        self.cache.clear();
        self.inbox.take();
        Ok(())
    }

    /// Two overlapping sends on one conversation do not compile. Both would
    /// load before either appended, so the second would answer against a
    /// transcript missing the first, and the stored order would be the order
    /// the network replied in rather than the order you sent:
    ///
    /// ```compile_fail,E0499
    /// # async fn run(mut chat: freyja::Conversation<Vec<freyja::Message>>) {
    /// let first = chat.send("one");
    /// let second = chat.send("two");
    /// # let _ = (first, second);
    /// # }
    /// ```
    ///
    /// Sequential sends are the supported shape, and this one must compile. It
    /// is what catches a later change that makes the case above fail for some
    /// new reason while still reporting E0499:
    ///
    /// ```no_run
    /// # async fn run(mut chat: freyja::Conversation<Vec<freyja::Message>>)
    /// #     -> Result<(), freyja::Error> {
    /// chat.send("one").await?;
    /// chat.send("two").await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// One agent hands out as many conversations as you want, which is the
    /// shape a server writes: the agent in application state, a conversation
    /// per request. This must compile:
    ///
    /// ```no_run
    /// # fn run(agent: freyja::Agent) {
    /// use freyja::InMemoryStorage;
    ///
    /// let mut first = agent.conversation(InMemoryStorage::new());
    /// let mut second = agent.conversation(InMemoryStorage::new());
    /// # let _ = (&mut first, &mut second);
    /// # }
    /// ```
    ///
    /// Adds one turn and runs the loop, once awaited.
    ///
    /// Loads from storage, repairs the transcript, appends the turn and runs
    /// the loop. Each step is saved as it finishes: your message with the
    /// model's first reply, then every later reply, and the results of the
    /// tools each reply asked for. A run whose first model call fails stores
    /// nothing, so send the message again. One that fails later, or whose
    /// process dies, leaves its finished steps in storage, and sending the
    /// message again would repeat it. Continue with [`Conversation::resume`]
    /// instead.
    ///
    /// Trimming is the backend's business and has already happened inside
    /// `load`.
    ///
    /// [`Sending::context`] hands every tool call a [`Context`], and
    /// [`Sending::stream`] streams every request:
    ///
    /// ```no_run
    /// # async fn run(agent: freyja::Agent) -> Result<(), freyja::Error> {
    /// use freyja::{AgentEvent, Context, InMemoryStorage, StreamEvent};
    ///
    /// let mut chat = agent.conversation(InMemoryStorage::new());
    /// let cx = Context::new();
    /// let run = chat
    ///     .send("what's 2 + 2?")
    ///     .context(&cx)
    ///     .stream(|event| match event {
    ///         AgentEvent::Model(StreamEvent::TextDelta(text)) => print!("{text}"),
    ///         AgentEvent::ToolStart { name, .. } => println!("[{name} started]"),
    ///         AgentEvent::ToolResult { name, output, .. } => println!("[{name}: {output}]"),
    ///         _ => {}
    ///     })
    ///     .await?;
    /// println!("\n{} turns", run.turns);
    /// # Ok(())
    /// # }
    /// ```
    pub fn send(&mut self, message: impl Into<Message>) -> Sending<'_, S> {
        Sending {
            chat: Some(self),
            message: Some(message.into()),
            options: Options::default(),
            running: None,
        }
    }

    /// The tool calls waiting for an answer: every unanswered call of the
    /// last model turn in storage.
    ///
    /// A run that paused on [`crate::Decision::Ask`] leaves its calls here,
    /// and so does one a hook or the token budget stopped before its tools
    /// ran. Empty when nothing waits.
    pub async fn pending(&mut self) -> Result<Vec<ToolCall>, Error> {
        let stored = self
            .storage
            .load()
            .await
            .map_err(|error| self.agent.storage_error(format!("storage load: {error}")))?;
        Ok(unanswered(&stored))
    }

    /// Whether the last run stopped before the model finished, so
    /// [`Conversation::resume`] has something to continue.
    ///
    /// True when the last stored message is a user's, is a tool's result, or is
    /// a model turn with calls still waiting. A message whose first model call
    /// failed was never stored, so it is not what this reports on. A program
    /// that restarts asks this to pick up where it died:
    ///
    /// ```no_run
    /// # async fn run(agent: freyja::Agent) -> Result<(), Box<dyn std::error::Error>> {
    /// use freyja::{Decision, JsonlStorage};
    ///
    /// let mut chat = agent.conversation(JsonlStorage::open("chat.jsonl")?);
    /// if chat.unfinished().await? {
    ///     let run = chat.resume(|_call| Decision::Allow).await?;
    ///     println!("{}", run.answer);
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub async fn unfinished(&mut self) -> Result<bool, Error> {
        let stored = self
            .storage
            .load()
            .await
            .map_err(|error| self.agent.storage_error(format!("storage load: {error}")))?;
        Ok(is_unfinished(&stored))
    }

    /// Continues an unfinished run from its last saved step.
    ///
    /// It continues a run that failed, whose process died, or that stopped at
    /// its turn limit or budget. With calls waiting it settles them first, and
    /// with none waiting it goes straight to the model and never calls
    /// `decide`. `decide` is asked about each call of
    /// [`Conversation::pending`] that the guard does not deny. `Allow` runs
    /// it, `Deny` tells the model why not, and `Ask` for any call leaves
    /// everything waiting: nothing runs and the run returns
    /// [`crate::StopReason::Paused`]. The results are saved before
    /// the model is called again, so a call that ran is not run twice when
    /// that request fails. A process that dies while a tool runs can still
    /// run it again on the next resume, so a tool with a side effect should be
    /// safe to repeat. The agent's memory applies, but every message you sent
    /// since the last answer is always sent, the older ones as part of the
    /// summary once [`Agent::summarize_at`] made one that covers them.
    ///
    /// This is a new run, with its own turn limit and token budget.
    /// Sending a new message instead abandons the waiting calls.
    ///
    /// ```no_run
    /// # async fn run(agent: freyja::Agent) -> Result<(), freyja::Error> {
    /// use freyja::{Decision, InMemoryStorage, StopReason};
    ///
    /// let mut chat = agent.conversation(InMemoryStorage::new());
    /// let run = chat.send("Email the report to Sam").await?;
    /// if run.stop == StopReason::Paused {
    ///     for call in chat.pending().await? {
    ///         println!("{} wants to run with {}", call.name, call.arguments);
    ///     }
    ///     chat.resume(|_call| Decision::Allow).await?;
    /// }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// It takes [`Resuming::context`] and [`Resuming::stream`] as
    /// [`Conversation::send`] does.
    ///
    /// # Errors
    ///
    /// Fails when the conversation is empty or its last run finished, see
    /// [`Conversation::unfinished`], and as [`Conversation::send`] does.
    pub fn resume<'c>(
        &'c mut self,
        decide: impl FnMut(&ToolCall) -> Decision + Send + 'c,
    ) -> Resuming<'c, S> {
        Resuming {
            chat: Some(self),
            decide: Some(Box::new(decide)),
            options: Options::default(),
            running: None,
        }
    }

    async fn resume_run(
        &mut self,
        cx: &Context,
        mut decide: impl FnMut(&ToolCall) -> Decision + Send,
        mut sink: Option<&mut (dyn FnMut(AgentEvent) + Send + '_)>,
    ) -> Result<Run, Error> {
        let stored = self
            .storage
            .load()
            .await
            .map_err(|error| self.agent.storage_error(format!("storage load: {error}")))?;
        let active = self.activate(&stored);
        let calls = unanswered(&stored);
        if !is_unfinished(&stored) {
            return Err(self
                .agent
                .storage_error("nothing to resume: the last run finished".into()));
        }
        // Waiting calls were made by the active member, so they count too.
        let resumed = !calls.is_empty() || already_called(&stored, active.as_deref());

        let mut denials = Vec::with_capacity(calls.len());
        let mut waiting = false;
        for call in &calls {
            let decision = match self.agent.decide(call, cx) {
                Decision::Deny(reason) => Decision::Deny(reason),
                _ => decide(call),
            };
            denials.push(match decision {
                Decision::Allow => None,
                Decision::Deny(reason) => Some(reason),
                Decision::Ask => {
                    waiting = true;
                    None
                }
            });
        }
        let mut usage = Usage::default();
        if waiting {
            let run = Run {
                answer: String::new(),
                stop: StopReason::Paused,
                usage,
                turns: 0,
                agent: None,
                endpoint: self.agent.endpoint(),
            };
            return self.hand_off(run, active, cx, sink).await;
        }

        let transfer = self.agent.transfer_target(&calls, &denials);
        let first = Agent::spanned(async {
            let (results, tool_stop) = self
                .agent
                .run_calls(&calls, denials, cx, &mut usage, sink.as_deref_mut())
                .await;
            if !results.is_empty() {
                self.storage.append(results).await.map_err(|error| {
                    self.agent.storage_error(format!("storage append: {error}"))
                })?;
            }
            let stopped = |stop| Run {
                answer: String::new(),
                stop,
                usage,
                turns: 0,
                agent: None,
                endpoint: self.agent.endpoint(),
            };
            if let Some(reason) = tool_stop {
                return Ok(stopped(StopReason::Stopped(reason)));
            }
            if self.agent.over_budget(usage.total_tokens, cx) {
                return Ok(stopped(StopReason::OverBudget));
            }
            if let Some(to) = transfer {
                return Ok(stopped(StopReason::HandedOff(to)));
            }

            let stored = self
                .storage
                .load()
                .await
                .map_err(|error| self.agent.storage_error(format!("storage load: {error}")))?;
            let asked = asked(&stored);
            let (mut history, loaded) = self.recall(stored).await?;
            keep_asked(&mut history, &asked);
            super::repair::repair(&mut history);
            let steps = Steps {
                storage: &mut self.storage,
                cache: &mut self.cache,
                unsaved: Vec::new(),
                inbox: &self.inbox,
                loaded,
            };
            self.agent
                .run_inner(history, steps, cx, sink.as_deref_mut(), usage, resumed)
                .await
        })
        .await?;
        self.hand_off(first, active, cx, sink).await
    }

    /// What the model sees of `stored`, after the agent's memory, and the
    /// skills it loaded anywhere in `stored`.
    async fn recall(
        &mut self,
        stored: Vec<Message>,
    ) -> Result<(Vec<Message>, Vec<super::skill::Loaded>), Error> {
        let mut loaded = Vec::new();
        super::skill::note(&self.agent.skills, &stored, &mut loaded);
        let history = match self.agent.memory_handle() {
            Some(memory) => {
                let mut state = crate::State::cached(&mut self.storage, &mut self.cache);
                memory
                    .recall(&stored, &mut state)
                    .await
                    .map_err(|error| self.agent.storage_error(format!("memory: {error}")))
            }
            None => Ok(stored),
        }?;
        Ok((history, loaded))
    }

    /// [`Conversation::run`] with a builder's options.
    async fn run_with(&mut self, turn: Message, options: Options<'_>) -> Result<Run, Error> {
        let Options { cx, mut on_event } = options;
        let empty = Context::new();
        self.run(turn, cx.unwrap_or(&empty), on_event.as_deref_mut())
            .await
    }

    /// Loads, repairs, runs and stores one turn, the body every `send` shares.
    async fn run(
        &mut self,
        turn: Message,
        cx: &Context,
        mut sink: Option<&mut (dyn FnMut(AgentEvent) + Send + '_)>,
    ) -> Result<Run, Error> {
        // `turn` is held rather than pushed and forgotten: it is compared with
        // what `repair` left, and then saved with the first reply.
        let stored = self
            .storage
            .load()
            .await
            .map_err(|error| self.agent.storage_error(format!("storage load: {error}")))?;

        let active = self.activate(&stored);
        let calls_wait = !unanswered(&stored).is_empty();
        let (mut history, loaded) = self.recall(stored).await?;

        // What waited since the last run goes first, saved on its own so a
        // failed first request still stores nothing of `turn`. Not while calls
        // wait, since `turn` may be their result and must follow them.
        if !calls_wait {
            let waiting = self.inbox.take_sent();
            if !waiting.is_empty() {
                history.extend(waiting.iter().cloned());
                self.storage.append(waiting).await.map_err(|error| {
                    self.agent.storage_error(format!("storage append: {error}"))
                })?;
            }
        }

        history.push(turn.clone());

        // Every backend decides its own trimming, including ones nobody here
        // reviewed. This is what stops any of them sending a tool result whose
        // call it dropped, which every provider rejects with an error that
        // mentions nothing about trimming.
        //
        // It runs after the caller's turn is pushed, not before, so it judges
        // the transcript that will actually be sent. Repairing the loaded
        // history alone deletes a trailing unanswered call one step before the
        // caller supplies the answer that would have made it valid, which is
        // exactly the human-in-the-loop tool approval shape.
        super::repair::repair(&mut history);

        // `repair` only removes content and never reorders, and the turn was
        // pushed last, so it is still last and still equal unless the repair
        // pass took it or part of it. Checking here rather than after the run
        // is what makes the refusal free: no request is sent and nothing of the
        // turn is stored.
        //
        // Partial removal counts. A turn of text plus an orphaned tool result
        // keeps its text and loses the result, and sending the surviving half
        // under an `Ok` is the same silent loss at a smaller scale.
        if history.last() != Some(&turn) {
            // Only the ids that actually answer nothing, not every result in
            // the turn: a turn may carry one good result and one orphan, and
            // naming the good one would send the reader looking for a bug that
            // is not there.
            let answered: Vec<&str> = history
                .iter()
                .flat_map(|message| message.content.iter())
                .filter_map(|content| match content {
                    InputContent::ToolCall { id, .. } => Some(id.as_str()),
                    _ => None,
                })
                .collect();

            let orphans: Vec<&str> = turn
                .content
                .iter()
                .filter_map(|content| match content {
                    InputContent::ToolResult { call_id, .. }
                        if !answered.contains(&call_id.as_str()) =>
                    {
                        Some(call_id.as_str())
                    }
                    _ => None,
                })
                .collect();

            // The ids are opaque and provider-generated, so naming them costs
            // no conversation content and turns a puzzling error into an
            // obvious one. The tool's output and the caller's text stay out.
            let detail = if orphans.is_empty() {
                "the repair pass removed it".to_string()
            } else {
                format!(
                    "a tool result for {} answers no tool call in this conversation",
                    orphans.join(", ")
                )
            };

            return Err(self
                .agent
                .storage_error(format!("this turn cannot be sent: {detail}")));
        }

        // The caller's turn is recorded whether or not `repair` kept it in the
        // request. `repair` never writes back, so content it drops from a
        // loaded transcript stays in storage and is dropped again next time,
        // and the caller's turn follows the same rule. Discarding it would
        // return `Ok` while the message existed nowhere.
        let steps = Steps {
            storage: &mut self.storage,
            cache: &mut self.cache,
            unsaved: vec![turn],
            inbox: &self.inbox,
            loaded,
        };
        let run = self
            .agent
            .run_loop(history, steps, cx, sink.as_deref_mut())
            .await?;

        self.hand_off(run, active, cx, sink).await
    }
}

/// The prepared member called `name`.
fn member(members: &[(String, Agent)], name: &str) -> Agent {
    members
        .iter()
        .find(|(member, _)| member == name)
        .map(|(_, agent)| agent.clone())
        .expect("the team holds every name it hands to")
}

/// The member the transcript last handed to, or the team's start. A handoff
/// counts when its call's result is exactly `transferred to <name>`, which a
/// denied or unanswered call never has.
fn active_member(stored: &[Message], team: &TeamPart) -> String {
    let answered = |id: &str, name: &str| {
        stored.iter().any(|message| {
            message.role == Role::Tool
                && message.content.iter().any(|content| {
                    matches!(content, InputContent::ToolResult { call_id, output, .. }
                        if call_id == id && *output == format!("transferred to {name}"))
                })
        })
    };
    for message in stored.iter().rev() {
        if message.role != Role::Assistant {
            continue;
        }
        let handed = message.content.iter().find_map(|content| match content {
            InputContent::ToolCall { id, name, .. } => {
                let to = name.strip_prefix("transfer_to_")?;
                let known = team.members.iter().any(|(member, _)| member == to);
                (known && answered(id, to)).then(|| to.to_string())
            }
            _ => None,
        });
        if let Some(to) = handed {
            return to;
        }
    }
    team.start.clone()
}

/// Whether the model still owes the conversation a turn.
fn is_unfinished(stored: &[Message]) -> bool {
    stored.last().is_some_and(|last| match last.role {
        Role::User | Role::Tool => true,
        Role::Assistant => !unanswered(stored).is_empty(),
        Role::System | Role::Developer => false,
    })
}

/// Whether the active member already made its forced call, which is so when
/// `stored` ends in tool results, unless they hand the conversation to it.
fn already_called(stored: &[Message], active: Option<&str>) -> bool {
    let handed = active.map(|name| format!("transferred to {name}"));
    let mut results = stored
        .iter()
        .rev()
        .take_while(|message| message.role == Role::Tool)
        .flat_map(|message| message.content.iter())
        .peekable();
    results.peek().is_some()
        && !results.any(|content| {
            matches!(content, InputContent::ToolResult { output, .. }
                if Some(output) == handed.as_ref())
        })
}

/// The user messages since the last answer, which are the one that began the
/// run and those its inbox delivered.
fn asked(stored: &[Message]) -> Vec<Message> {
    let is_call = |content: &InputContent| matches!(content, InputContent::ToolCall { .. });
    let from = stored
        .iter()
        .rposition(|message| {
            message.role == Role::Assistant && !message.content.iter().any(is_call)
        })
        .map_or(0, |answer| answer + 1);
    stored[from..]
        .iter()
        .filter(|message| message.role == Role::User)
        .cloned()
        .collect()
}

/// Puts the `asked` messages the memory left out back into `history`, ahead of
/// the steps it kept. A send never loses them, since the memory sees only what
/// came before.
fn keep_asked(history: &mut Vec<Message>, asked: &[Message]) {
    // Matched newest first, since a memory drops the oldest.
    let mut missing = asked.len();
    let mut at = history.len();
    while missing > 0 {
        let kept = history[..at].iter().rposition(|m| *m == asked[missing - 1]);
        let Some(kept) = kept else { break };
        at = kept;
        missing -= 1;
    }
    let first_step = history.iter().position(|m| m.role == Role::Assistant);
    let at = first_step.map_or(at, |step| step.min(at));
    history.splice(at..at, asked[..missing].iter().cloned());
}

/// The calls of the last model turn that have no result yet.
fn unanswered(messages: &[Message]) -> Vec<ToolCall> {
    let mut answered = Vec::new();
    for message in messages.iter().rev() {
        if message.role == Role::Tool {
            for content in message.content.iter() {
                if let InputContent::ToolResult { call_id, .. } = content {
                    answered.push(call_id.as_str());
                }
            }
            continue;
        }
        return message
            .content
            .iter()
            .filter_map(|content| match content {
                InputContent::ToolCall {
                    id,
                    name,
                    arguments,
                } if !answered.contains(&id.as_str()) => Some(ToolCall {
                    id: id.clone(),
                    name: name.clone(),
                    arguments: arguments.clone(),
                }),
                _ => None,
            })
            .collect();
    }
    Vec::new()
}
