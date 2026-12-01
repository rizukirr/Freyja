//! A money budget shared by every agent run that carries it in its context.

use crate::Usage;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Dollars per million input and output tokens.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Price {
    input: f64,
    output: f64,
}

/// What every run carrying it in its [`crate::Context`] spends, in dollars,
/// with an optional cap.
///
/// Freyja knows no prices, because they change and differ by provider, so the
/// caller supplies them: a default price per million tokens, and overrides
/// per model. A model's price applies to every response whose reported model
/// starts with the given id, so `"gpt-5-nano"` also prices the dated
/// `"gpt-5-nano-2025-08-07"`, and the longest matching id wins.
///
/// Clones share one total, so a cost inserted into a context covers the whole
/// request: the agent, every helper made with [`crate::Agent::into_tool`],
/// every [`crate::Team`] member and every resumed run. With a
/// [`Cost::limit`], a run stops with [`crate::StopReason::OverBudget`] before
/// its next model call once the limit is reached, the same way a
/// [`crate::Budget`] does. Calls already in progress finish and are charged.
///
/// The total is an estimate. It prices `input_tokens` at the input rate, so
/// cached input, which providers bill for less, is counted at full price and
/// the estimate errs high. A tool that calls a model itself charges its usage
/// with [`Cost::charge`].
///
/// ```
/// use freyja::{Context, Cost, Usage};
///
/// let cost = Cost::per_million(2.00, 8.00)
///     .model("gpt-5-nano", 0.05, 0.40)
///     .limit(0.50);
/// let mut cx = Context::new();
/// cx.insert(cost.clone());
///
/// cost.charge("gpt-5-nano-2025-08-07", &Usage::new(1_000_000, 0));
/// cost.charge("some-other-model", &Usage::new(0, 10_000));
/// assert!((cost.spent() - 0.13).abs() < 1e-9);
/// assert!(!cost.is_spent());
/// ```
#[derive(Debug, Clone)]
pub struct Cost {
    default: Price,
    models: Arc<Vec<(String, Price)>>,
    limit: Option<u64>,
    spent: Arc<AtomicU64>,
}

/// Billionths of a dollar, so small charges add up without rounding away.
const NANOS: f64 = 1e9;

impl Cost {
    /// Prices every model at `input` and `output` dollars per million tokens,
    /// with nothing spent and no limit.
    pub fn per_million(input: f64, output: f64) -> Self {
        Self {
            default: Price { input, output },
            models: Arc::new(Vec::new()),
            limit: None,
            spent: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Prices responses from `model`, or from any model id starting with it,
    /// at `input` and `output` dollars per million tokens.
    pub fn model(mut self, model: impl Into<String>, input: f64, output: f64) -> Self {
        Arc::make_mut(&mut self.models).push((model.into(), Price { input, output }));
        self
    }

    /// Stops runs once `dollars` are spent.
    pub fn limit(mut self, dollars: f64) -> Self {
        self.limit = Some(to_nanos(dollars));
        self
    }

    /// Dollars charged so far, across every clone.
    pub fn spent(&self) -> f64 {
        self.spent.load(Ordering::Relaxed) as f64 / NANOS
    }

    /// Dollars left under the limit, zero once spent, `None` without a limit.
    pub fn remaining(&self) -> Option<f64> {
        let spent = self.spent.load(Ordering::Relaxed);
        self.limit
            .map(|limit| limit.saturating_sub(spent) as f64 / NANOS)
    }

    /// Whether the spend reached the limit. Always `false` without one.
    pub fn is_spent(&self) -> bool {
        self.limit
            .is_some_and(|limit| self.spent.load(Ordering::Relaxed) >= limit)
    }

    /// Adds what `usage` costs on `model` to the total.
    pub fn charge(&self, model: &str, usage: &Usage) {
        let price = self
            .models
            .iter()
            .filter(|(id, _)| model.starts_with(id.as_str()))
            .max_by_key(|(id, _)| id.len())
            .map_or(self.default, |(_, price)| *price);
        let dollars = (usage.input_tokens as f64 * price.input
            + usage.output_tokens as f64 * price.output)
            / 1e6;
        self.spent.fetch_add(to_nanos(dollars), Ordering::Relaxed);
    }
}

fn to_nanos(dollars: f64) -> u64 {
    // `as` saturates, so a negative or NaN price charges nothing.
    (dollars * NANOS).round() as u64
}
