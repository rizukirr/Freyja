---
title: tool-start-and-finish-events
date: 2026-12-19
status: approved
---

# tool-start-and-finish-events: Design

## Problem

A caller streaming a run learns that a tool finished only once every tool of that turn has finished, and never learns when one starts. With one fast tool and one that takes ten minutes, a program showing progress stays silent for ten minutes and then reports both at once.

## Goals

1. A streamed run reports each tool as it starts. Criterion: `AgentEvent::ToolStart` with the call's id, name and arguments reaches the callback before that tool's code runs.
2. A streamed run reports each tool as it finishes. Criterion: with a slow call requested before a fast one, the fast call's `AgentEvent::ToolResult` arrives while the slow one is still running.
3. What the model sees and what is stored keep the order the model requested. Criterion: in the run of goal 2, the stored tool results are in requested order, slow first.
4. A call that runs no tool is never reported as started. Criterion: a denied call, a call stopped by a hook or a `Cancel`, and a call naming no tool each give one `ToolResult` with the text the model sees, and no `ToolStart`.
5. Tools run by `Conversation::resume` are reported the same way. Criterion: a streamed resume of one allowed call gives its `ToolStart` and then its `ToolResult`.
6. Nothing else changes. Criterion: every existing test passes unedited.

## Non-goals

- Progress from inside a running tool.
- Events from an agent called as a tool. The outer run reports that call like any other.
- Events without `stream`. A `Hook` sees every tool call there.
- Changing how many tools run at once, or which waiting call gets the next slot.

## Constraints

Run limits: at most 3 verify rounds, at most $0 on paid runs.

- No change to the `Storage`, `Tool` or `Hook` traits, to any stored format, or to dependencies.
- No edit to an existing test's assertions.
- `send`, `resume` and `ask` futures stay `Send`.
- MSRV 1.88.

## Approach

Pushback outcome: the smaller framing. One new event, `AgentEvent::ToolStart { id, name, arguments }`, and the existing `AgentEvent::ToolResult` sent when its own tool finishes instead of after the whole turn. `AgentEvent` is `#[non_exhaustive]`, so the new variant breaks no match. The order of `ToolResult` events within a turn becomes the order the tools finish, which the changelog names as a change.

The calls of a turn run concurrently inside one task, and they share the caller's one callback through a `std::sync::Mutex` in `run_calls`. The lock is held only while the callback runs, never across an await, so it is never contended and the futures stay `Send`. `dispatch` sends `ToolStart` right before it calls the tool, after the guard, the hooks and the cancel check have let the call through. `run_calls` sends `ToolResult` as each `dispatch` returns, after the `after_tool` hooks. Results are still collected in requested order.

Every `ToolStart` is followed by a `ToolResult` with the same id, unless the run itself is dropped.

## Alternatives considered

- A new `ToolFinish` event beside an unchanged `ToolResult`. It keeps the order of today's events, and leaves two events saying the same thing at different times.
- A channel from the tool futures to the loop that owns the callback. It needs a second future polled beside the tools to drain it, for what one uncontended lock does.

## Testing

Offline tests with `ScriptedModel` in a new `tests/tool_events.rs`, covering each goal. The slow tool waits for a signal that the callback gives when the fast result arrives, so a late event fails the test by a timeout instead of by timing luck. The existing suite, clippy with all features, rustfmt, and docs with warnings denied all pass.

## Open questions

N/A: every question was answered by a ruling in the decision log.
