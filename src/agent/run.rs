use super::skill::{self, Loaded};
use super::summary::{self, Summary};
use super::{Agent, AgentEvent, Budget, Cancel, Cost, Decision, Inbox, Run, StopReason, ToolCall};
use crate::{
    Context, Error, GenerateRequest, GenerateResponse, Message, OutputContent, ResponseStatus,
    State, Storage, ToolChoice, Usage,
};
use futures_util::StreamExt;
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::sync::Mutex;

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

/// The caller's event callback, shared by the tool calls of one turn.
///
/// The calls run in one task and the lock is held only while the callback
/// runs, so no call ever waits for it.
type Events<'a> = Mutex<Option<&'a mut (dyn FnMut(AgentEvent) + Send + 'a)>>;

/// Hands `event` to the callback, if there is one.
fn emit(events: &Events<'_>, event: impl FnOnce() -> AgentEvent) {
    let mut sink = events
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(sink) = sink.as_deref_mut() {
        sink(event());
    }
}

/// Where a run saves its steps as they finish.
pub(crate) struct Steps<'s> {
    pub(crate) storage: &'s mut dyn Storage,
    /// The conversation's state, where `storage` keeps none.
    pub(crate) cache: &'s mut HashMap<String, Value>,
    /// Messages the run sends that `storage` does not hold yet, oldest first.
    pub(crate) unsaved: Vec<Message>,
    /// What the caller sends while the run goes on.
    pub(crate) inbox: &'s Inbox,
    /// The skills loaded so far, also by messages the agent's memory left out.
    pub(crate) loaded: Vec<Loaded>,
}

impl Agent {
    /// Runs the tool loop over `messages`. See `run_inner`.
    pub(crate) async fn run_loop(
        &self,
        messages: Vec<Message>,
        steps: Steps<'_>,
        cx: &Context,
        sink: Option<&mut (dyn FnMut(AgentEvent) + Send + '_)>,
    ) -> Result<Run, Error> {
        let zero = Usage::default();
        Self::spanned(self.run_inner(messages, steps, cx, sink, zero, false)).await
    }

    /// The system instruction and the skills `sent` no longer holds, as one
    /// message or none. One, because the chat template of some local models
    /// refuses a second system message.
    fn instruction(&self, loaded: &[Loaded], sent: &[Message]) -> Vec<Message> {
        let parts: Vec<String> = self
            .system
            .iter()
            .cloned()
            .chain(skill::dropped(loaded, sent))
            .collect();
        match parts.is_empty() {
            true => Vec::new(),
            false => vec![Message::text(crate::Role::System, parts.join("\n\n"))],
        }
    }

    /// Appends what `steps` holds unsaved, if anything.
    async fn save(&self, steps: &mut Steps<'_>) -> Result<(), Error> {
        if steps.unsaved.is_empty() {
            return Ok(());
        }
        steps
            .storage
            .append(core::mem::take(&mut steps.unsaved))
            .await
            .map_err(|error| self.storage_error(format!("storage append: {error}")))
    }

    /// The summary an earlier run saved, when this agent summarizes and no
    /// memory changed which messages `transcript` starts with.
    async fn saved_summary(
        &self,
        transcript: &[Message],
        steps: &mut Steps<'_>,
    ) -> Option<Summary> {
        if self.summarize.is_none() || self.memory.is_some() {
            return None;
        }
        let mut state = State::cached(&mut *steps.storage, &mut *steps.cache);
        let value = state.get(summary::KEY).await.ok().flatten()?;
        serde_json::from_value::<Summary>(value)
            .ok()
            .filter(|summary| summary.fits(transcript))
    }

    /// Makes `summary` cover the first `covers` of `messages`, with one model
    /// call. A call that fails leaves it as it was. `Err` holds the reason the
    /// run was cancelled meanwhile.
    async fn summarize(
        &self,
        messages: &[Message],
        covers: usize,
        summary: &mut Option<Summary>,
        steps: &mut Steps<'_>,
        cx: &Context,
        usage: &mut Usage,
    ) -> Result<(), String> {
        let Some(summary::Setting { summarizer, .. }) = &self.summarize else {
            return Ok(());
        };
        let older = summary::older(messages, summary.as_ref(), covers);
        let call = summarizer.respond(&older);
        #[cfg(feature = "tracing")]
        let call = async {
            let span = super::otel::chat(summarizer.model.name(), summarizer.model_id.as_deref());
            let result = tracing::Instrument::instrument(call, span.clone()).await;
            super::otel::record_chat(&span, &result);
            result
        };
        let Ok(response) = unless_cancelled(call, cx).await? else {
            return Ok(());
        };
        charge(&response, usage, cx);
        let Ok(text) = summarizer.read(&response) else {
            return Ok(());
        };
        let made = Summary { covers, text };
        if self.memory.is_none()
            && let Ok(value) = serde_json::to_value(&made)
        {
            // One that fails to save is made again by a later run, which
            // costs a call and loses nothing.
            let mut state = State::cached(&mut *steps.storage, &mut *steps.cache);
            let _ = state.set(summary::KEY, value).await;
        }
        *summary = Some(made);
        Ok(())
    }

    /// Adds `messages` from the inbox to the run, and saves them at once, so
    /// they are in storage whatever happens to the request carrying them.
    async fn deliver(
        &self,
        messages: Vec<Message>,
        transcript: &mut Vec<Message>,
        steps: &mut Steps<'_>,
    ) -> Result<(), Error> {
        transcript.extend(messages.iter().cloned());
        steps.unsaved.extend(messages);
        self.save(steps).await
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
    /// tool calls included, nests under the span, and so do the `chat` and
    /// `execute_tool` spans of `super::otel`. The OpenTelemetry fields name it
    /// `invoke_agent`.
    #[cfg(feature = "tracing")]
    pub(crate) async fn spanned<F>(run: F) -> Result<Run, Error>
    where
        F: Future<Output = Result<Run, Error>>,
    {
        use tracing::Instrument;
        use tracing::field::{Empty, debug, display};

        use super::otel::{error_type, int, record_error};

        let span = tracing::info_span!(
            target: "freyja",
            "run",
            otel.name = "invoke_agent",
            otel.status_code = Empty,
            gen_ai.operation.name = "invoke_agent",
            gen_ai.usage.input_tokens = Empty,
            gen_ai.usage.output_tokens = Empty,
            "error.type" = Empty,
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
                let usage = &run.usage;
                span.record("gen_ai.usage.input_tokens", int(usage.input_tokens));
                span.record("gen_ai.usage.output_tokens", int(usage.output_tokens));
                span.record("stop", debug(&run.stop));
                span.record("turns", int(run.turns as u64));
                span.record("input_tokens", int(usage.input_tokens));
                span.record("output_tokens", int(usage.output_tokens));
                span.record("total_tokens", int(usage.total_tokens));
            }
            Err(error) => {
                record_error(&span, &error_type(error));
                span.record("error", display(error));
            }
        }
        result
    }

    /// Runs the tool loop over `transcript`, saving each step as it finishes.
    ///
    /// Crate-private: the public way in is [`crate::Conversation::send`]. A
    /// step is one model reply, or the results of the tools one reply asked
    /// for. What `steps` holds unsaved on entry goes in with the first reply,
    /// so a run whose first request fails stores nothing, and one that fails
    /// later leaves every finished step for [`crate::Conversation::resume`].
    ///
    /// `ToolChoice::Required` is sent on the first turn only and downgraded to
    /// `ToolChoice::Auto` afterwards. Left in place it would force a tool call
    /// every round, and the model could never produce a final answer.
    ///
    /// Each request holds `transcript` with its tool output shortened to the
    /// agent's limits, and its older steps replaced by a summary once the
    /// agent made one. A skill the model read is never shortened, and goes
    /// after the system instruction once its result is no longer sent. `steps`
    /// saves every step whole.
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
        mut transcript: Vec<Message>,
        mut steps: Steps<'_>,
        cx: &Context,
        mut sink: Option<&mut (dyn FnMut(AgentEvent) + Send + '_)>,
        spent: Usage,
        resumed: bool,
    ) -> Result<Run, Error> {
        let mut request = self.template.clone();
        if resumed && request.tool_choice == Some(ToolChoice::Required) {
            request.tool_choice = Some(ToolChoice::Auto);
        }
        request.tools = self.definitions.clone();

        let mut usage = spent;
        let mut answer = String::new();
        let mut stop = StopReason::MaxTurns;
        let mut turns = 0usize;

        let mut summary = self.saved_summary(&transcript, &mut steps).await;
        // The tokens the last call reported, and how many messages they cover.
        let mut measured: Option<(u64, usize)> = None;

        for turn in 0..self.max_turns {
            if shared_spent(cx) {
                stop = StopReason::OverBudget;
                break;
            }

            if let Some(reason) = cx.get::<Cancel>().and_then(Cancel::reason) {
                stop = StopReason::Stopped(reason);
                break;
            }

            // The caller's own message is still unsaved before the first
            // reply, and saving it here would store it even when that first
            // request fails. What arrived since waits one turn instead.
            if steps.unsaved.is_empty() {
                self.deliver(steps.inbox.take_sent(), &mut transcript, &mut steps)
                    .await?;
            }

            // Built anew from the whole transcript for every request. A message
            // shares its content, so this copies pointers, and text only where
            // an output is shortened.
            let visible =
                super::shorten::visible(&transcript, self.output_limits, !self.skills.is_empty());
            skill::note(&self.skills, &transcript, &mut steps.loaded);
            let covers = self.summarize.as_ref().and_then(|setting| {
                let sent = match steps.loaded.is_empty() {
                    true => Vec::new(),
                    false => summary::condensed(visible.clone(), summary.as_ref()),
                };
                summary::cut(
                    &self.instruction(&steps.loaded, &sent),
                    &visible,
                    summary.as_ref(),
                    measured,
                    setting.tokens,
                )
            });
            if let Some(covers) = covers {
                if let Err(reason) = self
                    .summarize(&visible, covers, &mut summary, &mut steps, cx, &mut usage)
                    .await
                {
                    stop = StopReason::Stopped(reason);
                    break;
                }
                if self.over_budget(usage.total_tokens, cx) {
                    stop = StopReason::OverBudget;
                    break;
                }
            }
            let sent = summary::condensed(visible, summary.as_ref());
            request.messages = self.instruction(&steps.loaded, &sent);
            request.messages.extend(sent);

            if let Some(reason) =
                super::hook::first_stop(&self.hooks, |hook| hook.before_model(&request, cx))
            {
                stop = StopReason::Stopped(reason);
                break;
            }
            let started = std::time::Instant::now();

            #[cfg(feature = "tracing")]
            let span = super::otel::chat(self.model.name(), request.model.as_deref());
            let call = async {
                let result = match sink.as_deref_mut() {
                    Some(sink) => self.stream_turn(&request, sink).await,
                    None => self.model.generate(&request).await,
                };
                #[cfg(feature = "tracing")]
                super::otel::record_chat(&span, &result);
                result
            };
            #[cfg(feature = "tracing")]
            let call = tracing::Instrument::instrument(call, span.clone());
            // Raced against the signal, so a cancelled request does not wait
            // for a long generation to end. The dropped call spends nothing
            // the run can count.
            let response = match unless_cancelled(call, cx).await {
                Ok(response) => response?,
                Err(reason) => {
                    stop = StopReason::Stopped(reason);
                    break;
                }
            };

            turns += 1;
            charge(&response, &mut usage, cx);

            let refusal = response.content.iter().find_map(|content| match content {
                OutputContent::Refusal(text) => Some(text.clone()),
                _ => None,
            });

            let elapsed = started.elapsed();
            // Saved before the hooks and the tools, so a run that dies from
            // here on leaves the reply in storage and its calls waiting.
            let reply = response.to_message();
            transcript.push(reply.clone());
            measured = response
                .usage
                .filter(|usage| usage.input_tokens > 0)
                .map(|usage| (usage.input_tokens + usage.output_tokens, transcript.len()));
            steps.unsaved.push(reply);
            self.save(&mut steps).await?;

            if let Some(reason) = super::hook::first_stop(&self.hooks, |hook| {
                hook.after_model(&response, elapsed, cx)
            }) {
                answer = response.output_text();
                stop = StopReason::Stopped(reason);
                break;
            }

            if self.over_budget(usage.total_tokens, cx) {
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

            if turn == 0 && request.tool_choice == Some(ToolChoice::Required) {
                request.tool_choice = Some(ToolChoice::Auto);
            }

            if !response.has_tool_calls() {
                // Left in the inbox when the run cannot make another request,
                // so this answer is returned instead of a limit.
                let cancelled = cx.get::<Cancel>().is_some_and(Cancel::is_cancelled);
                let next = if cancelled || turn + 1 == self.max_turns {
                    Vec::new()
                } else {
                    steps.inbox.take_next()
                };
                if next.is_empty() {
                    answer = response.output_text();
                    stop = StopReason::Answered;
                    break;
                }
                self.deliver(next, &mut transcript, &mut steps).await?;
                continue;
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
                .collect::<Vec<Option<String>>>();
            let transfer = self.transfer_target(&calls, &denials);
            let (results, tool_stop) = self
                .run_calls(&calls, denials, cx, &mut usage, sink.as_deref_mut())
                .await;
            transcript.extend(results.iter().cloned());
            steps.unsaved.extend(results);
            self.save(&mut steps).await?;
            if let Some(reason) = tool_stop {
                stop = StopReason::Stopped(reason);
                break;
            }

            // Tools that call a model spend too, so the budget is checked
            // again before the next request.
            if self.over_budget(usage.total_tokens, cx) {
                answer = response.output_text();
                stop = StopReason::OverBudget;
                break;
            }

            if let Some(to) = transfer {
                answer = response.output_text();
                stop = StopReason::HandedOff(to);
                break;
            }
        }

        // Only a run stopped before its first reply has anything left here:
        // the caller's message.
        self.save(&mut steps).await?;

        Ok(Run {
            answer,
            stop,
            usage,
            turns,
            agent: None,
            endpoint: self.endpoint(),
        })
    }

    /// Whether `total` tokens reach this agent's budget, or a budget or cost
    /// limit shared through `cx` is reached.
    pub(crate) fn over_budget(&self, total: u64, cx: &Context) -> bool {
        self.token_budget.is_some_and(|budget| total >= budget) || shared_spent(cx)
    }

    /// The member named by the first allowed `transfer_to_<name>` call, when
    /// the team gave this agent that transfer.
    pub(crate) fn transfer_target(
        &self,
        calls: &[ToolCall],
        denials: &[Option<String>],
    ) -> Option<String> {
        calls.iter().zip(denials).find_map(|(call, denial)| {
            let name = call.name.strip_prefix("transfer_to_")?;
            (denial.is_none() && self.transfers.iter().any(|member| member == name))
                .then(|| name.to_string())
        })
    }

    /// The guard's answer for one call, `Allow` when there is no guard.
    pub(crate) fn decide(&self, call: &ToolCall, cx: &Context) -> Decision {
        self.guard
            .as_ref()
            .map_or(Decision::Allow, |guard| guard(call, cx))
    }

    /// Runs one turn's calls concurrently, and returns their result messages
    /// in the order requested and the first hook stop. `denials` holds, for
    /// each call, why it may not run. `sink` hears of each call as it starts
    /// and as it finishes.
    pub(crate) async fn run_calls(
        &self,
        calls: &[ToolCall],
        denials: Vec<Option<String>>,
        cx: &Context,
        usage: &mut Usage,
        sink: Option<&mut (dyn FnMut(AgentEvent) + Send + '_)>,
    ) -> (Vec<Message>, Option<String>) {
        let events: Events<'_> = Mutex::new(match sink {
            Some(sink) => Some(sink),
            None => None,
        });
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
            .map(|(call, denial)| self.dispatch(call, denial, cx, &events))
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
                *usage += tool_usage;
            }
            if tool_stop.is_none() {
                tool_stop = stopped;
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

    /// Runs one requested call with [`Agent::call_tool`], and reports its
    /// output.
    async fn dispatch(
        &self,
        call: &ToolCall,
        denial: Option<String>,
        cx: &Context,
        events: &Events<'_>,
    ) -> (String, Option<String>, Option<Usage>) {
        let done = self.call_tool(call, denial, cx, events).await;
        emit(events, || AgentEvent::ToolResult {
            id: call.id.clone(),
            name: call.name.clone(),
            output: done.0.clone(),
        });
        done
    }

    /// Runs one requested call, turning every refusal and failure into text
    /// for the model.
    ///
    /// The caller evaluates the guard and passes a denial, so no call reaches
    /// a tool without passing it.
    async fn call_tool(
        &self,
        call: &ToolCall,
        denial: Option<String>,
        cx: &Context,
        events: &Events<'_>,
    ) -> (String, Option<String>, Option<Usage>) {
        let ToolCall {
            name, arguments, ..
        } = call;
        if let Some(reason) = denial {
            let output = format!("denied: {reason}");
            let stop = super::hook::first_stop(&self.hooks, |hook| {
                hook.after_tool(call, &output, std::time::Duration::ZERO, cx)
            });
            return (output, stop, None);
        }
        if let Some(reason) =
            super::hook::first_stop(&self.hooks, |hook| hook.before_tool(call, cx))
        {
            return (format!("stopped: {reason}"), Some(reason), None);
        }
        if let Some(reason) = cx.get::<Cancel>().and_then(Cancel::reason) {
            return (format!("stopped: {reason}"), Some(reason), None);
        }
        let started = std::time::Instant::now();
        #[cfg(feature = "tracing")]
        let span = super::otel::execute_tool(call);
        let run = async {
            match self.tools.iter().find(|tool| tool.name() == name.as_str()) {
                Some(tool) => {
                    emit(events, || AgentEvent::ToolStart {
                        id: call.id.clone(),
                        name: name.clone(),
                        arguments: arguments.clone(),
                    });
                    let (result, usage) = tool.call_metered(arguments, cx).await;
                    #[cfg(feature = "tracing")]
                    if result.is_err() {
                        super::otel::record_error(&span, "_OTHER");
                    }
                    (
                        result.unwrap_or_else(|error| format!("error: {error}")),
                        usage,
                    )
                }
                None => {
                    #[cfg(feature = "tracing")]
                    super::otel::record_error(&span, "unknown_tool");
                    (format!("error: unknown tool '{name}'"), None)
                }
            }
        };
        #[cfg(feature = "tracing")]
        let run = tracing::Instrument::instrument(run, span.clone());
        let (output, usage) = run.await;
        let elapsed = started.elapsed();
        let stop = super::hook::first_stop(&self.hooks, |hook| {
            hook.after_tool(call, &output, elapsed, cx)
        });
        (output, stop, usage)
    }
}

/// Adds what `response` used to `usage` and to every budget in `cx`.
fn charge(response: &GenerateResponse, usage: &mut Usage, cx: &Context) {
    let Some(used) = response.usage else {
        return;
    };
    *usage += used;
    if let Some(budget) = cx.get::<Budget>() {
        budget.charge(&used);
    }
    if let Some(cost) = cx.get::<Cost>() {
        cost.charge(&response.model, &used);
    }
}

/// What `call` returns, or the reason a [`Cancel`] in `cx` was tripped first.
async fn unless_cancelled<T>(call: impl Future<Output = T>, cx: &Context) -> Result<T, String> {
    use futures_util::future::{Either, select};
    let Some(cancel) = cx.get::<Cancel>() else {
        return Ok(call.await);
    };
    match select(std::pin::pin!(call), std::pin::pin!(cancel.cancelled())).await {
        Either::Left((output, _)) => Ok(output),
        Either::Right((reason, _)) => Err(reason),
    }
}

/// Whether a [`Budget`] or a [`Cost`] limit in `cx` is reached.
fn shared_spent(cx: &Context) -> bool {
    cx.get::<Budget>().is_some_and(Budget::is_spent) || cx.get::<Cost>().is_some_and(Cost::is_spent)
}
