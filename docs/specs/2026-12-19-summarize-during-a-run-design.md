---
title: summarize-during-a-run
date: 2026-12-19
status: approved
---

# summarize-during-a-run: Design

## Problem

A run's requests grow with every step. Tool output limits slow that down, but a run of many steps still reaches the model's context limit, and the provider then refuses the request. `Window::summarize` cannot help, since a `Memory` decides once, before the run's first model call.

## Goals

1. A run that gets close to the limit summarizes its older steps and goes on. Criterion: with `Agent::summarize_at(tokens, summarizer)`, once the next request would reach `tokens`, one summarizing call is made before it, and that request holds the summary in place of the older steps, and the newest step unchanged.
2. Size is measured from what the provider reports. Criterion: the size is the last reply's input and output tokens plus an estimate of the messages added since. With no reported usage it is an estimate of the whole request. Below `tokens` no summarizing call is made.
3. The model keeps what it needs to go on. Criterion: after a summary, the request still holds the system instruction, every pinned message, the latest user message word for word, and the newest model reply with everything after it. No tool call is separated from its result.
4. A second summary builds on the first. Criterion: the second summarizing request holds the first summary and only the steps since, not the steps the first one covered.
5. Storage keeps every step whole. Criterion: after a summarized run, storage holds every message of the run unchanged and no summary message.
6. A later `send` or `resume` reuses the summary. Criterion: with no memory set, the first request of the next `send`, and of a `resume` after a failed run in a new `Conversation` over storage that keeps state, holds the summary in place of the steps it covers, with no new summarizing call.
7. The summarizing call is paid for like any other. Criterion: its usage is in `Run::usage` and charged to a `Budget` and a `Cost` in the context, a run it takes over its budget stops with `OverBudget` before the next model call, and a `Cancel` tripped during it stops the run.
8. A failed summary does not fail the run. Criterion: when the summarizing call errors, the request is sent as it would have been without the setting, and a summary is tried again before the next model call.
9. Nothing changes without the setting. Criterion: every existing test passes unedited.

## Non-goals

- Recovering from a provider's context-length error after the fact.
- An event or a hook call for the summary.
- Changing `Memory`, `Window::summarize` or what `Conversation::summary` returns.
- Knowing each model's context size. The caller gives the number.
- Saving the summary when a memory is set. The memory decides what a run starts from, and the summary lasts for that run.

## Constraints

Run limits: at most 3 verify rounds, at most $0 on paid runs.

- No change to the `Storage` and `Memory` traits, to the stored transcript format, or to dependencies.
- One new state key, `freyja.run_summary`, holding how many leading messages the summary covers and its text.
- No edit to an existing test's assertions.
- `send`, `resume` and `ask` futures stay `Send`.
- MSRV 1.88.

## Approach

Pushback outcome: the larger framing. Calling the agent's memory before every model call would reuse `Window::summarize`, but that memory builds each summary from all the raw turns, so on a long run the summarizing request itself outgrows the context.

New public method, named here on purpose: `Agent::summarize_at(self, tokens: u64, summarizer: Summarizer) -> Self`. Off by default.

A new private module, `src/agent/summary.rs`, holds the setting, the saved record and three pure functions: the estimate of a list of messages, where to cut, and the request's messages under a summary.

The loop keeps the full transcript, as it does for tool output limits, and the current summary beside it as a count of leading messages covered and a text. Each request is built from the transcript: shorten tool output, then replace the covered messages with the pinned ones among them, the latest user message if none comes later, and one user message holding the summary.

The cut falls before a message that holds no tool result, which in a repaired transcript never separates a call from its result. It keeps the newest messages whose estimated size is at most half of `tokens`, scaled by how far the estimate is from the measured size, and always the last model reply and everything after it. Keeping half leaves room for several steps before the next summary. When nothing older is left to summarize, no call is made.

The summarizer reads the previous summary and the newly covered messages as the model saw them, with tool output shortened.

The summary is saved through the conversation's state, with the same fallback to the conversation's own cache that memory uses, and only when no memory is set. A record covering more messages than are held is ignored, as `Window::summarize` does. A failure to save costs a summarizing call later and loses nothing.

`Summarizer` gains crate-private access to the whole response, so its usage is counted even when the text is unusable. With the `tracing` feature the call runs in a `chat` span, so the spans add up to the run's usage.

## Alternatives considered

- Running the agent's memory before every model call. It is the least code, and it fails on the long runs this is for, as said above. It also counts full tool output where the request holds it shortened.
- Dropping older steps without a summary. It needs no model call, but the model repeats work it no longer sees.
- Reacting to the provider's context-length error. It needs no number from the caller, but every provider words the error differently, and the failed request has been paid for in time.

## Testing

Offline tests with `ScriptedModel` in a new `tests/summarize_run.rs` for goals 1 to 9, and unit tests beside the cut. The existing suite, clippy with all features, rustfmt, and docs with warnings denied all pass.

## Open questions

N/A: every question was answered by a ruling in the decision log.
