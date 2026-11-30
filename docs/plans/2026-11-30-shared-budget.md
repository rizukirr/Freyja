# shared-budget: Implementation Plan

**Spec:** docs/specs/2026-11-30-shared-budget-design.md
**Goal:** A `Budget` in the `Context` caps the tokens of every agent run that shares it.
**Architecture:** `src/agent/budget.rs` holds the counter. `src/agent/run.rs` charges and checks it. Crate tasks run in `REPO = /home/rizukirr/Projects/freyja/.vibe-worktrees/shared-budget`, the website in `WEB = /home/rizukirr/Projects/freyja-web/.vibe-worktrees/shared-budget`.

## Global constraints
- Rust 2024, MSRV 1.88. No new dependency.
- No live LLM calls. Use `cargo --offline`.
- Plain writing in comments and docs: no em or en dash, no semicolon in prose, one line per paragraph in Markdown.
- No commit carries a Co-Authored-By line or any other trailer.
- "All checks": `cargo --offline fmt --all --check`, `cargo --offline test --all-features`, `cargo --offline test`, `cargo --offline test -p downstream`, `cargo --offline clippy --all-features --all-targets -- -D warnings`, `RUSTDOCFLAGS='-D warnings' cargo --offline doc --no-deps --all-features`, `cargo --offline build --examples --all-features`, each exiting 0.

### Task 1: Budget and its checks, with tests (REPO) → verify: all checks exit 0, and `cargo --offline test --test budget` runs at least one test per spec goal 2 to 7

**Blocked by:** none

**Files:**
- Create: `src/agent/budget.rs`
- Create: `tests/budget.rs`
- Modify: `src/agent/mod.rs`
- Modify: `src/agent/run.rs`
- Modify: `src/lib.rs`

- [x] Step 1: Create `src/agent/budget.rs`:

```rust
//! A token budget shared by every agent run that carries it in its context.

use crate::Usage;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// A token budget shared by every run that carries it in its
/// [`crate::Context`].
///
/// Clones share one count, so a budget inserted into a context caps the
/// whole request: the agent, every helper made with
/// [`crate::Agent::into_tool`], every [`crate::Team`] member and every
/// resumed run. Each model call is charged where it is made, and a run stops
/// with [`crate::StopReason::OverBudget`] before its next call once the
/// budget is spent. Calls already in progress finish and are charged, so the
/// total can pass the limit by what they spend, but never by a new call.
///
/// Kept across requests, the same budget is a running cap, such as a daily
/// limit per user. It counts `total_tokens`, lives in this process and is not
/// saved to storage. A tool that calls a model itself charges its usage with
/// [`Budget::charge`].
///
/// ```
/// use freyja::{Budget, Context, Usage};
///
/// let budget = Budget::tokens(1_000);
/// let mut cx = Context::new();
/// cx.insert(budget.clone());
///
/// budget.charge(&Usage::new(300, 100));
/// assert_eq!(budget.spent(), 400);
/// assert_eq!(budget.remaining(), 600);
/// assert!(!budget.is_spent());
/// ```
#[derive(Debug, Clone)]
pub struct Budget {
    limit: u64,
    spent: Arc<AtomicU64>,
}

impl Budget {
    /// A budget of `limit` tokens, none spent.
    pub fn tokens(limit: u64) -> Self {
        Self {
            limit,
            spent: Arc::new(AtomicU64::new(0)),
        }
    }

    /// The limit it was made with.
    pub fn limit(&self) -> u64 {
        self.limit
    }

    /// Tokens charged so far, across every clone.
    pub fn spent(&self) -> u64 {
        self.spent.load(Ordering::Relaxed)
    }

    /// Tokens left, zero once spent.
    pub fn remaining(&self) -> u64 {
        self.limit.saturating_sub(self.spent())
    }

    /// Whether the spent tokens reached the limit.
    pub fn is_spent(&self) -> bool {
        self.spent() >= self.limit
    }

    /// Adds `usage.total_tokens` to the count.
    pub fn charge(&self, usage: &Usage) {
        self.spent.fetch_add(usage.total_tokens, Ordering::Relaxed);
    }
}
```

Add `mod budget;` and `pub use budget::Budget;` in `src/agent/mod.rs`, and `Budget` to the `pub use agent::{...}` list in `src/lib.rs`. Mention the shared `Budget` in one sentence in the `Agent::token_budget` doc comment.

- [x] Step 2: In `src/agent/run.rs`'s `run_inner`, before the `before_model` hooks of each turn, if `cx.get::<Budget>()` is spent, take the system message off as the hook-stop path does, set `stop = StopReason::OverBudget` and break. After a call's usage is summed, if the response has usage and the context has a budget, `charge` it. Make both existing `over_budget` checks also stop when the context's budget is spent, for example by giving `over_budget` the context: `fn over_budget(&self, total: u64, cx: &Context) -> bool` returning true when the agent's own budget is reached or the shared one is spent, and update its callers, including `src/agent/conversation.rs` if it calls it (add that file to this task's changes if so).

- [x] Step 3: Create `tests/budget.rs` covering spec goals 2 to 7 over `ScriptedModel` with `Usage::new` and `GenerateResponse::new`, plus one test that the existing behaviour holds with no budget. For a helper, use `Agent::into_tool` with the same context through `send_with`. For a team, use `Team`. For resume, use a guard returning `Decision::Ask`.

- [x] Step 4: Run all checks. Commit as "A token budget shared by every run in a request".

### Task 2: Changelog and roadmap (REPO) → verify: `grep -l Budget CHANGELOG.md` finds the file

**Blocked by:** Task 1

**Files:**
- Modify: `CHANGELOG.md`
- Modify: `README.md`

- [x] Step 1: Under `## Unreleased`, add a blank line, `### Added`, a blank line, and one bullet on one line: "- **`Budget`, one token budget for a whole request.** Insert it into the run's `Context`, and the agent, its `into_tool` helpers, `Team` members and resumed runs all charge it. A run stops with `StopReason::OverBudget` before its next model call once it is spent, so calls already in progress can pass it but no new one starts. Kept across requests, it is a running cap per user. A per-agent `token_budget` still applies."
- [x] Step 2: In `README.md`'s Phase 4 line, change "propagated cancellation and budgets" to "propagated cancellation", and add after the `Team` sentence "A `Budget` in the context caps the tokens of a whole request, helpers and team members included."
- [x] Step 3: Commit as "Document the shared budget".

### Task 3: Website (WEB) → verify: `npm test` and `npm run build` exit 0, `grep -c "Budget" docs/guides/observability.md` is at least 1, and `grep -c "Budget" docs/guides/multi-agent.md` is at least 1

**Blocked by:** Task 1

**Files:**
- Modify: `docs/guides/observability.md`
- Modify: `docs/guides/multi-agent.md`
- Modify: `docs/guides/agents.md`

- [x] Step 1: Read the three pages and REPO's `src/agent/budget.rs`.
- [x] Step 2: In `observability.md`, under the tokens section, add `### A budget for a whole request` with the `Budget::tokens`, `cx.insert(budget.clone())`, `send_with` example, how it differs from `token_budget`, the in-flight limit, the per-user running cap, and `charge` for a tool that calls a model itself.
- [x] Step 3: In `multi-agent.md`, where helper and team budgets are discussed, add a paragraph saying a shared `Budget` caps the whole request across helpers and members, linking the observability section. In `agents.md`, where `token_budget` is described, add one sentence linking it.
- [x] Step 4: Run `npm test` and `npm run build`. Commit as "Document the shared budget".
