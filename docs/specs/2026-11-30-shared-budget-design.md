---
title: shared-budget
date: 2026-11-30
status: approved
---

# shared-budget: Design

## Problem

`Agent::token_budget` bounds one agent's run. A request that uses helpers through `into_tool` or several `Team` members can spend one budget per agent, so nothing caps what one user message costs in total.

## Goals

1. `freyja::Budget::tokens(limit)` is a cheaply cloned counter whose clones share one count, with `limit`, `spent`, `remaining`, `is_spent` (spent at or above the limit) and `charge(&Usage)` adding `total_tokens`. Criterion: a unit test charges through one clone and reads through another.
2. An agent run whose `Context` holds a `Budget` charges each model call's usage to it, and stops with `StopReason::OverBudget` after a call that leaves it spent. Criterion: a test in `tests/budget.rs` finds the stop and `budget.spent()` equal to the scripted usage.
3. Before each model call the run checks the budget and stops with `OverBudget` without calling when it is spent. Criterion: a test with a spent budget finds no model request and zero turns.
4. Helpers through `into_tool`, `Team` members and resumed runs charge the same budget, and a main agent stops before its next call once a helper spent it. Criterion: one test each.
5. The same `Budget` used across sends accumulates. Criterion: a test where the second send stops.
6. A per-agent `token_budget` and a shared `Budget` both apply. Criterion: a test where the smaller stops the run.
7. A tool can charge its own usage with `charge`, and that counts. Criterion: one test.
8. Without a `Budget` in the context, runs behave as before. Criterion: the existing suites pass.
9. Documented. freyja-web `docs/guides/observability.md` gains a section on a budget for a whole request, `docs/guides/multi-agent.md` mentions it, freyja `CHANGELOG.md` gets an Added entry under Unreleased, and the README Phase 4 line no longer lists budgets as unbuilt. Criterion: `npm test` and `npm run build` pass, and `grep -l Budget CHANGELOG.md` finds it.
10. Nothing else breaks: `cargo --offline test --all-features`, `cargo --offline test`, `cargo --offline test -p downstream`, `cargo --offline clippy --all-features --all-targets -- -D warnings`, `RUSTDOCFLAGS='-D warnings' cargo --offline doc --no-deps --all-features` and `cargo --offline build --examples --all-features` pass.

## Non-goals

- A hard ceiling on calls already in flight.
- Money, or saving the budget to storage.
- The framework charging usage that a hand-written tool reports through `call_metered`. Such a tool charges the budget itself.

## Constraints

- Rust 2024, MSRV 1.88. No new dependency.
- No live LLM calls.
- Run limits: at most 3 verify rounds, at most $0 on paid runs.

## Approach

Pushback: no simpler framing. `src/agent/budget.rs` holds `Budget` as an `Arc` around a limit and an `AtomicU64`. In `run_inner`, before the `before_model` hooks, a spent budget from `cx.get::<Budget>()` stops the run. After usage is summed for a call, the response usage is charged and the existing budget checks also stop on a spent shared budget. The check after a turn's tools does the same. Model calls are charged where they happen, so a helper's calls are charged once, by the helper's own loop.

## Alternatives considered

- A `send_with_budget` method. One more variant of every send and resume.

## Testing

`tests/budget.rs` over `ScriptedModel`.

## Open questions

N/A: the user approved the design.
