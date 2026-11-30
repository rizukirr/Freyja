---
title: handoff
date: 2026-11-30
status: approved
---

# handoff: Design

## Problem

A conversation runs one agent for its whole life. A front desk agent cannot pass a billing question to a billing agent that then talks to the user, and `into_tool` only lets a helper report back.

## Goals

1. `Team::new().agent(name, description, agent)` builds a team, and `team.conversation(start, storage)` returns a `Conversation<S>` whose first message goes to `start`. Criterion: a test in `tests/team.rs` sends a message and finds `run.agent == Some("desk")` and the desk's answer.
2. While an agent of a team is active, it has one tool `transfer_to_<name>` per other member, taking no arguments, whose description names the member and its description. Criterion: a test reads the tool definitions of the desk's first request.
3. When the active agent calls a transfer tool that its guard allows, the call's result is `transferred to <name>`, the turn's other calls run, and the named agent continues the same `send` on the full history under its own system prompt and tools, answering the user. Criterion: a test where the desk transfers to billing finds billing's answer, `run.agent == Some("billing")`, billing's system prompt in the next request, and the desk's earlier messages in it.
4. Later sends go to the agent last handed to, read from storage, so a reopened conversation on the same storage keeps it. Criterion: a test sends again and finds billing answering, and one reopens a `JsonlStorage` file in a new team conversation and finds billing answering.
5. A guard that denies a transfer keeps the current agent, and one that answers `Ask` pauses. `resume` continues with the handoff. Criterion: one test each.
6. More than three handoffs in one send stop with `StopReason::HandedOff(name)`, and the next send goes to that agent. Criterion: a test with two agents that keep transferring.
7. `run.usage` and `run.turns` cover every agent of the send, each agent's own token budget applies to its own part, and streaming emits `AgentEvent::Handoff { from, to }`. Criterion: tests for the sums and the event.
8. A plain `agent.conversation(storage)` and `Agent::ask` behave as before, with `run.agent == None`. Criterion: the existing suites pass and a test checks `None`.
9. Team construction rejects an empty, duplicate or invalid name (outside `[A-Za-z0-9_-]`) and a start that is not a member, with a panic naming the problem. Criterion: `#[should_panic]` tests.
10. Documented. freyja-web `docs/building-an-agent.md` gains a section on handing off, freyja `CHANGELOG.md` an Added entry under Unreleased, and the README Phase 4 line says handoff ships. Criterion: `npm test` and `npm run build` pass, and `grep -l "Team" CHANGELOG.md README.md` lists both.
11. Nothing else breaks: `cargo --offline test --all-features`, `cargo --offline test`, `cargo --offline test -p downstream`, `cargo --offline clippy --all-features --all-targets -- -D warnings`, `RUSTDOCFLAGS='-D warnings' cargo --offline doc --no-deps --all-features` and `cargo --offline build --examples --all-features` pass.

## Non-goals

- Partial history or a summary for the new agent.
- Handoff between teams, or a team inside `into_tool`.
- A version bump or release.

## Constraints

- Rust 2024, MSRV 1.88. No new dependency. No `Storage` change.
- No live LLM calls during the build. A live check runs after verify, with the user's standing go.
- Run limits: at most 3 verify rounds, at most $0 on paid runs during the build.

## Approach

`src/agent/team.rs` holds `Team` and a private transfer tool. `team.conversation` clones each member and adds its transfer tools, and records the transfer targets on the clone in a crate-private field. The loop in `run.rs`, after a turn's calls run, stops with `StopReason::HandedOff(name)` when an allowed transfer call ran. `Conversation` holds the team's prepared members and the start name. Before each send or resume it picks the active member from the stored transcript. After a segment ends `HandedOff`, it appends that segment, switches the active agent, emits the event, and runs the new agent on the reloaded history without a new user turn, up to three times.

## Alternatives considered

- `Agent::handoff(name, agent)`. Two agents cannot point at each other without containing each other.
- Recording the active agent in the state slot. The default `Storage` keeps no state.

## Testing

`tests/team.rs` over `ScriptedModel`, one script per agent.

## Open questions

N/A: the user chose all three.
