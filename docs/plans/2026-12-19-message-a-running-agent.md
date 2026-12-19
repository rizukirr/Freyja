# message-a-running-agent: Implementation Plan

**Spec:** docs/specs/2026-12-19-message-a-running-agent-design.md
**Goal:** Let a caller send a message to a running agent, or queue a follow-up for when it would stop.
**Architecture:** A new `Inbox` in `src/agent/inbox.rs` holds two queues behind one lock, and every `Conversation` owns one that `Conversation::inbox` clones out. The loop in `src/agent/run.rs` takes from it before each model call and when the model answers, adding to the request and to storage in one step. `src/agent/conversation.rs` places leftover messages ahead of a new `send`, and puts every message of the run back on `resume`.

## Global constraints

- No change to the `Storage` trait, to any stored format, or to dependencies.
- No edit to an existing test's assertions.
- `send`, `resume` and `ask` futures stay `Send`.
- MSRV 1.88.
- No em dash, en dash, semicolon in prose, or curly quote in any comment, doc, changelog line or commit message. Commit messages carry no attribution trailer.

### Task 1: The inbox → verify: `cargo test --all-features`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo fmt --all --check` and `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features -p freyja` exit 0, and `git diff HEAD~1 -- tests` touches no file other than `tests/inbox.rs`

**Blocked by:** none

**Files:**
- Create: `src/agent/inbox.rs`
- Create: `tests/inbox.rs`
- Modify: `src/agent/mod.rs`, `src/agent/run.rs`, `src/agent/conversation.rs`, `src/lib.rs`, `CHANGELOG.md`, `README.md`, at the lines the diff in step 3 names

- [x] Step 1: Create `tests/inbox.rs`:

```rust
//! Messages sent to a conversation while it runs.

use freyja::testing::ScriptedModel;
use freyja::{
    Agent, Budget, Cancel, Context, Decision, Error, Flow, GenerateRequest, Hook, InMemoryStorage,
    Inbox, InputContent, Message, Role, StopReason, Team, Tool, ToolDefinition, ToolFuture, Window,
};
use serde_json::json;
use std::sync::Arc;

/// Sends the text it is called with to the inbox in its context.
struct Tell;

impl Tool for Tell {
    fn name(&self) -> &str {
        "tell"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new("tell", "tells")
    }

    fn call<'a>(&'a self, arguments: &'a str, cx: &'a Context) -> ToolFuture<'a> {
        Box::pin(async move {
            let text: String = serde_json::from_str(arguments).expect("a string");
            if let (Some(inbox), false) = (cx.get::<Inbox>(), text.is_empty()) {
                inbox.send(text);
            }
            Ok("told".to_string())
        })
    }
}

/// Sends a message during the first model call.
struct Interrupt;

impl Hook for Interrupt {
    fn before_model(&self, request: &GenerateRequest, cx: &Context) -> Flow {
        if request.messages.len() == 1 {
            cx.get::<Inbox>().expect("an inbox").send("wait");
        }
        Flow::Continue
    }
}

fn down() -> Error {
    Error::RateLimit {
        endpoint: "scripted".into(),
        retry_after: None,
        body: "slow down".into(),
    }
}

fn context(inbox: &Inbox) -> Context {
    let mut cx = Context::new();
    cx.insert(inbox.clone());
    cx
}

/// Each message as its text, its tool's output, or `call`.
fn texts(messages: &[Message]) -> Vec<&str> {
    messages
        .iter()
        .map(|message| match &message.content[0] {
            InputContent::Text(text) => text.as_str(),
            InputContent::ToolResult { output, .. } => output.as_str(),
            _ => "call",
        })
        .collect()
}

#[tokio::test]
async fn a_message_sent_during_a_tool_is_in_the_next_request() {
    let model = Arc::new(
        ScriptedModel::new()
            .tool_call("tell", json!("use the parser"))
            .text("ok"),
    );
    let agent = Agent::new(model.clone()).system("be brief").tool(Tell);
    let mut chat = agent.conversation(InMemoryStorage::new());
    let cx = context(&chat.inbox());

    let run = chat.send("go").context(&cx).await.unwrap();

    assert_eq!(run.answer, "ok");
    assert_eq!(
        texts(&model.requests()[1].messages),
        ["be brief", "go", "call", "told", "use the parser"]
    );
    assert_eq!(
        texts(chat.storage().messages()),
        ["go", "call", "told", "use the parser", "ok"]
    );
}

#[tokio::test]
async fn a_message_sent_while_the_model_answers_keeps_the_run_going() {
    let model = Arc::new(ScriptedModel::new().text("first").text("second"));
    let agent = Agent::new(model.clone()).hook(Interrupt);
    let mut chat = agent.conversation(InMemoryStorage::new());
    let cx = context(&chat.inbox());

    let run = chat.send("go").context(&cx).await.unwrap();

    assert_eq!((run.answer.as_str(), run.turns), ("second", 2));
    assert_eq!(
        texts(&model.requests()[1].messages),
        ["go", "first", "wait"]
    );
}

#[tokio::test]
async fn follow_ups_wait_for_an_answer_and_go_one_at_a_time() {
    let model = Arc::new(
        ScriptedModel::new()
            .tool_call("tell", json!("now"))
            .text("a")
            .text("b")
            .text("c"),
    );
    let agent = Agent::new(model.clone()).tool(Tell);
    let mut chat = agent.conversation(InMemoryStorage::new());
    let inbox = chat.inbox();
    inbox.follow_up("one");
    inbox.follow_up("two");
    let cx = context(&inbox);

    let run = chat.send("go").context(&cx).await.unwrap();

    assert_eq!(run.stop, StopReason::Answered);
    assert_eq!((run.answer.as_str(), run.turns), ("c", 4));
    let requests = model.requests();
    assert_eq!(
        texts(&requests[1].messages),
        ["go", "call", "told", "now"],
        "a sent message goes before a follow-up"
    );
    assert_eq!(texts(&requests[2].messages)[4..], ["a", "one"]);
    assert_eq!(texts(&requests[3].messages)[6..], ["b", "two"]);
}

#[tokio::test]
async fn a_delivered_message_survives_the_request_that_carried_it() {
    let model = Arc::new(
        ScriptedModel::new()
            .tool_call("tell", json!("careful"))
            .error(down())
            .text("ok"),
    );
    let agent = Agent::new(model.clone()).tool(Tell);
    let mut chat = agent.conversation(InMemoryStorage::new());
    let cx = context(&chat.inbox());

    assert!(chat.send("go").context(&cx).await.is_err());

    assert_eq!(
        texts(chat.storage().messages()),
        ["go", "call", "told", "careful"]
    );
    assert!(chat.unfinished().await.unwrap());
    chat.resume(|_| Decision::Allow).await.unwrap();
    assert_eq!(
        texts(&model.requests()[2].messages),
        ["go", "call", "told", "careful"]
    );
}

#[tokio::test]
async fn an_answer_on_the_last_turn_leaves_the_follow_up_queued() {
    let agent = Agent::new(ScriptedModel::new().text("done")).max_turns(1);
    let mut chat = agent.conversation(InMemoryStorage::new());
    let inbox = chat.inbox();
    inbox.follow_up("next");

    let run = chat.send("go").await.unwrap();

    assert_eq!(run.stop, StopReason::Answered);
    assert_eq!(run.answer, "done");
    assert_eq!(texts(&inbox.take()), ["next"]);
    assert!(inbox.take().is_empty());
}

#[tokio::test]
async fn a_run_that_stops_early_delivers_nothing() {
    let cancel = Cancel::new();
    cancel.cancel("stop");
    let mut cancelled = Context::new();
    cancelled.insert(cancel);
    let mut broke = Context::new();
    broke.insert(Budget::tokens(0));

    for cx in [cancelled, broke] {
        let model = Arc::new(ScriptedModel::new());
        let mut chat = Agent::new(model.clone()).conversation(InMemoryStorage::new());
        let inbox = chat.inbox();
        chat.send("go").context(&cx).await.unwrap();
        inbox.follow_up("later");
        inbox.send("sooner");

        chat.resume(|_| Decision::Allow).context(&cx).await.unwrap();

        assert!(model.requests().is_empty());
        assert_eq!(texts(&inbox.take()), ["sooner", "later"]);
    }
}

#[tokio::test]
async fn a_cancel_during_the_answer_still_returns_it() {
    struct CancelAfter;
    impl Hook for CancelAfter {
        fn after_model(
            &self,
            _response: &freyja::GenerateResponse,
            _elapsed: std::time::Duration,
            cx: &Context,
        ) -> Flow {
            cx.get::<Cancel>().expect("a cancel").cancel("enough");
            Flow::Continue
        }
    }
    let agent = Agent::new(ScriptedModel::new().text("done")).hook(CancelAfter);
    let mut chat = agent.conversation(InMemoryStorage::new());
    let inbox = chat.inbox();
    inbox.follow_up("next");
    let mut cx = Context::new();
    cx.insert(Cancel::new());

    let run = chat.send("go").context(&cx).await.unwrap();

    assert_eq!(run.answer, "done");
    assert_eq!(texts(&inbox.take()), ["next"]);
}

#[tokio::test]
async fn messages_left_over_go_ahead_of_the_next_send() {
    let model = Arc::new(
        ScriptedModel::new()
            .text("hello")
            .error(down())
            .text("both"),
    );
    // A window this small must not drop them either.
    let agent = Agent::new(model.clone()).memory(Window::last(1));
    let mut chat = agent.conversation(InMemoryStorage::new());
    let inbox = chat.inbox();
    chat.send("hi").await.unwrap();
    inbox.send("one");
    inbox.send("two");

    assert!(chat.send("three").await.is_err());

    assert_eq!(
        texts(&model.requests()[1].messages),
        ["hello", "one", "two", "three"]
    );
    assert_eq!(
        texts(chat.storage().messages()),
        ["hi", "hello", "one", "two"],
        "the failed message is not stored, so it can be sent again"
    );
    assert!(inbox.take().is_empty());
}

#[tokio::test]
async fn a_message_does_not_come_between_a_call_and_its_result() {
    let model = Arc::new(
        ScriptedModel::new()
            .tool_call("tell", json!(""))
            .text("ok")
            .text("noted"),
    );
    let agent = Agent::new(model.clone())
        .tool(Tell)
        .guard(|_, _| Decision::Ask);
    let mut chat = agent.conversation(InMemoryStorage::new());
    let paused = chat.send("go").await.unwrap();
    assert_eq!(paused.stop, StopReason::Paused);
    let id = chat.pending().await.unwrap()[0].id.clone();
    chat.inbox().send("hurry");

    let run = chat
        .send(Message::tool_result(id, "by hand"))
        .await
        .unwrap();

    assert_eq!(run.answer, "noted");
    let requests = model.requests();
    assert_eq!(texts(&requests[1].messages), ["go", "call", "by hand"]);
    assert_eq!(texts(&requests[2].messages)[3..], ["ok", "hurry"]);
}

#[tokio::test]
async fn a_resumed_run_keeps_every_message_sent_to_it() {
    // The run is the groups `the task`, call, `careful`, call, call. `kept`
    // is how many of them the window leaves, newest first.
    for kept in 1..=5 {
        let model = Arc::new(
            ScriptedModel::new()
                .text("hello")
                .tool_call("tell", json!("careful"))
                .tool_call("tell", json!(""))
                .tool_call("tell", json!(""))
                .error(down())
                .text("ok"),
        );
        let agent = Agent::new(model.clone())
            .tool(Tell)
            .memory(Window::last(kept));
        let mut chat = agent.conversation(InMemoryStorage::new());
        let cx = context(&chat.inbox());
        chat.send("hi").await.unwrap();
        assert!(chat.send("the task").context(&cx).await.is_err());

        chat.resume(|_| Decision::Allow).await.unwrap();

        let sent = model.requests().pop().expect("a request").messages;
        let asked: Vec<&str> = sent
            .iter()
            .filter(|message| message.role == Role::User)
            .flat_map(|message| texts(std::slice::from_ref(message)))
            .collect();
        assert_eq!(asked, ["the task", "careful"], "with {kept} kept");
        assert_eq!(texts(&sent)[0], "the task", "with {kept} kept");
    }
}

#[tokio::test]
async fn a_message_sent_during_a_handoff_reaches_the_next_member() {
    let desk = ScriptedModel::new().tool_call("transfer_to_billing", json!({}));
    let billing = Arc::new(ScriptedModel::new().text("refunded"));
    let team = Team::new()
        .agent("desk", "Routes users", Agent::new(desk).hook(Interrupt))
        .agent("billing", "Answers", Agent::new(billing.clone()));
    let mut chat = team.conversation("desk", InMemoryStorage::new());
    let cx = context(&chat.inbox());

    let run = chat.send("charged twice").context(&cx).await.unwrap();

    assert_eq!(run.answer, "refunded");
    let requests = billing.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(texts(&requests[0].messages).last(), Some(&"wait"));
}

#[tokio::test]
async fn clear_empties_the_inbox() {
    let mut chat = Agent::new(ScriptedModel::new()).conversation(InMemoryStorage::new());
    let inbox = chat.inbox();
    inbox.send("one");
    inbox.follow_up("two");

    chat.clear().await.unwrap();

    assert!(inbox.take().is_empty());
}
```

- [x] Step 2: Run `cargo test --test inbox` and see it fail to compile for want of `Inbox`.
- [x] Step 3: Make exactly this change to the source and the docs. It is a diff that `git apply` accepts:

```diff
diff --git a/CHANGELOG.md b/CHANGELOG.md
index 45d47b5..e25886e 100644
--- a/CHANGELOG.md
+++ b/CHANGELOG.md
@@ -8,6 +8,7 @@ Notable changes per release. Freyja is pre-1.0, so a minor version may break.
 
 - `Conversation::resume` continues any unfinished run from its last saved step, not only one with tool calls waiting: a run whose model call failed, whose process died, or that stopped at its turn limit or budget. Finished tools are not run again.
 - `Conversation::unfinished` says whether there is a run to continue, for a program that restarts over the same storage.
+- `Conversation::inbox` returns an `Inbox`, a handle for talking to a conversation while it runs. `Inbox::send` gives the agent a message with its next model call, `Inbox::follow_up` queues one for when it would stop with an answer, and `Inbox::take` takes back what was not delivered.
 
 ### Changed
 
diff --git a/README.md b/README.md
index ce1e110..3c0b810 100644
--- a/README.md
+++ b/README.md
@@ -86,7 +86,7 @@ async fn main() -> Result<(), freyja::Error> {
 | Area | What you get |
 |---|---|
 | Agents | Tools from plain functions or any MCP server, parallel tool calls, guards that approve or refuse a call, pausing for a human, hooks around every call |
-| Conversations | In-memory, file, Postgres, MySQL or SQLite storage, windows and summaries that keep long chats within the context, and runs that save each step and continue after a failure or a crash |
+| Conversations | In-memory, file, Postgres, MySQL or SQLite storage, windows and summaries that keep long chats within the context, runs that save each step and continue after a failure or a crash, and messages and follow-ups sent to an agent while it runs |
 | Multi-agent | One agent as another's tool, and teams that hand a conversation to each other |
 | Control | Token budgets, dollar cost limits and a stop signal, each shared by every agent in a request, plus retries and a fallback model |
 | Retrieval | Embeddings on OpenAI and Gemini, and an index an agent can search by meaning and by words together, in memory, in SQLite or in Postgres with pgvector, filtered by metadata |
diff --git a/src/agent/conversation.rs b/src/agent/conversation.rs
index 88244b9..ee43337 100644
--- a/src/agent/conversation.rs
+++ b/src/agent/conversation.rs
@@ -2,8 +2,8 @@
 
 use super::run::Steps;
 use crate::{
-    Agent, AgentEvent, Context, Decision, Error, InputContent, Message, Role, Run, StopReason,
-    Storage, ToolCall, Usage,
+    Agent, AgentEvent, Context, Decision, Error, Inbox, InputContent, Message, Role, Run,
+    StopReason, Storage, ToolCall, Usage,
 };
 
 /// One conversation, driven one turn at a time.
@@ -21,6 +21,7 @@ pub struct Conversation<S: Storage> {
     storage: S,
     cache: std::collections::HashMap<String, serde_json::Value>,
     team: Option<TeamPart>,
+    inbox: Inbox,
 }
 
 /// Handoffs one send may make before it stops with `HandedOff`.
@@ -197,6 +198,7 @@ impl<S: Storage> Conversation<S> {
             storage,
             cache: std::collections::HashMap::new(),
             team: None,
+            inbox: Inbox::default(),
         }
     }
 
@@ -253,6 +255,7 @@ impl<S: Storage> Conversation<S> {
             let steps = Steps {
                 storage: &mut self.storage,
                 unsaved: Vec::new(),
+                inbox: &self.inbox,
             };
             run = Agent::spanned(self.agent.run_inner(
                 history,
@@ -272,6 +275,12 @@ impl<S: Storage> Conversation<S> {
         Ok(run)
     }
 
+    /// A handle that sends messages to this conversation while it runs, and
+    /// queues follow-ups for when it would stop. See [`Inbox`].
+    pub fn inbox(&self) -> Inbox {
+        self.inbox.clone()
+    }
+
     /// The backend holding this conversation.
     ///
     /// Everything it holds, which is not always everything that was sent: a
@@ -336,7 +345,8 @@ impl<S: Storage> Conversation<S> {
     ///
     /// The conversation stays usable: the next [`Conversation::send`] loads an
     /// empty transcript and continues with the same agent, the same backend
-    /// and the same window. This is a reset, not a teardown.
+    /// and the same window. Messages waiting in the [`Inbox`] are dropped
+    /// too. This is a reset, not a teardown.
     ///
     /// Dropping a `Conversation` is not a substitute. It is one for a
     /// transcript held in this process, which dies with the value, and it is
@@ -364,6 +374,7 @@ impl<S: Storage> Conversation<S> {
             .await
             .map_err(|error| self.agent.storage_error(format!("storage clear: {error}")))?;
         self.cache.clear();
+        self.inbox.take();
         Ok(())
     }
 
@@ -509,8 +520,8 @@ impl<S: Storage> Conversation<S> {
     /// the model is called again, so a call that ran is not run twice when
     /// that request fails. A process that dies while a tool runs can still
     /// run it again on the next resume, so a tool with a side effect should be
-    /// safe to repeat. The agent's memory applies, but the message that began
-    /// the run is always sent.
+    /// safe to repeat. The agent's memory applies, but every message you sent
+    /// since the last answer is always sent.
     ///
     /// This is a new run, with its own turn limit and token budget.
     /// Sending a new message instead abandons the waiting calls.
@@ -634,16 +645,14 @@ impl<S: Storage> Conversation<S> {
                 .load()
                 .await
                 .map_err(|error| self.agent.storage_error(format!("storage load: {error}")))?;
-            let task = stored
-                .iter()
-                .rfind(|message| message.role == Role::User)
-                .cloned();
+            let asked = asked(&stored);
             let mut history = self.recall(stored).await?;
-            keep_task(&mut history, task);
+            keep_asked(&mut history, &asked);
             super::repair::repair(&mut history);
             let steps = Steps {
                 storage: &mut self.storage,
                 unsaved: Vec::new(),
+                inbox: &self.inbox,
             };
             self.agent
                 .run_inner(history, steps, cx, sink.as_deref_mut(), usage, resumed)
@@ -691,8 +700,22 @@ impl<S: Storage> Conversation<S> {
             .map_err(|error| self.agent.storage_error(format!("storage load: {error}")))?;
 
         let active = self.activate(&stored);
+        let calls_wait = !unanswered(&stored).is_empty();
         let mut history = self.recall(stored).await?;
 
+        // What waited since the last run goes first, saved on its own so a
+        // failed first request still stores nothing of `turn`. Not while calls
+        // wait, since `turn` may be their result and must follow them.
+        if !calls_wait {
+            let waiting = self.inbox.take_sent();
+            if !waiting.is_empty() {
+                history.extend(waiting.iter().cloned());
+                self.storage.append(waiting).await.map_err(|error| {
+                    self.agent.storage_error(format!("storage append: {error}"))
+                })?;
+            }
+        }
+
         history.push(turn.clone());
 
         // Every backend decides its own trimming, including ones nobody here
@@ -710,8 +733,8 @@ impl<S: Storage> Conversation<S> {
         // `repair` only removes content and never reorders, and the turn was
         // pushed last, so it is still last and still equal unless the repair
         // pass took it or part of it. Checking here rather than after the run
-        // is what makes the refusal free: no request is sent and storage is
-        // never appended to.
+        // is what makes the refusal free: no request is sent and nothing of the
+        // turn is stored.
         //
         // Partial removal counts. A turn of text plus an orphaned tool result
         // keeps its text and loses the result, and sending the surviving half
@@ -768,6 +791,7 @@ impl<S: Storage> Conversation<S> {
         let steps = Steps {
             storage: &mut self.storage,
             unsaved: vec![turn],
+            inbox: &self.inbox,
         };
         let run = self
             .agent
@@ -845,18 +869,39 @@ fn already_called(stored: &[Message], active: Option<&str>) -> bool {
         })
 }
 
-/// Puts the message that began the run back into `history` when the memory
-/// left it out, ahead of the steps it kept. A send never loses it, since the
-/// memory sees only what came before.
-fn keep_task(history: &mut Vec<Message>, task: Option<Message>) {
-    let Some(task) = task.filter(|task| !history.contains(task)) else {
-        return;
-    };
-    let at = history
+/// The user messages since the last answer, which are the one that began the
+/// run and those its inbox delivered.
+fn asked(stored: &[Message]) -> Vec<Message> {
+    let is_call = |content: &InputContent| matches!(content, InputContent::ToolCall { .. });
+    let from = stored
+        .iter()
+        .rposition(|message| {
+            message.role == Role::Assistant && !message.content.iter().any(is_call)
+        })
+        .map_or(0, |answer| answer + 1);
+    stored[from..]
         .iter()
-        .position(|message| message.role == Role::Assistant)
-        .unwrap_or(history.len());
-    history.insert(at, task);
+        .filter(|message| message.role == Role::User)
+        .cloned()
+        .collect()
+}
+
+/// Puts the `asked` messages the memory left out back into `history`, ahead of
+/// the steps it kept. A send never loses them, since the memory sees only what
+/// came before.
+fn keep_asked(history: &mut Vec<Message>, asked: &[Message]) {
+    // Matched newest first, since a memory drops the oldest.
+    let mut missing = asked.len();
+    let mut at = history.len();
+    while missing > 0 {
+        let kept = history[..at].iter().rposition(|m| *m == asked[missing - 1]);
+        let Some(kept) = kept else { break };
+        at = kept;
+        missing -= 1;
+    }
+    let first_step = history.iter().position(|m| m.role == Role::Assistant);
+    let at = first_step.map_or(at, |step| step.min(at));
+    history.splice(at..at, asked[..missing].iter().cloned());
 }
 
 /// The calls of the last model turn that have no result yet.
diff --git a/src/agent/inbox.rs b/src/agent/inbox.rs
new file mode 100644
index 0000000..af3c480
--- /dev/null
+++ b/src/agent/inbox.rs
@@ -0,0 +1,101 @@
+//! Messages for a run that is already going on.
+
+use crate::Message;
+use std::collections::VecDeque;
+use std::sync::{Arc, Mutex};
+
+/// A way to talk to a conversation while it runs, made by
+/// [`crate::Conversation::inbox`].
+///
+/// Clones share one queue, so take the handle before starting a run and use
+/// it from another task:
+///
+/// ```no_run
+/// # async fn run(agent: freyja::Agent) -> Result<(), freyja::Error> {
+/// use freyja::InMemoryStorage;
+///
+/// let mut chat = agent.conversation(InMemoryStorage::new());
+/// let inbox = chat.inbox();
+/// let running = tokio::spawn(async move { chat.send("Fix the failing test").await });
+///
+/// inbox.send("The bug is in the parser, leave the lexer alone");
+/// inbox.follow_up("Now write the changelog entry");
+/// println!("{}", running.await.expect("the run does not panic")?.answer);
+/// # Ok(())
+/// # }
+/// ```
+///
+/// A delivered message is saved to storage before the model sees it, and the
+/// model calls it leads to count against the same turn limit and budget.
+/// [`crate::Run::answer`] answers the message delivered last, and storage
+/// holds the answers before it.
+///
+/// A message the run ended without delivering stays here. The next run
+/// delivers it, ahead of the message given to
+/// [`crate::Conversation::send`], or [`Inbox::take`] hands it back. Waiting
+/// messages live in this process only, so one that was never delivered does
+/// not survive a restart.
+#[derive(Debug, Clone, Default)]
+pub struct Inbox {
+    queues: Arc<Mutex<Queues>>,
+}
+
+#[derive(Debug, Default)]
+struct Queues {
+    sent: Vec<Message>,
+    follow_ups: VecDeque<Message>,
+}
+
+impl Inbox {
+    /// Gives the running agent a message with its next model call.
+    ///
+    /// Tools already running finish first, and the message follows their
+    /// results. When the model was about to stop with an answer, the run goes
+    /// on instead. Nothing in progress is cut off: use [`crate::Cancel`] for
+    /// that.
+    pub fn send(&self, message: impl Into<Message>) {
+        self.lock().sent.push(message.into());
+    }
+
+    /// Queues a message for when the agent would stop with an answer.
+    ///
+    /// Follow-ups are delivered one at a time, in the order they were queued,
+    /// each once the model has answered what came before it. A run that stops
+    /// for any other reason than [`crate::StopReason::Answered`], or that has
+    /// no turns left, leaves them queued.
+    pub fn follow_up(&self, message: impl Into<Message>) {
+        self.lock().follow_ups.push_back(message.into());
+    }
+
+    /// Takes back every message not delivered yet, those from [`Inbox::send`]
+    /// before those from [`Inbox::follow_up`].
+    pub fn take(&self) -> Vec<Message> {
+        let mut queues = self.lock();
+        let mut messages = core::mem::take(&mut queues.sent);
+        messages.extend(queues.follow_ups.drain(..));
+        messages
+    }
+
+    /// What goes in the next model call.
+    pub(crate) fn take_sent(&self) -> Vec<Message> {
+        core::mem::take(&mut self.lock().sent)
+    }
+
+    /// What keeps a run going that would stop now: the sent messages, or the
+    /// oldest follow-up when there are none.
+    pub(crate) fn take_next(&self) -> Vec<Message> {
+        let mut queues = self.lock();
+        if queues.sent.is_empty() {
+            return queues.follow_ups.pop_front().into_iter().collect();
+        }
+        core::mem::take(&mut queues.sent)
+    }
+
+    fn lock(&self) -> std::sync::MutexGuard<'_, Queues> {
+        // A panic while the lock is held cannot leave the queues half
+        // written, so a poisoned lock is still safe to read.
+        self.queues
+            .lock()
+            .unwrap_or_else(|poisoned| poisoned.into_inner())
+    }
+}
diff --git a/src/agent/mod.rs b/src/agent/mod.rs
index 3ecb281..482f57d 100644
--- a/src/agent/mod.rs
+++ b/src/agent/mod.rs
@@ -5,6 +5,7 @@ mod cancel;
 mod conversation;
 mod cost;
 mod hook;
+mod inbox;
 #[cfg(feature = "tracing")]
 mod otel;
 pub(crate) mod repair;
@@ -19,6 +20,7 @@ pub use cancel::Cancel;
 pub use conversation::{Asking, Compact, Conversation, Resuming, Sending};
 pub use cost::Cost;
 pub use hook::{Flow, Hook};
+pub use inbox::Inbox;
 pub use team::Team;
 pub use tool::AgentTool;
 #[cfg(feature = "tracing")]
diff --git a/src/agent/run.rs b/src/agent/run.rs
index 8ca9b68..ada6665 100644
--- a/src/agent/run.rs
+++ b/src/agent/run.rs
@@ -1,4 +1,4 @@
-use super::{Agent, AgentEvent, Budget, Cancel, Cost, Decision, Run, StopReason, ToolCall};
+use super::{Agent, AgentEvent, Budget, Cancel, Cost, Decision, Inbox, Run, StopReason, ToolCall};
 use crate::{
     Context, Error, GenerateRequest, GenerateResponse, Message, OutputContent, ResponseStatus,
     Storage, ToolChoice, Usage,
@@ -24,6 +24,8 @@ pub(crate) struct Steps<'s> {
     pub(crate) storage: &'s mut dyn Storage,
     /// Messages the run sends that `storage` does not hold yet, oldest first.
     pub(crate) unsaved: Vec<Message>,
+    /// What the caller sends while the run goes on.
+    pub(crate) inbox: &'s Inbox,
 }
 
 impl Agent {
@@ -51,6 +53,19 @@ impl Agent {
             .map_err(|error| self.storage_error(format!("storage append: {error}")))
     }
 
+    /// Adds `messages` from the inbox to the run, and saves them at once, so
+    /// they are in storage whatever happens to the request carrying them.
+    async fn deliver(
+        &self,
+        messages: Vec<Message>,
+        request: &mut GenerateRequest,
+        steps: &mut Steps<'_>,
+    ) -> Result<(), Error> {
+        request.messages.extend(messages.iter().cloned());
+        steps.unsaved.extend(messages);
+        self.save(steps).await
+    }
+
     /// Runs `run` as it is.
     #[cfg(not(feature = "tracing"))]
     pub(crate) async fn spanned<F>(run: F) -> Result<Run, Error>
@@ -156,6 +171,24 @@ impl Agent {
         let mut turns = 0usize;
 
         for turn in 0..self.max_turns {
+            if shared_spent(cx) {
+                stop = StopReason::OverBudget;
+                break;
+            }
+
+            if let Some(reason) = cx.get::<Cancel>().and_then(Cancel::reason) {
+                stop = StopReason::Stopped(reason);
+                break;
+            }
+
+            // The caller's own message is still unsaved before the first
+            // reply, and saving it here would store it even when that first
+            // request fails. What arrived since waits one turn instead.
+            if steps.unsaved.is_empty() {
+                self.deliver(steps.inbox.take_sent(), &mut request, &mut steps)
+                    .await?;
+            }
+
             // Prepended to the transcript and taken off again, rather than
             // swapped for a copy carrying it. The copy was a deep clone of
             // every message on every turn, and this moves the same pointers
@@ -170,22 +203,6 @@ impl Agent {
                     .insert(0, Message::text(crate::Role::System, system.clone()));
             }
 
-            if shared_spent(cx) {
-                if self.system.is_some() {
-                    request.messages.remove(0);
-                }
-                stop = StopReason::OverBudget;
-                break;
-            }
-
-            if let Some(reason) = cx.get::<Cancel>().and_then(Cancel::reason) {
-                if self.system.is_some() {
-                    request.messages.remove(0);
-                }
-                stop = StopReason::Stopped(reason);
-                break;
-            }
-
             if let Some(reason) =
                 super::hook::first_stop(&self.hooks, |hook| hook.before_model(&request, cx))
             {
@@ -299,16 +316,28 @@ impl Agent {
                 }
             }
 
-            if !response.has_tool_calls() {
-                answer = response.output_text();
-                stop = StopReason::Answered;
-                break;
-            }
-
             if turn == 0 && request.tool_choice == Some(ToolChoice::Required) {
                 request.tool_choice = Some(ToolChoice::Auto);
             }
 
+            if !response.has_tool_calls() {
+                // Left in the inbox when the run cannot make another request,
+                // so this answer is returned instead of a limit.
+                let cancelled = cx.get::<Cancel>().is_some_and(Cancel::is_cancelled);
+                let next = if cancelled || turn + 1 == self.max_turns {
+                    Vec::new()
+                } else {
+                    steps.inbox.take_next()
+                };
+                if next.is_empty() {
+                    answer = response.output_text();
+                    stop = StopReason::Answered;
+                    break;
+                }
+                self.deliver(next, &mut request, &mut steps).await?;
+                continue;
+            }
+
             // Owned, so the futures below do not borrow `response`.
             let calls: Vec<ToolCall> = response
                 .tool_calls()
diff --git a/src/lib.rs b/src/lib.rs
index 4990ccc..aaeab5f 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -111,7 +111,7 @@ mod transport;
 pub use agent::Tracing;
 pub use agent::{
     Agent, AgentEvent, AgentTool, Asking, Budget, Cancel, Compact, Conversation, Cost, Decision,
-    Flow, Hook, Resuming, Run, Sending, StopReason, Team, ToolCall,
+    Flow, Hook, Inbox, Resuming, Run, Sending, StopReason, Team, ToolCall,
 };
 pub use client::Client;
 pub use client::batch::{Batch, BatchCounts, BatchOutcome, BatchRequest, BatchResult, BatchStatus};
```

- [x] Step 4: Run every command of this task's verify clause.
- [x] Step 5: Commit the files listed above as `Send messages to a running agent, and queue follow-ups`.
