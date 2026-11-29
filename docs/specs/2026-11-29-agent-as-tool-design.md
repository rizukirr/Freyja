---
title: agent-as-tool
date: 2026-11-29
status: approved
---

# agent-as-tool: Design

## Problem

A main agent cannot hand work to another agent without a hand-written `Tool` that owns an `Agent`. Written that way, the inner agent's tokens never reach the outer `Run::usage`, and the outer `token_budget` does not count them.

## Goals

1. `Agent::into_tool(name, description)` returns `AgentTool`, a `Tool` taking one required string argument `task`. A call runs the inner agent on `task` with no history and returns its final answer. Criterion: a test in `tests/agent_tool.rs` runs an outer agent that calls the tool, and finds that the inner model received the task text as its only user message and the outer model received the inner answer as the tool result.
2. The `Context` of the outer run reaches the inner agent's tools. Criterion: a test reads a value from the context inside an inner tool.
3. `Tool` gains `call_metered`, defaulting to `call` with no usage, and `MeteredFuture` is exported. The outer run adds the reported usage to `Run::usage`. Criterion: a test sums the outer and inner usage exactly, and a second test does the same with a hand-written tool that overrides `call_metered`.
4. The outer token budget counts tool usage, and the outer run stops with `StopReason::OverBudget` after the tools when they take it over, without another model call. Criterion: a test with a budget between the outer call's usage and the total finds `OverBudget`, one turn, and one outer model request.
5. An inner run that does not end `Answered`, or that fails, reaches the outer model as a tool result starting `error:`, and the outer run carries on. The usage of an inner run that ended without answering is counted. Criterion: one test for an inner provider failure and one for an inner run that hits its turn limit, the second also checking the usage.
6. Arguments that are not an object with a string `task` reach the model as an `error:` result. Criterion: a test calls the tool with `{}`.
7. The `Timeout` wrapper example on `Tool` forwards `call_metered`, and its doc says a wrapper must. Criterion: `cargo --offline test --doc --all-features` passes and the example contains `fn call_metered`.
8. Documented. freyja-web `docs/building-an-agent.md` gains a section on an agent as a tool, including that the outer guard and hooks see only the one call, and `docs/reference/tools.md` documents `call_metered`. freyja `CHANGELOG.md` gets an Added entry under Unreleased and the README Phase 4 line says this part ships. Criterion: `npm test` and `npm run build` pass in freyja-web, both pages name `into_tool` or `call_metered`, and `grep -l into_tool CHANGELOG.md README.md` lists both.
9. Nothing else changes. Criterion: `cargo --offline test --all-features`, `cargo --offline test`, `cargo --offline test -p downstream`, `cargo --offline clippy --all-features --all-targets -- -D warnings` and `RUSTDOCFLAGS='-D warnings' cargo --offline doc --no-deps --all-features` pass.

## Non-goals

- Streaming the inner agent's events into the outer stream.
- Giving the inner agent the outer conversation, or keeping inner history between calls.
- Handing control over so the inner agent answers the user.
- Limiting the inner run to what is left of the outer budget.
- Counting the tokens of an inner run that returned an error.
- Applying the outer guard or hooks to the inner agent's tools.
- Reporting tool usage to `Hook::after_tool` or `Tracing`.

## Constraints

- Rust 2024, MSRV 1.88. No new dependency.
- Existing `Tool` implementations keep compiling.
- No live LLM calls.
- Run limits: at most 3 verify rounds, at most $0 on paid runs.

## Approach

Pushback: a hand-written tool already delegates, so the only new value is the token accounting and a ready-made wrapper. The user asked for it.

`src/agent_tool.rs` holds `AgentTool { agent, name, description }`. `call_metered` parses `{"task": String}`, runs `agent.conversation(Vec::new()).send_with(task, cx)`, and maps the result: `Answered` gives the answer, any other stop gives `ToolError::Execution` naming the stop, an `Err` gives `ToolError::Execution` with the error. Usage is the inner run's, absent on `Err`. `call` drops the usage. In `run_loop`, `dispatch` also returns the usage, which is added to the run's sum, and after the tool results are pushed the budget is checked again.

## Alternatives considered

- A meter placed in `Context`. `Context` is the caller's, shared and not cloneable, so the run cannot attach its own per-run meter.
- A doc(hidden) method. Community tools that call a model could not report their tokens.

## Testing

`tests/agent_tool.rs` drives both agents with `ScriptedModel`.

## Open questions

N/A: the user settled both.
