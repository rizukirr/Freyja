---
title: pause-resume
date: 2026-11-29
status: approved
---

# pause-resume: Design

## Problem

`Agent::guard` must answer allow or deny at once. A person approving an email or a refund may answer minutes later, after the process has restarted, and the agent loop is private, so a user cannot stop and continue it themselves.

## Goals

1. `Decision` gains `Ask` and is `#[non_exhaustive]`, and `StopReason` gains `Paused`. When the guard answers `Ask` for any call of a turn, the run stops with `Paused` before any tool of that turn runs, and the guard is evaluated once per call. Criterion: a test in `tests/approval.rs` with one allowed and one asked call in a turn finds `Paused`, one turn, and neither tool run.
2. A paused conversation's storage holds the user turn and the model turn with its tool calls, and `Conversation::pending` returns every unanswered call of that last model turn as `PendingCall { id, name, arguments }`. Criterion: a test checks both.
3. `Conversation::resume(decide)` runs the calls `decide` allows, answers the denied ones with `denied: <reason>`, saves the tool results and continues the loop. Criterion: tests for allow and for deny check how often the tool ran, what the model received and that `pending` is empty afterwards.
4. A call the guard denies stays denied without `decide` being asked. If `decide` returns `Ask` for any call, nothing runs and the result is `Paused` with zero turns. Criterion: one test each.
5. Tool results are saved before the next model call. Criterion: a test where the model call after resume fails finds the tool ran once, `pending` empty, and a second `resume` returning an error.
6. `resume` with nothing waiting returns an error. Sending a new message to a paused conversation abandons the waiting calls. Criterion: one test each.
7. The pause survives a restart. Criterion: a test pauses a conversation on a `JsonlStorage` file, drops it, reopens the file in a new conversation and resumes to an answer.
8. `resume_with`, `resume_streaming` and `resume_streaming_with` mirror the `send` family, the futures are `Send`, tool usage reported on resume counts in the returned `Run::usage` and its budget, and with the `tracing` feature a resume is one `run` span. Criterion: tests for the streaming tool-result event and for a `Send` assertion on `resume`, and `cargo --offline test --all-features` passes.
9. A sub-agent that pauses reaches the outer model as an `error:` result. Criterion: one test.
10. Documented. freyja-web `docs/building-an-agent.md` gains a section on asking a person first, and mentions `Paused` in the stop reasons. freyja `CHANGELOG.md` gets a breaking-change entry naming `Decision::Ask`, and the README Phase 4 line says pause and resume ships. Criterion: `npm test` and `npm run build` pass in freyja-web, the page names `Decision::Ask` and `resume`, and `grep -l "Decision::Ask" CHANGELOG.md README.md` lists the changelog.
11. Nothing else breaks. Criterion: `cargo --offline test --all-features`, `cargo --offline test`, `cargo --offline test -p downstream`, `cargo --offline clippy --all-features --all-targets -- -D warnings`, `RUSTDOCFLAGS='-D warnings' cargo --offline doc --no-deps --all-features` and `cargo --offline build --examples --all-features` pass.

## Non-goals

- Resuming an `Agent::ask`, which keeps nothing.
- Pausing inside a sub-agent and resuming it from the outer run.
- Approving some calls of a turn now and others later.
- Exactly-once execution if the process dies while a tool runs.
- A version bump or release.

## Constraints

- Rust 2024, MSRV 1.88. No new dependency. No `Storage` trait change.
- No live LLM calls.
- Run limits: at most 3 verify rounds, at most $0 on paid runs.

## Approach

Pushback: no simpler framing, a send already accepts a trailing unanswered call answered later, but the caller would have to run the tool and build the result itself.

The loop evaluates the guard for every call before dispatch, and breaks with `Paused` if any answer is `Ask`. `Run` gets no new field: the pending calls are read from storage, which works after a restart. `pending` walks the stored transcript back over tool results to the last model turn and returns its unanswered calls. `resume` asks `decide` for each call the guard does not deny, runs the allowed ones through the same code the loop uses, appends the results, then runs the loop on the recalled history with no new turn, starting from the tools' usage.

## Alternatives considered

- A separate `Agent::needs_approval`. Two places deciding what a tool may do. The user prefers the better design over a compatible one.
- Saving the pause in the state slot. The default `Storage` keeps no state, and the transcript already records the calls.

## Testing

`tests/approval.rs` drives `Agent` over `ScriptedModel`.

## Open questions

N/A: the user settled them.
