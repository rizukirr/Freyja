# summarize-during-a-run: Implementation Plan

**Spec:** docs/specs/2026-12-19-summarize-during-a-run-design.md
**Goal:** Summarize the older steps of a run between model calls once its next request would reach a token limit the caller sets.
**Architecture:** A new private module, `src/agent/summary.rs`, decides where to cut and builds the request's messages under a summary. The loop in `src/agent/run.rs` keeps the full transcript and the current summary beside it, makes a new summary when the next request would reach the limit, and saves it in the conversation's state. `Agent::summarize_at` turns it on.

## Global constraints

- No change to the `Storage` and `Memory` traits, to the stored transcript format, or to dependencies.
- One new state key, `freyja.run_summary`, holding how many leading messages the summary covers and its text.
- No edit to an existing test's assertions.
- `send`, `resume` and `ask` futures stay `Send`.
- MSRV 1.88.
- No em dash, en dash, semicolon in prose, or curly quote in any comment, doc, changelog line or commit message. Commit messages carry no attribution trailer.

### Task 1: Summarize a run at a token limit → verify: `cargo test --all-features`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo fmt --all --check` and `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features` exit 0, and `git diff --name-only HEAD~1 -- tests` lists no file other than `tests/summarize_run.rs`

**Blocked by:** none

**Files:**
- Create: `tests/summarize_run.rs`
- Create: `src/agent/summary.rs`
- Modify: `src/agent/conversation.rs`
- Modify: `src/agent/mod.rs`
- Modify: `src/agent/run.rs`
- Modify: `src/memory/mod.rs`
- Modify: `src/memory/summarize.rs`
- Modify: `src/memory/window.rs`
- Modify: `CHANGELOG.md`
- Modify: `README.md`

- [x] Step 1: Create `tests/summarize_run.rs`:

`````rust
//! Older steps of a run summarized once its requests get close to a limit.

use freyja::testing::ScriptedModel;
use freyja::{
    Agent, Budget, Cancel, Context, Cost, Decision, Error, GenerateRequest, GenerateResponse,
    InMemoryStorage, InputContent, Message, Model, ModelFuture, Role, StopReason, Summarizer, Tool,
    ToolDefinition, ToolFuture, Window,
};
use serde_json::json;
use std::sync::Arc;

/// A tool that returns 400 bytes of the letter it was asked for.
struct Read;

impl Tool for Read {
    fn name(&self) -> &str {
        "read"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new("read", "reads")
    }

    fn call<'a>(&'a self, arguments: &'a str, _cx: &'a Context) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments: serde_json::Value = serde_json::from_str(arguments).expect("JSON");
            Ok(full(arguments["text"].as_str().unwrap_or_default()))
        })
    }
}

fn full(letter: &str) -> String {
    letter.repeat(400)
}

const LIMIT: u64 = 1_000;

/// A script that reads each letter in its own turn, reporting `tokens` each.
fn reads(steps: &[(&str, u64)]) -> ScriptedModel {
    steps
        .iter()
        .fold(ScriptedModel::new(), |model, (letter, tokens)| {
            model
                .tool_call("read", json!({ "text": letter }))
                .usage(*tokens, 0)
        })
}

fn agent(model: &Arc<ScriptedModel>, summaries: &Arc<ScriptedModel>) -> Agent {
    Agent::new(model.clone())
        .system("be brief")
        .tool(Read)
        .summarize_at(LIMIT, Summarizer::new(summaries.clone()))
}

fn summary(text: &str) -> Message {
    Message::text(
        Role::User,
        format!("Summary of the earlier conversation:\n\n{text}"),
    )
}

/// Every tool output in a request, in order.
fn outputs(request: &GenerateRequest) -> Vec<String> {
    request
        .messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|part| match part {
            InputContent::ToolResult { output, .. } => Some(output.clone()),
            _ => None,
        })
        .collect()
}

/// The text a summarizer was given.
fn asked(request: &GenerateRequest) -> String {
    match &request.messages[1].content[0] {
        InputContent::Text(text) => text.clone(),
        other => panic!("not text: {other:?}"),
    }
}

#[tokio::test]
async fn older_steps_become_a_summary_and_storage_keeps_them() {
    let model = Arc::new(reads(&[("a", 100), ("b", 200), ("c", 950)]).text("done"));
    let summaries = Arc::new(ScriptedModel::new().text("read a and b"));
    let mut chat = agent(&model, &summaries).conversation(InMemoryStorage::new());
    let run = chat.send("the task").await.expect("answers");
    assert_eq!((run.answer.as_str(), run.turns), ("done", 4));

    let requests = model.requests();
    assert_eq!(outputs(&requests[2]), [full("a"), full("b")]);
    let last = &requests[3];
    assert_eq!(
        last.messages[..3],
        [
            Message::text(Role::System, "be brief"),
            Message::text(Role::User, "the task"),
            summary("read a and b"),
        ]
    );
    assert_eq!(last.messages.len(), 5);
    assert_eq!(outputs(last), [full("c")]);

    assert_eq!(summaries.requests().len(), 1);
    let given = asked(&summaries.requests()[0]);
    assert!(given.contains(&full("a")) && given.contains(&full("b")));
    assert!(!given.contains(&full("c")));

    let stored = chat.storage().messages();
    assert_eq!(stored.len(), 8);
    assert!(!stored.contains(&summary("read a and b")));
    let kept = GenerateRequest::new().messages(stored.to_vec());
    assert_eq!(outputs(&kept), [full("a"), full("b"), full("c")]);
}

#[tokio::test]
async fn below_the_limit_nothing_is_summarized() {
    // The last result adds about 100 tokens to the 850 reported.
    let model = Arc::new(reads(&[("a", 100), ("b", 850)]).text("done"));
    let summaries = Arc::new(ScriptedModel::new());
    agent(&model, &summaries).ask("go").await.expect("answers");
    assert!(summaries.requests().is_empty());
}

#[tokio::test]
async fn without_reported_usage_the_size_is_estimated() {
    let letters = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"];
    let script = letters.iter().fold(ScriptedModel::new(), |model, letter| {
        model.tool_call("read", json!({ "text": letter }))
    });
    let model = Arc::new(script.text("done"));
    let summaries = Arc::new(ScriptedModel::new().text("read a few"));
    let run = agent(&model, &summaries).max_turns(20).ask("go").await;
    assert_eq!(run.expect("answers").answer, "done");
    assert_eq!(summaries.requests().len(), 1);
}

#[tokio::test]
async fn a_second_summary_builds_on_the_first() {
    let steps = [("a", 100), ("b", 950), ("c", 300), ("d", 950)];
    let model = Arc::new(reads(&steps).text("done"));
    let summaries = Arc::new(ScriptedModel::new().text("first").text("second"));
    agent(&model, &summaries).ask("go").await.expect("answers");

    let given = asked(&summaries.requests()[1]);
    assert!(given.contains("Summary of the earlier conversation:\n\nfirst"));
    assert!(given.contains(&full("c")));
    assert!(!given.contains(&full("a")) && !given.contains(&full("d")));
    let requests = model.requests();
    let last = requests.last().expect("a request");
    assert!(last.messages.contains(&summary("second")));
    assert!(!last.messages.contains(&summary("first")));
}

#[tokio::test]
async fn the_next_send_and_a_resume_reuse_the_summary() {
    let model = Arc::new(
        reads(&[("a", 100), ("b", 950)])
            .error(Error::InvalidResponse {
                endpoint: "scripted".into(),
                message: "down".into(),
            })
            .text("done")
            .text("again"),
    );
    let summaries = Arc::new(ScriptedModel::new().text("read a"));
    let agent = agent(&model, &summaries);
    let mut storage = InMemoryStorage::new();
    let failed = agent.conversation(&mut storage).send("the task").await;
    assert!(failed.is_err());

    // A new conversation, so only what storage holds is left.
    let mut chat = agent.conversation(&mut storage);
    chat.resume(|_| Decision::Allow).await.expect("resumes");
    chat.send("more").await.expect("answers");

    let requests = model.requests();
    assert_eq!(requests[3].messages, requests[2].messages);
    let next = &requests[4].messages;
    assert_eq!(next[1], summary("read a"));
    assert_eq!(next.last(), Some(&Message::text(Role::User, "more")));
    assert_eq!(outputs(&requests[4]), [full("b")]);
    assert_eq!(summaries.requests().len(), 1);
}

#[tokio::test]
async fn a_storage_without_state_keeps_the_summary_in_the_conversation() {
    let model = Arc::new(reads(&[("a", 100), ("b", 950)]).text("done").text("again"));
    let summaries = Arc::new(ScriptedModel::new().text("read a"));
    let mut chat = agent(&model, &summaries).conversation(Vec::new());
    chat.send("the task").await.expect("answers");
    chat.send("more").await.expect("answers");
    assert!(model.requests()[3].messages.contains(&summary("read a")));
    assert_eq!(summaries.requests().len(), 1);

    chat.clear().await.expect("clears");
    assert!(chat.storage().is_empty());
}

#[tokio::test]
async fn with_a_memory_the_summary_lasts_for_the_run() {
    let model = Arc::new(reads(&[("a", 100), ("b", 950)]).text("done").text("again"));
    let summaries = Arc::new(ScriptedModel::new().text("read a"));
    let agent = agent(&model, &summaries).memory(Window::last(50));
    let mut chat = agent.conversation(InMemoryStorage::new());
    chat.send("the task").await.expect("answers");
    chat.send("more").await.expect("answers");
    let requests = model.requests();
    assert!(requests[2].messages.contains(&summary("read a")));
    assert_eq!(outputs(&requests[3]), [full("a"), full("b")]);
}

#[tokio::test]
async fn the_summary_is_charged_to_the_run() {
    let model = Arc::new(reads(&[("a", 100), ("b", 950)]).text("done"));
    let summaries = Arc::new(ScriptedModel::new().text("read a").usage(70, 7));
    let budget = Budget::tokens(1_000_000);
    let cost = Cost::per_million(0.0, 1.0);
    let mut cx = Context::new();
    cx.insert(budget.clone());
    cx.insert(cost.clone());
    let run = agent(&model, &summaries).ask("go").context(&cx).await;
    assert_eq!(run.expect("answers").usage.total_tokens, 1_127);
    assert_eq!(budget.spent(), 1_127);
    assert!((cost.spent() - 7e-6).abs() < 1e-12);
}

#[tokio::test]
async fn a_summary_that_spends_the_budget_ends_the_run() {
    let model = Arc::new(reads(&[("a", 100), ("b", 950)]).text("done"));
    let summaries = Arc::new(ScriptedModel::new().text("read a").usage(70, 7));
    let agent = agent(&model, &summaries).token_budget(1_100);
    let run = agent.ask("go").await.expect("stops");
    assert_eq!((run.stop, run.turns), (StopReason::OverBudget, 2));
    assert_eq!(model.requests().len(), 2);
}

/// A model that trips `0` and then never answers.
struct Stuck(Cancel);

impl Model for Stuck {
    fn name(&self) -> &str {
        "stuck"
    }

    fn generate<'a>(&'a self, _request: &'a GenerateRequest) -> ModelFuture<'a, GenerateResponse> {
        self.0.cancel("enough");
        Box::pin(std::future::pending())
    }
}

#[tokio::test]
async fn a_cancel_during_the_summary_stops_the_run() {
    let model = Arc::new(reads(&[("a", 100), ("b", 950)]).text("done"));
    let cancel = Cancel::new();
    let mut cx = Context::new();
    cx.insert(cancel.clone());
    let run = Agent::new(model.clone())
        .tool(Read)
        .summarize_at(LIMIT, Summarizer::new(Stuck(cancel)))
        .ask("go")
        .context(&cx)
        .await
        .expect("stops");
    assert_eq!(run.stop, StopReason::Stopped("enough".into()));
    assert_eq!(model.requests().len(), 2);
}

#[tokio::test]
async fn a_failed_summary_is_tried_again_and_the_run_goes_on() {
    let model = Arc::new(reads(&[("a", 100), ("b", 950), ("c", 960)]).text("done"));
    // An empty summary is refused, and its usage still counts.
    let summaries = Arc::new(ScriptedModel::new().text("").usage(5, 0).text("read both"));
    let run = agent(&model, &summaries).ask("go").await.expect("answers");
    assert_eq!(run.answer, "done");
    assert_eq!(run.usage.total_tokens, 100 + 950 + 960 + 5);

    let requests = model.requests();
    assert_eq!(outputs(&requests[2]), [full("a"), full("b")]);
    assert_eq!(outputs(&requests[3]), [full("c")]);
    assert!(requests[3].messages.contains(&summary("read both")));
}
`````

- [x] Step 2: Run `cargo test --all-features --test summarize_run` and see it fail to compile, since `summarize_at` does not exist.
- [x] Step 3: Create `src/agent/summary.rs`:

`````rust
//! Replacing the older steps of a run with a summary in what the model sees.
//! Storage keeps every step.

use crate::memory::SUMMARY_PREFIX;
use crate::{HeuristicCounter, InputContent, Message, Role, Summarizer, TokenCounter};
use serde::{Deserialize, Serialize};

/// The state key a run keeps its summary under.
pub(crate) const KEY: &str = "freyja.run_summary";

/// When an [`crate::Agent`] summarizes a run, and with what.
#[derive(Clone)]
pub(crate) struct Setting {
    pub(crate) tokens: u64,
    pub(crate) summarizer: Summarizer,
}

/// A summary, and how many leading messages of the transcript it stands for.
/// Messages are only appended, so the same count means the same messages.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Summary {
    pub(crate) covers: usize,
    pub(crate) text: String,
}

impl Summary {
    /// Whether `transcript` goes on after what this covers, at a place where a
    /// cut is allowed. One that does not came from somewhere else.
    pub(crate) fn fits(&self, transcript: &[Message]) -> bool {
        transcript
            .get(self.covers)
            .is_some_and(|next| !has_result(next))
    }

    fn message(&self) -> Message {
        Message::text(Role::User, format!("{SUMMARY_PREFIX}{}", self.text))
    }
}

fn has_result(message: &Message) -> bool {
    message
        .content
        .iter()
        .any(|part| matches!(part, InputContent::ToolResult { .. }))
}

fn is_pinned(message: &Message) -> bool {
    matches!(message.role, Role::System | Role::Developer)
}

fn estimate(messages: &[Message]) -> u64 {
    messages
        .iter()
        .map(|message| HeuristicCounter.count(message) as u64)
        .sum()
}

/// How many leading `messages` a new summary should cover, or `None` while
/// the next request stays below `limit` or nothing older is left to cover.
///
/// `measured` is the tokens the provider reported for the last request and its
/// reply, and how many of `messages` they cover.
///
/// A cut falls before a message holding no tool result, which keeps every call
/// with its results, since the transcript was repaired. The last reply and
/// everything after it always stay, because the model has not answered them.
pub(crate) fn cut(
    system: &[Message],
    messages: &[Message],
    summary: Option<&Summary>,
    measured: Option<(u64, usize)>,
    limit: u64,
) -> Option<usize> {
    let from = summary.map_or(0, |summary| summary.covers);
    let estimated = estimate(system) + estimate(&condensed(messages.to_vec(), summary));
    let size = match measured {
        Some((tokens, held)) => tokens + estimate(&messages[held..]),
        None => estimated,
    };
    if size < limit {
        return None;
    }

    // Half the limit, in the estimate's own scale: it misses the tool
    // definitions and undercounts code and JSON.
    let budget = u128::from(estimated) * u128::from(limit / 2) / u128::from(size.max(1));
    let (mut kept, mut replied, mut at) = (0, false, None);
    for (index, message) in messages.iter().enumerate().skip(from).rev() {
        kept += HeuristicCounter.count(message) as u128;
        if kept > budget && at.is_some() {
            break;
        }
        replied |= message.role == Role::Assistant;
        if replied && !has_result(message) {
            at = Some(index);
        }
    }
    // Without a reply among them, the covered messages are sent again anyway.
    at.filter(|at| {
        messages[from..*at]
            .iter()
            .any(|message| message.role == Role::Assistant)
    })
}

/// What a summary covering the first `covers` of `messages` is made from: the
/// summary so far, then the messages it does not cover. Pinned ones are kept,
/// not summarized.
pub(crate) fn older(
    messages: &[Message],
    summary: Option<&Summary>,
    covers: usize,
) -> Vec<Message> {
    let from = summary.map_or(0, |summary| summary.covers);
    summary
        .map(Summary::message)
        .into_iter()
        .chain(
            messages[from..covers]
                .iter()
                .filter(|message| !is_pinned(message))
                .cloned(),
        )
        .collect()
}

/// `messages` as the model sees them under `summary`: the pinned ones it
/// covers, the latest user message when that is covered too, the summary, and
/// the rest.
pub(crate) fn condensed(messages: Vec<Message>, summary: Option<&Summary>) -> Vec<Message> {
    let Some(summary) = summary else {
        return messages;
    };
    let is_task = |message: &&Message| message.role == Role::User && !has_result(message);
    let (covered, rest) = messages.split_at(summary.covers);
    let task = match rest.iter().any(|message| is_task(&message)) {
        true => None,
        false => covered.iter().rfind(is_task),
    };
    covered
        .iter()
        .filter(|message| is_pinned(message))
        .chain(task)
        .cloned()
        .chain([summary.message()])
        .chain(rest.iter().cloned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Summary, condensed, cut};
    use crate::testing::fixtures::call;
    use crate::{Message, Role};

    /// A pinned message, a task, then `steps` calls each answered with 400
    /// bytes, so about 100 tokens a step.
    fn run(steps: usize) -> Vec<Message> {
        let mut messages = vec![
            Message::text(Role::Developer, "pinned"),
            Message::text(Role::User, "task"),
        ];
        for step in 0..steps {
            let id = step.to_string();
            messages.push(call(&id));
            messages.push(Message::tool_result(id, "x".repeat(400)));
        }
        messages
    }

    #[test]
    fn any_cut_keeps_calls_with_results_and_the_last_reply() {
        let mut messages = run(6);
        // A message the caller added after the last results.
        messages.push(Message::text(Role::User, "and hurry"));
        for limit in 0..1_000 {
            let Some(at) = cut(&[], &messages, None, None, limit) else {
                continue;
            };
            assert_eq!(messages[at].role, Role::Assistant);
            // The last reply is at 12, and the cut never passes it.
            assert!((3..=12).contains(&at));
        }
    }

    #[test]
    fn the_size_is_what_the_provider_reported_plus_what_came_after() {
        let messages = run(3);
        assert_eq!(cut(&[], &messages, None, None, 10_000), None);
        // The result after the last reply adds about 100 tokens.
        assert_eq!(cut(&[], &messages, None, Some((9_800, 7)), 10_000), None);
        assert!(cut(&[], &messages, None, Some((9_950, 7)), 10_000).is_some());
    }

    #[test]
    fn nothing_is_cut_when_nothing_older_is_left() {
        // Only the task is older than the one step, however large it is.
        assert_eq!(cut(&[], &run(1), None, None, 0), None);
        let summary = Summary {
            covers: 4,
            text: "done so far".into(),
        };
        assert_eq!(cut(&[], &run(2), Some(&summary), None, 0), None);
    }

    #[test]
    fn a_later_user_message_stands_in_place_and_is_not_repeated() {
        let mut messages = run(2);
        messages.push(Message::text(Role::User, "more"));
        let summary = Summary {
            covers: 4,
            text: "done so far".into(),
        };
        let sent = condensed(messages.clone(), Some(&summary));
        assert_eq!(sent[0], messages[0]);
        assert_eq!(sent[1], summary.message());
        assert_eq!(sent[2..], messages[4..]);
    }
}
`````

- [x] Step 4: Apply this diff to the existing source files with `git apply`:

`````diff
diff --git a/src/agent/conversation.rs b/src/agent/conversation.rs
index 88244b9..1ceadaf 100644
--- a/src/agent/conversation.rs
+++ b/src/agent/conversation.rs
@@ -252,6 +252,7 @@ impl<S: Storage> Conversation<S> {
             super::repair::repair(&mut history);
             let steps = Steps {
                 storage: &mut self.storage,
+                cache: &mut self.cache,
                 unsaved: Vec::new(),
             };
             run = Agent::spanned(self.agent.run_inner(
@@ -643,6 +644,7 @@ impl<S: Storage> Conversation<S> {
             super::repair::repair(&mut history);
             let steps = Steps {
                 storage: &mut self.storage,
+                cache: &mut self.cache,
                 unsaved: Vec::new(),
             };
             self.agent
@@ -767,6 +769,7 @@ impl<S: Storage> Conversation<S> {
         // return `Ok` while the message existed nowhere.
         let steps = Steps {
             storage: &mut self.storage,
+            cache: &mut self.cache,
             unsaved: vec![turn],
         };
         let run = self
diff --git a/src/agent/mod.rs b/src/agent/mod.rs
index fd7b24c..cbd3d50 100644
--- a/src/agent/mod.rs
+++ b/src/agent/mod.rs
@@ -10,6 +10,7 @@ mod otel;
 pub(crate) mod repair;
 mod run;
 mod shorten;
+mod summary;
 mod team;
 mod tool;
 #[cfg(feature = "tracing")]
@@ -57,6 +58,7 @@ pub struct Agent {
     memory: Option<Arc<dyn crate::Memory>>,
     token_budget: Option<u64>,
     output_limits: shorten::Limits,
+    summarize: Option<summary::Setting>,
     /// The members a team lets this agent hand the conversation to.
     pub(crate) transfers: Vec<String>,
 }
@@ -253,6 +255,7 @@ impl Agent {
             memory: None,
             token_budget: None,
             output_limits: shorten::Limits::default(),
+            summarize: None,
             transfers: Vec::new(),
         }
     }
@@ -449,6 +452,49 @@ impl Agent {
         self
     }
 
+    /// Summarizes the older steps of a run once its next request would reach
+    /// `tokens`, so a long run does not fill the model's context.
+    ///
+    /// Checked before every model call. The size is what the provider
+    /// reported for the last call plus an estimate of what was added since,
+    /// and an estimate alone before the first reply. Set `tokens` below the
+    /// model's context limit by at least one reply and one turn's tool
+    /// output, such as 150,000 for a limit of 200,000, and well above what the
+    /// system instruction and the tool definitions take.
+    ///
+    /// The request then holds one summary in place of the older steps. The
+    /// system instruction, `System` and `Developer` messages, the latest user
+    /// message and the newest steps, about half of `tokens`, are sent as they
+    /// are. The next summary is made from this one and the steps since.
+    ///
+    /// Each summary is one extra model call by `summarizer`, which can use a
+    /// cheaper model. Its tokens count in [`Run::usage`] and against every
+    /// budget, and [`crate::Hook`]s do not see it. If it fails, the request is
+    /// sent unsummarized and a summary is tried again before the next one.
+    ///
+    /// Storage keeps every step whole. The summary is kept in the
+    /// conversation's state, so a later send or [`Conversation::resume`] uses
+    /// it instead of sending everything again, provided the storage returns
+    /// the whole conversation. With an [`Agent::memory`] set, the memory
+    /// decides what a run starts from, and a summary made here lasts for that
+    /// run.
+    ///
+    /// ```no_run
+    /// # fn build(client: freyja::Client) -> freyja::Agent {
+    /// use freyja::{Agent, Summarizer};
+    ///
+    /// let summarizer = Summarizer::new(client.clone()).model("a-cheaper-model");
+    /// Agent::new(client)
+    ///     .max_turns(200)
+    ///     .tool_output_limit(40_000)
+    ///     .summarize_at(150_000, summarizer)
+    /// # }
+    /// ```
+    pub fn summarize_at(mut self, tokens: u64, summarizer: crate::Summarizer) -> Self {
+        self.summarize = Some(summary::Setting { tokens, summarizer });
+        self
+    }
+
     /// Decides what the model sees of each conversation.
     ///
     /// Unset, every stored turn is sent. Pass a [`crate::Window`] to bound
diff --git a/src/agent/run.rs b/src/agent/run.rs
index 38777eb..52882f2 100644
--- a/src/agent/run.rs
+++ b/src/agent/run.rs
@@ -1,9 +1,12 @@
+use super::summary::{self, Summary};
 use super::{Agent, AgentEvent, Budget, Cancel, Cost, Decision, Run, StopReason, ToolCall};
 use crate::{
     Context, Error, GenerateRequest, GenerateResponse, Message, OutputContent, ResponseStatus,
-    Storage, ToolChoice, Usage,
+    State, Storage, ToolChoice, Usage,
 };
 use futures_util::StreamExt;
+use serde_json::Value;
+use std::collections::HashMap;
 use std::future::Future;
 
 /// How many tool calls one turn may run at once.
@@ -22,6 +25,8 @@ const MAX_CONCURRENT_TOOL_CALLS: usize = 8;
 /// Where a run saves its steps as they finish.
 pub(crate) struct Steps<'s> {
     pub(crate) storage: &'s mut dyn Storage,
+    /// The conversation's state, where `storage` keeps none.
+    pub(crate) cache: &'s mut HashMap<String, Value>,
     /// Messages the run sends that `storage` does not hold yet, oldest first.
     pub(crate) unsaved: Vec<Message>,
 }
@@ -51,6 +56,67 @@ impl Agent {
             .map_err(|error| self.storage_error(format!("storage append: {error}")))
     }
 
+    /// The summary an earlier run saved, when this agent summarizes and no
+    /// memory changed which messages `transcript` starts with.
+    async fn saved_summary(
+        &self,
+        transcript: &[Message],
+        steps: &mut Steps<'_>,
+    ) -> Option<Summary> {
+        if self.summarize.is_none() || self.memory.is_some() {
+            return None;
+        }
+        let mut state = State::cached(&mut *steps.storage, &mut *steps.cache);
+        let value = state.get(summary::KEY).await.ok().flatten()?;
+        serde_json::from_value::<Summary>(value)
+            .ok()
+            .filter(|summary| summary.fits(transcript))
+    }
+
+    /// Makes `summary` cover the first `covers` of `messages`, with one model
+    /// call. A call that fails leaves it as it was. `Err` holds the reason the
+    /// run was cancelled meanwhile.
+    async fn summarize(
+        &self,
+        messages: &[Message],
+        covers: usize,
+        summary: &mut Option<Summary>,
+        steps: &mut Steps<'_>,
+        cx: &Context,
+        usage: &mut Usage,
+    ) -> Result<(), String> {
+        let Some(summary::Setting { summarizer, .. }) = &self.summarize else {
+            return Ok(());
+        };
+        let older = summary::older(messages, summary.as_ref(), covers);
+        let call = summarizer.respond(&older);
+        #[cfg(feature = "tracing")]
+        let call = async {
+            let span = super::otel::chat(summarizer.model.name(), summarizer.model_id.as_deref());
+            let result = tracing::Instrument::instrument(call, span.clone()).await;
+            super::otel::record_chat(&span, &result);
+            result
+        };
+        let Ok(response) = unless_cancelled(call, cx).await? else {
+            return Ok(());
+        };
+        charge(&response, usage, cx);
+        let Ok(text) = summarizer.read(&response) else {
+            return Ok(());
+        };
+        let made = Summary { covers, text };
+        if self.memory.is_none()
+            && let Ok(value) = serde_json::to_value(&made)
+        {
+            // One that fails to save is made again by a later run, which
+            // costs a call and loses nothing.
+            let mut state = State::cached(&mut *steps.storage, &mut *steps.cache);
+            let _ = state.set(summary::KEY, value).await;
+        }
+        *summary = Some(made);
+        Ok(())
+    }
+
     /// Runs `run` as it is.
     #[cfg(not(feature = "tracing"))]
     pub(crate) async fn spanned<F>(run: F) -> Result<Run, Error>
@@ -125,7 +191,8 @@ impl Agent {
     /// every round, and the model could never produce a final answer.
     ///
     /// Each request holds `transcript` with its tool output shortened to the
-    /// agent's limits. `steps` saves the output whole.
+    /// agent's limits, and its older steps replaced by a summary once the
+    /// agent made one. `steps` saves every step whole.
     ///
     /// `cx` is handed to every tool call and is never sent to the model.
     ///
@@ -157,17 +224,16 @@ impl Agent {
         let mut stop = StopReason::MaxTurns;
         let mut turns = 0usize;
 
-        for turn in 0..self.max_turns {
-            // Built anew from the whole transcript for every request. A message
-            // shares its content, so this copies pointers, and text only where
-            // an output is shortened.
-            request.messages = self
-                .system
-                .iter()
-                .map(|system| Message::text(crate::Role::System, system.clone()))
-                .chain(super::shorten::visible(&transcript, self.output_limits))
-                .collect();
+        let system: Vec<Message> = self
+            .system
+            .iter()
+            .map(|system| Message::text(crate::Role::System, system.clone()))
+            .collect();
+        let mut summary = self.saved_summary(&transcript, &mut steps).await;
+        // The tokens the last call reported, and how many messages they cover.
+        let mut measured: Option<(u64, usize)> = None;
 
+        for turn in 0..self.max_turns {
             if shared_spent(cx) {
                 stop = StopReason::OverBudget;
                 break;
@@ -178,6 +244,37 @@ impl Agent {
                 break;
             }
 
+            // Built anew from the whole transcript for every request. A message
+            // shares its content, so this copies pointers, and text only where
+            // an output is shortened.
+            let visible = super::shorten::visible(&transcript, self.output_limits);
+            let covers = self.summarize.as_ref().and_then(|setting| {
+                summary::cut(
+                    &system,
+                    &visible,
+                    summary.as_ref(),
+                    measured,
+                    setting.tokens,
+                )
+            });
+            if let Some(covers) = covers {
+                if let Err(reason) = self
+                    .summarize(&visible, covers, &mut summary, &mut steps, cx, &mut usage)
+                    .await
+                {
+                    stop = StopReason::Stopped(reason);
+                    break;
+                }
+                if self.over_budget(usage.total_tokens, cx) {
+                    stop = StopReason::OverBudget;
+                    break;
+                }
+            }
+            request.messages = system.clone();
+            request
+                .messages
+                .extend(summary::condensed(visible, summary.as_ref()));
+
             if let Some(reason) =
                 super::hook::first_stop(&self.hooks, |hook| hook.before_model(&request, cx))
             {
@@ -202,41 +299,16 @@ impl Agent {
             // Raced against the signal, so a cancelled request does not wait
             // for a long generation to end. The dropped call spends nothing
             // the run can count.
-            let response = match cx.get::<Cancel>() {
-                Some(cancel) => {
-                    let cancelled = cancel.cancelled();
-                    match futures_util::future::select(
-                        std::pin::pin!(call),
-                        std::pin::pin!(cancelled),
-                    )
-                    .await
-                    {
-                        futures_util::future::Either::Left((response, _)) => Some(response),
-                        futures_util::future::Either::Right((reason, _)) => {
-                            stop = StopReason::Stopped(reason);
-                            None
-                        }
-                    }
+            let response = match unless_cancelled(call, cx).await {
+                Ok(response) => response?,
+                Err(reason) => {
+                    stop = StopReason::Stopped(reason);
+                    break;
                 }
-                None => Some(call.await),
-            };
-
-            let response = match response {
-                None => break,
-                Some(Ok(response)) => response,
-                Some(Err(error)) => return Err(error),
             };
 
             turns += 1;
-            if let Some(turn_usage) = response.usage {
-                usage += turn_usage;
-                if let Some(budget) = cx.get::<Budget>() {
-                    budget.charge(&turn_usage);
-                }
-                if let Some(cost) = cx.get::<Cost>() {
-                    cost.charge(&response.model, &turn_usage);
-                }
-            }
+            charge(&response, &mut usage, cx);
 
             let refusal = response.content.iter().find_map(|content| match content {
                 OutputContent::Refusal(text) => Some(text.clone()),
@@ -248,6 +320,10 @@ impl Agent {
             // here on leaves the reply in storage and its calls waiting.
             let reply = response.to_message();
             transcript.push(reply.clone());
+            measured = response
+                .usage
+                .filter(|usage| usage.input_tokens > 0)
+                .map(|usage| (usage.input_tokens + usage.output_tokens, transcript.len()));
             steps.unsaved.push(reply);
             self.save(&mut steps).await?;
 
@@ -516,6 +592,32 @@ impl Agent {
     }
 }
 
+/// Adds what `response` used to `usage` and to every budget in `cx`.
+fn charge(response: &GenerateResponse, usage: &mut Usage, cx: &Context) {
+    let Some(used) = response.usage else {
+        return;
+    };
+    *usage += used;
+    if let Some(budget) = cx.get::<Budget>() {
+        budget.charge(&used);
+    }
+    if let Some(cost) = cx.get::<Cost>() {
+        cost.charge(&response.model, &used);
+    }
+}
+
+/// What `call` returns, or the reason a [`Cancel`] in `cx` was tripped first.
+async fn unless_cancelled<T>(call: impl Future<Output = T>, cx: &Context) -> Result<T, String> {
+    use futures_util::future::{Either, select};
+    let Some(cancel) = cx.get::<Cancel>() else {
+        return Ok(call.await);
+    };
+    match select(std::pin::pin!(call), std::pin::pin!(cancel.cancelled())).await {
+        Either::Left((output, _)) => Ok(output),
+        Either::Right((reason, _)) => Err(reason),
+    }
+}
+
 /// Whether a [`Budget`] or a [`Cost`] limit in `cx` is reached.
 fn shared_spent(cx: &Context) -> bool {
     cx.get::<Budget>().is_some_and(Budget::is_spent) || cx.get::<Cost>().is_some_and(Cost::is_spent)
diff --git a/src/memory/mod.rs b/src/memory/mod.rs
index 3d6e775..177ce3b 100644
--- a/src/memory/mod.rs
+++ b/src/memory/mod.rs
@@ -7,6 +7,7 @@ mod window;
 
 pub use counter::{HeuristicCounter, TokenCounter};
 pub use summarize::Summarizer;
+pub(crate) use window::SUMMARY_PREFIX;
 pub use window::{Summarize, Window, window_by_groups, window_by_tokens};
 
 use crate::{Message, Storage, StorageError};
diff --git a/src/memory/summarize.rs b/src/memory/summarize.rs
index feefa34..b596736 100644
--- a/src/memory/summarize.rs
+++ b/src/memory/summarize.rs
@@ -2,7 +2,9 @@
 
 use std::sync::Arc;
 
-use crate::{Error, GenerateRequest, InputContent, Message, ResponseStatus, Role};
+use crate::{
+    Error, GenerateRequest, GenerateResponse, InputContent, Message, ResponseStatus, Role,
+};
 
 /// The instruction sent when no prompt is given.
 ///
@@ -33,8 +35,8 @@ a later turn replaced. Reply with the list only.";
 /// ```
 #[derive(Clone)]
 pub struct Summarizer {
-    model: Arc<dyn crate::Model>,
-    model_id: Option<String>,
+    pub(crate) model: Arc<dyn crate::Model>,
+    pub(crate) model_id: Option<String>,
     prompt: String,
     max_tokens: Option<u32>,
 }
@@ -103,6 +105,12 @@ impl Summarizer {
     /// Whatever [`Model::generate`](crate::Model::generate) returns, and [`Error::InvalidResponse`]
     /// when the model stops before finishing or finishes with no text.
     pub async fn summarize(&self, messages: &[Message]) -> Result<String, Error> {
+        self.read(&self.respond(messages).await?)
+    }
+
+    /// The whole response to a request to summarize `messages`, so a caller
+    /// can count its usage whether or not [`Summarizer::read`] accepts it.
+    pub(crate) async fn respond(&self, messages: &[Message]) -> Result<GenerateResponse, Error> {
         let mut request = GenerateRequest::new()
             .message(Message::text(Role::System, self.prompt.as_str()))
             .message(Message::text(Role::User, render(messages)));
@@ -113,7 +121,11 @@ impl Summarizer {
             request = request.max_tokens(limit);
         }
 
-        let response = self.model.generate(&request).await?;
+        self.model.generate(&request).await
+    }
+
+    /// The summary in `response`, or why it cannot serve as one.
+    pub(crate) fn read(&self, response: &GenerateResponse) -> Result<String, Error> {
         if response.status != ResponseStatus::Completed {
             return Err(self.unusable(format!("summary unfinished: {:?}", response.status)));
         }
diff --git a/src/memory/window.rs b/src/memory/window.rs
index 8087739..c40da0f 100644
--- a/src/memory/window.rs
+++ b/src/memory/window.rs
@@ -289,7 +289,7 @@ pub(crate) fn cut_by_tokens(
 
 /// Heads the summary message, so the model reads it as an account of what
 /// came before rather than as something the user just said.
-const SUMMARY_PREFIX: &str = "Summary of the earlier conversation:
+pub(crate) const SUMMARY_PREFIX: &str = "Summary of the earlier conversation:
 
 ";
 
`````

- [x] Step 5: Apply this diff to the docs with `git apply`:

`````diff
diff --git a/CHANGELOG.md b/CHANGELOG.md
index e375447..80654b7 100644
--- a/CHANGELOG.md
+++ b/CHANGELOG.md
@@ -9,6 +9,7 @@ Notable changes per release. Freyja is pre-1.0, so a minor version may break.
 - `Conversation::resume` continues any unfinished run from its last saved step, not only one with tool calls waiting: a run whose model call failed, whose process died, or that stopped at its turn limit or budget. Finished tools are not run again.
 - `Conversation::unfinished` says whether there is a run to continue, for a program that restarts over the same storage.
 - `Agent::tool_output_limit` sends the model at most so many bytes of each tool output, as its start and its end around a note saying how much is missing. `Agent::old_tool_output_limit` does the same for output older than the newest few turns that ran tools. Both apply to every request of a run, both are off unless set, and storage keeps the whole output.
+- `Agent::summarize_at` summarizes the older steps of a run when its next request would reach a number of tokens, so a long run stays within the model's context. The latest user message and the newest steps are sent as they are, each summary builds on the one before, and its cost counts against the run's budgets. Storage keeps every step, and a later send or `Conversation::resume` reuses the summary.
 
 ### Changed
 
diff --git a/README.md b/README.md
index 5f52e66..63cb919 100644
--- a/README.md
+++ b/README.md
@@ -86,7 +86,7 @@ async fn main() -> Result<(), freyja::Error> {
 | Area | What you get |
 |---|---|
 | Agents | Tools from plain functions or any MCP server, parallel tool calls, guards that approve or refuse a call, pausing for a human, hooks around every call |
-| Conversations | In-memory, file, Postgres, MySQL or SQLite storage, windows, summaries and tool output limits that keep long chats within the context, and runs that save each step and continue after a failure or a crash |
+| Conversations | In-memory, file, Postgres, MySQL or SQLite storage, windows, summaries and tool output limits that keep long chats and long runs within the context, and runs that save each step and continue after a failure or a crash |
 | Multi-agent | One agent as another's tool, and teams that hand a conversation to each other |
 | Control | Token budgets, dollar cost limits and a stop signal, each shared by every agent in a request, plus retries and a fallback model |
 | Retrieval | Embeddings on OpenAI and Gemini, and an index an agent can search by meaning and by words together, in memory, in SQLite or in Postgres with pgvector, filtered by metadata |
`````

- [x] Step 6: Run every command of the verify clause. They do not depend on each other, so run them at the same time with a separate `CARGO_TARGET_DIR` each.
- [x] Step 7: Commit the files listed above, and nothing else, with the message `Summarize older steps when a run gets close to the context limit`.
