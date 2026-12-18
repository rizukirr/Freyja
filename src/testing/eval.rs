//! Scoring an agent's answers over a fixed set of questions.

use crate::{Agent, Context, Error, InputContent, Run, ToolCall, Usage};
use futures_util::StreamExt;
use std::fmt;

/// Trials run at once unless [`Eval::concurrency`] says otherwise.
const DEFAULT_CONCURRENCY: usize = 8;

/// The characters of a failed answer the printed report shows.
const SHOWN: usize = 200;

type Check = Box<dyn Fn(&Trial) -> bool + Send + Sync>;

/// A fixed set of questions with a check on each answer, for measuring
/// whether a change to a prompt, a tool or a model made an agent better.
///
/// Each trial asks one question in a conversation of its own, so no case sees
/// another. The agent's tools really run, so give it test versions of the
/// ones with side effects, or a guard that asks first.
///
/// ```
/// # async fn run() -> Result<(), freyja::Error> {
/// use freyja::Agent;
/// use freyja::testing::{Eval, ScriptedModel, contains};
///
/// // A real eval takes an agent over a `Client`.
/// let agent = Agent::new(ScriptedModel::new().text("Within 5 business days."));
/// let report = Eval::new()
///     .case("How long does a refund take?", contains("5 business days"))
///     .run(&agent)
///     .await;
///
/// println!("{report}");
/// assert!(report.pass_rate() >= 0.9);
/// # Ok(())
/// # }
/// ```
#[must_use = "an eval does nothing until it is run"]
pub struct Eval<'c> {
    cases: Vec<(String, Check)>,
    repeat: usize,
    concurrency: usize,
    cx: Option<&'c Context>,
}

impl Default for Eval<'_> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'c> Eval<'c> {
    /// An eval with no cases, asking each question once.
    pub fn new() -> Self {
        Self {
            cases: Vec::new(),
            repeat: 1,
            concurrency: DEFAULT_CONCURRENCY,
            cx: None,
        }
    }

    /// Adds a question and the check its answer must pass: [`contains`],
    /// [`called`], or any function of a [`Trial`].
    ///
    /// ```
    /// use freyja::StopReason;
    /// use freyja::testing::{Eval, called};
    ///
    /// let eval = Eval::new()
    ///     .case("Where is order A1001?", called("lookup_order"))
    ///     .case("Refund A1002", |trial| trial.run.stop == StopReason::Paused);
    /// ```
    pub fn case(
        mut self,
        question: impl Into<String>,
        check: impl Fn(&Trial) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.cases.push((question.into(), Box::new(check)));
        self
    }

    /// Asks every question `times` times, since a model can pass once and
    /// fail the next time. Zero counts as one.
    pub fn repeat(mut self, times: usize) -> Self {
        self.repeat = times.max(1);
        self
    }

    /// Runs up to `trials` trials at once, 8 unless set. Zero counts as one.
    ///
    /// Use one with a [`super::ScriptedModel`] or a [`super::Cassette`], which
    /// answer in a fixed order.
    pub fn concurrency(mut self, trials: usize) -> Self {
        self.concurrency = trials.max(1);
        self
    }

    /// Hands every run `cx`, where a [`crate::Cost`] or a [`crate::Budget`]
    /// limits what the whole eval spends. Runs it stops are still checked,
    /// with [`crate::StopReason::OverBudget`].
    pub fn context(mut self, cx: &'c Context) -> Self {
        self.cx = Some(cx);
        self
    }

    /// Asks `agent` every question and scores the answers.
    ///
    /// A run that returns an error is a failed trial, kept in
    /// [`EvalCase::failures`], and the rest carry on.
    pub async fn run(self, agent: &Agent) -> EvalReport {
        let empty = Context::new();
        let cx = self.cx.unwrap_or(&empty);
        // Collected first so the future stays `Send`, as in `Agent`'s dispatch.
        let trials: Vec<_> = self
            .cases
            .iter()
            .flat_map(|(question, _)| std::iter::repeat_n(question, self.repeat))
            .map(|question| attempt(agent, question, cx))
            .collect();
        let outcomes: Vec<Result<Trial, Error>> = futures_util::stream::iter(trials)
            .buffered(self.concurrency)
            .collect()
            .await;

        let mut outcomes = outcomes.into_iter();
        let mut usage = Usage::default();
        let mut cases = Vec::with_capacity(self.cases.len());
        for (question, check) in self.cases {
            let mut case = EvalCase {
                question,
                passed: 0,
                failures: Vec::new(),
            };
            for outcome in outcomes.by_ref().take(self.repeat) {
                if let Ok(trial) = &outcome {
                    usage += trial.run.usage;
                }
                match outcome {
                    Ok(trial) if check(&trial) => case.passed += 1,
                    failed => case.failures.push(failed),
                }
            }
            cases.push(case);
        }
        EvalReport { cases, usage }
    }
}

async fn attempt(agent: &Agent, question: &str, cx: &Context) -> Result<Trial, Error> {
    let mut chat = agent.conversation(Vec::new());
    let run = chat.send(question).context(cx).await?;
    let calls = chat
        .storage()
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|part| match part {
            InputContent::ToolCall {
                id,
                name,
                arguments,
            } => Some(ToolCall::new(id, name, arguments)),
            _ => None,
        })
        .collect();
    Ok(Trial { run, calls })
}

/// One question asked once: what a check sees.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Trial {
    /// The finished run.
    pub run: Run,
    /// Every tool call the model asked for, in order, including ones a guard
    /// refused or paused.
    pub calls: Vec<ToolCall>,
}

/// Passes when the answer contains `text`, matching case.
pub fn contains(text: impl Into<String>) -> impl Fn(&Trial) -> bool + Send + Sync + 'static {
    let text = text.into();
    move |trial| trial.run.answer.contains(&text)
}

/// Passes when the answer contains `text`, ignoring case, so "Declined"
/// passes a check for "declined".
pub fn contains_ignore_case(
    text: impl Into<String>,
) -> impl Fn(&Trial) -> bool + Send + Sync + 'static {
    let text = text.into().to_lowercase();
    move |trial| trial.run.answer.to_lowercase().contains(&text)
}

/// Passes when the model asked for the tool `name` at least once, whether or
/// not a guard let it run.
pub fn called(name: impl Into<String>) -> impl Fn(&Trial) -> bool + Send + Sync + 'static {
    let name = name.into();
    move |trial| trial.calls.iter().any(|call| call.name == name)
}

/// What an [`Eval`] found. Printing it gives the score, each case's score, and
/// the answers that failed.
#[derive(Debug)]
#[non_exhaustive]
pub struct EvalReport {
    /// One entry per case, in the order they were added.
    pub cases: Vec<EvalCase>,
    /// Tokens summed over every run that finished. A run that returned an
    /// error reports none, so a [`crate::Cost`] in the context is the fuller
    /// count.
    pub usage: Usage,
}

/// How one question did.
#[derive(Debug)]
#[non_exhaustive]
pub struct EvalCase {
    /// The question asked.
    pub question: String,
    /// How many trials passed the check.
    pub passed: usize,
    /// The trials that did not: the answer the check turned down, or the error
    /// the run returned.
    pub failures: Vec<Result<Trial, Error>>,
}

impl EvalCase {
    /// How many times the question was asked.
    pub fn total(&self) -> usize {
        self.passed + self.failures.len()
    }
}

impl EvalReport {
    /// Trials that passed, over every case.
    pub fn passed(&self) -> usize {
        self.cases.iter().map(|case| case.passed).sum()
    }

    /// Trials run, over every case.
    pub fn total(&self) -> usize {
        self.cases.iter().map(EvalCase::total).sum()
    }

    /// The share of trials that passed, from 0 to 1. An eval with no cases
    /// scores 0, so an empty one never looks like a pass.
    pub fn pass_rate(&self) -> f64 {
        match self.total() {
            0 => 0.0,
            total => self.passed() as f64 / total as f64,
        }
    }
}

impl fmt::Display for EvalReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} of {} passed, {} tokens",
            self.passed(),
            self.total(),
            self.usage.total_tokens
        )?;
        for case in &self.cases {
            write!(f, "\n{}/{} {}", case.passed, case.total(), case.question)?;
            for failure in &case.failures {
                match failure {
                    Ok(trial) => {
                        let answer: String = trial.run.answer.chars().take(SHOWN).collect();
                        write!(f, "\n    {:?}: {answer:?}", trial.run.stop)?;
                    }
                    Err(error) => write!(f, "\n    error: {error}")?,
                }
            }
        }
        Ok(())
    }
}
