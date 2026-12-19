---
title: save-each-step
date: 2026-12-19
status: approved
---

# save-each-step: Design

## Problem

`Conversation::send` writes to storage once, after the whole run. A run that makes nine model calls and fails on the tenth stores nothing: the replies that were paid for and the tool results with real side effects are gone. A process that dies mid-run loses the same. `Conversation::resume` continues only a conversation whose last model turn has unanswered tool calls, so even a saved partial run that ends in tool results cannot be continued.

## Goals

1. Every model reply is in storage before any tool it asked for runs. Criterion: a tool that reads the shared backend during its call finds the caller's message and the reply holding its own call.
2. A turn's tool results are in storage before the next model call. Criterion: a run whose second model call fails returns `Err`, and storage holds the caller's message, the reply with its calls, and the results.
3. `resume` continues a run from its last finished step. Criterion: after the failure in goal 2, also from a reopened `JsonlStorage` file, `resume` makes one model call whose request ends in the saved results, runs no tool again, and returns the answer.
4. `resume` settles calls a crash cut off. Criterion: a `send` future dropped while its tool runs leaves that call in `pending`, and `resume` with `Allow` runs it and returns the answer.
5. A run that fails on its first model call stores nothing. Criterion: `a_failed_call_leaves_the_transcript_untouched` passes unedited.
6. A caller can ask whether there is something to continue. Criterion: `Conversation::unfinished` returns false for an empty conversation and after an answer, and true after the failures in goals 2 and 4. `resume` refuses a conversation exactly when it is false.
7. A team continues with the right member. Criterion: when the member handed to fails on its first call, `resume` continues with that member, and `ToolChoice::Required` set on it is still sent on its first request.
8. Nothing else changes. Criterion: every existing test passes unedited, a plain answer is still one append, and a run stopped before its first model call still stores the caller's message.
9. A resumed run still knows its task. Criterion: with a `Window` that keeps fewer turn groups than the run made, or a token window too small for them, the request `resume` makes holds the message that began the run, ahead of the run's kept steps. With a window that kept it, the message is not repeated.

## Non-goals

- Saving each tool result as its own tool finishes. One turn's results are saved together.
- Carrying turn counts, token usage or budgets across `resume`. A resume is a new run, as today.
- Exactly-once tool runs. A tool cut off by a crash can run again on resume, as documented today.
- Retrying a failed run by itself.

## Constraints

Run limits: at most 3 verify rounds, at most $0 on paid runs.

- No change to the `Storage` trait, to any stored format, or to dependencies.
- No edit to an existing test's assertions.
- `send`, `resume` and `ask` futures stay `Send`.
- MSRV 1.88.

## Approach

Pushback outcome: the smaller framing, since the stored messages hold everything a run needs to continue.

The loop in `src/agent/run.rs` receives the storage and the messages not stored yet. It appends after each model reply, before hooks and tools, and again after each turn's tool results. The caller's message goes in the same append as the first reply. Whatever is still unsaved when the loop ends is appended then, which covers a run stopped before its first call. A failed append ends the run with an error. The callers in `src/agent/conversation.rs` stop appending the loop's messages themselves.

A conversation is unfinished when its last stored message is from the user, is a tool result, or is a model reply with unanswered calls. `resume` settles unanswered calls as it does today, and with none waiting goes straight to the model. `decide` is then never called.

`ToolChoice::Required` is sent as `Auto` on a resume that continues after tool results, unless those results are the handoff that made the current member active. It is sent as given when the last message is the caller's.

Behaviour change, named here on purpose: a run that fails after its first model call now leaves its finished steps in storage. Sending the same message again repeats it, so a caller continues with `resume`. The documentation of `send`, `resume`, `JsonlStorage` and the changelog say so.

## Alternatives considered

- A checkpoint in the storage state slot. It could hold turn counts and usage, but a backend that keeps no state would lose it silently, and it would duplicate the transcript.
- Saving only when a run returns an error. It is a smaller diff, but a crash still loses everything.

## Testing

Offline tests with `ScriptedModel` in a new `tests/resume.rs`, one per goal. The existing suite, clippy with all features, rustfmt, and docs with warnings denied all pass.

## Open questions

N/A: every question was answered by a ruling in the decision log.
