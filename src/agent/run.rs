use super::{Agent, AgentEvent, Budget, Cancel, Cost, Decision, Run, StopReason, ToolCall};
use crate::{
    Context, Error, GenerateRequest, GenerateResponse, Message, OutputContent, ResponseStatus,
    Storage, ToolChoice, Usage,
};
use futures_util::StreamExt;
use std::future::Future;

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

/// Where a run saves its steps as they finish.
pub(crate) struct Steps<'s> {
    pub(crate) storage: &'s mut dyn Storage,
    /// Messages the run sends that `storage` does not hold yet, oldest first.
    pub(crate) unsaved: Vec<Message>,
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

    /// Runs the tool loop over `messages`, saving each step as it finishes.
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
        messages: Vec<Message>,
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
        request.messages = messages;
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

            if shared_spent(cx) {
                if self.system.is_some() {
                    request.messages.remove(0);
                }
                stop = StopReason::OverBudget;
                break;
            }

            if let Some(reason) = cx.get::<Cancel>().and_then(Cancel::reason) {
                if self.system.is_some() {
                    request.messages.remove(0);
                }
                stop = StopReason::Stopped(reason);
                break;
            }

            if let Some(reason) =
                super::hook::first_stop(&self.hooks, |hook| hook.before_model(&request, cx))
            {
                if self.system.is_some() {
                    request.messages.remove(0);
                }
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
            let response = match cx.get::<Cancel>() {
                Some(cancel) => {
                    let cancelled = cancel.cancelled();
                    match futures_util::future::select(
                        std::pin::pin!(call),
                        std::pin::pin!(cancelled),
                    )
                    .await
                    {
                        futures_util::future::Either::Left((response, _)) => Some(response),
                        futures_util::future::Either::Right((reason, _)) => {
                            stop = StopReason::Stopped(reason);
                            None
                        }
                    }
                }
                None => Some(call.await),
            };

            if self.system.is_some() {
                request.messages.remove(0);
            }

            let response = match response {
                None => break,
                Some(Ok(response)) => response,
                Some(Err(error)) => return Err(error),
            };

            turns += 1;
            if let Some(turn_usage) = response.usage {
                usage += turn_usage;
                if let Some(budget) = cx.get::<Budget>() {
                    budget.charge(&turn_usage);
                }
                if let Some(cost) = cx.get::<Cost>() {
                    cost.charge(&response.model, &turn_usage);
                }
            }

            let refusal = response.content.iter().find_map(|content| match content {
                OutputContent::Refusal(text) => Some(text.clone()),
                _ => None,
            });

            // Saved before the hooks and the tools, so a run that dies from
            // here on leaves the reply in storage and its calls waiting.
            let reply = response.to_message();
            request.messages.push(reply.clone());
            steps.unsaved.push(reply);
            self.save(&mut steps).await?;

            let elapsed = started.elapsed();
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
                .collect::<Vec<Option<String>>>();
            let transfer = self.transfer_target(&calls, &denials);
            let (results, tool_stop) = self
                .run_calls(&calls, denials, cx, &mut usage, sink.as_deref_mut())
                .await;
            request.messages.extend(results.iter().cloned());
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
                *usage += tool_usage;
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

/// Whether a [`Budget`] or a [`Cost`] limit in `cx` is reached.
fn shared_spent(cx: &Context) -> bool {
    cx.get::<Budget>().is_some_and(Budget::is_spent) || cx.get::<Cost>().is_some_and(Cost::is_spent)
}
