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
