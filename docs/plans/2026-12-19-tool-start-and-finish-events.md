# tool-start-and-finish-events: Implementation Plan

**Spec:** docs/specs/2026-12-19-tool-start-and-finish-events-design.md
**Goal:** Send an event when each tool starts and when each one finishes, without waiting for the other tools of that turn.
**Architecture:** `AgentEvent` in `src/agent/mod.rs` gains `ToolStart`. In `src/agent/run.rs`, `run_calls` puts the caller's callback behind a mutex that the turn's concurrent calls share. `call_tool` sends `ToolStart` right before a tool runs, and `dispatch` sends `ToolResult` when its call ends.

## Global constraints

- No change to the `Storage`, `Tool` or `Hook` traits, to any stored format, or to dependencies.
- No edit to an existing test's assertions.
- `send`, `resume` and `ask` futures stay `Send`.
- MSRV 1.88.
- No em dash, en dash, semicolon in prose, or curly quote in any comment, doc, changelog line or commit message. Commit messages carry no attribution trailer.

### Task 1: The tool events → verify: `cargo test --all-features`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo fmt --all --check` and `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features -p freyja` exit 0, and `git diff HEAD~1 -- tests` touches no file other than `tests/tool_events.rs`

**Blocked by:** none

**Files:**
- Create: `tests/tool_events.rs`
- Modify: `src/agent/mod.rs`, `src/agent/run.rs`, `src/agent/conversation.rs`, `CHANGELOG.md`, at the lines the diff in step 3 names

- [x] Step 1: Create `tests/tool_events.rs`:

```rust
//! What a streaming caller hears about each tool call, and when.

use freyja::testing::ScriptedModel;
use freyja::{
    Agent, AgentEvent, Cancel, Context, Conversation, Decision, Flow, GenerateResponse, Hook,
    InMemoryStorage, InputContent, OutputContent, ResponseStatus, StopReason, Tool, ToolCall,
    ToolDefinition, ToolFuture,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What happened, in order, written by the callback and by the tools.
type Log = Arc<Mutex<Vec<String>>>;

/// Logs that it runs, then answers with its name, once `gate` opens if it has
/// one.
struct Step {
    name: &'static str,
    log: Log,
    gate: Option<Cancel>,
}

impl Tool for Step {
    fn name(&self) -> &str {
        self.name
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new(self.name, "a step")
    }

    fn call<'a>(&'a self, _arguments: &'a str, _cx: &'a Context) -> ToolFuture<'a> {
        Box::pin(async move {
            self.log.lock().unwrap().push(format!("run {}", self.name));
            if let Some(gate) = &self.gate {
                gate.cancelled().await;
            }
            Ok(format!("{} output", self.name))
        })
    }
}

fn step(name: &'static str, log: &Log) -> Step {
    Step {
        name,
        log: log.clone(),
        gate: None,
    }
}

/// A model that asks for `names` in one turn, then answers.
fn asks_for(names: &[&str]) -> ScriptedModel {
    let calls = names
        .iter()
        .map(|name| OutputContent::ToolCall {
            id: format!("id-{name}"),
            name: name.to_string(),
            arguments: format!("{{\"for\":\"{name}\"}}"),
        })
        .collect();
    ScriptedModel::new()
        .respond(GenerateResponse::new(ResponseStatus::RequiresAction, calls))
        .text("done")
}

/// The line the log keeps for a tool event.
fn line(event: &AgentEvent) -> Option<String> {
    match event {
        AgentEvent::ToolStart {
            id,
            name,
            arguments,
        } => Some(format!("start {id} {name} {arguments}")),
        AgentEvent::ToolResult { id, name, output } => Some(format!("finish {id} {name} {output}")),
        _ => None,
    }
}

/// Sends "go" and returns the log, with the callback's lines in it.
async fn heard(
    chat: &mut Conversation<InMemoryStorage>,
    log: &Log,
    cx: &Context,
) -> (StopReason, Vec<String>) {
    let run = chat
        .send("go")
        .context(cx)
        .stream(|event| log.lock().unwrap().extend(line(&event)))
        .await
        .expect("run");
    (run.stop, log.lock().unwrap().clone())
}

#[tokio::test]
async fn a_start_comes_before_the_tool_runs_and_a_finish_after() {
    let log = Log::default();
    let agent = Agent::new(asks_for(&["a"])).tool(step("a", &log));
    let mut chat = agent.conversation(InMemoryStorage::new());

    let (_, log) = heard(&mut chat, &log, &Context::new()).await;

    assert_eq!(
        log,
        [
            r#"start id-a a {"for":"a"}"#,
            "run a",
            "finish id-a a a output"
        ]
    );
}

#[tokio::test]
async fn a_finish_does_not_wait_for_a_slower_tool() {
    let log = Log::default();
    let gate = Cancel::new();
    let slow = Step {
        gate: Some(gate.clone()),
        ..step("slow", &log)
    };
    let agent = Agent::new(asks_for(&["slow", "fast"]))
        .tool(slow)
        .tool(step("fast", &log));
    let mut chat = agent.conversation(InMemoryStorage::new());

    let mut finished = Vec::new();
    // The slow tool ends only once the fast one was reported, so a late event
    // would hang here.
    let run = chat.send("go").stream(|event| {
        if let AgentEvent::ToolResult { name, .. } = event {
            if name == "fast" {
                gate.cancel("the fast tool was reported");
            }
            finished.push(name);
        }
    });
    tokio::time::timeout(Duration::from_secs(10), run)
        .await
        .expect("the fast result arrives while the slow tool runs")
        .expect("run");

    assert_eq!(finished, ["fast", "slow"]);
    let stored: Vec<&str> = chat
        .storage()
        .messages()
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|content| match content {
            InputContent::ToolResult { output, .. } => Some(output.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(stored, ["slow output", "fast output"]);
}

#[tokio::test]
async fn a_call_that_runs_no_tool_only_finishes() {
    /// Stops the run at every tool call.
    struct Halt;
    impl Hook for Halt {
        fn before_tool(&self, _call: &ToolCall, _cx: &Context) -> Flow {
            Flow::Stop("halt".into())
        }
    }
    /// Trips the cancel in the context once the model has answered.
    struct Trip;
    impl Hook for Trip {
        fn after_model(&self, _: &GenerateResponse, _: Duration, cx: &Context) -> Flow {
            if let Some(cancel) = cx.get::<Cancel>() {
                cancel.cancel("enough");
            }
            Flow::Continue
        }
    }

    let log = Log::default();
    let agent = || Agent::new(asks_for(&["a"])).tool(step("a", &log));
    let cases = [
        (
            agent().guard(|_, _| Decision::Deny("no".into())),
            "finish id-a a denied: no",
        ),
        (agent().hook(Halt), "finish id-a a stopped: halt"),
        (agent().hook(Trip), "finish id-a a stopped: enough"),
        (
            Agent::new(asks_for(&["b"])).tool(step("a", &log)),
            "finish id-b b error: unknown tool 'b'",
        ),
    ];

    for (agent, expected) in cases {
        log.lock().unwrap().clear();
        let mut cx = Context::new();
        cx.insert(Cancel::new());
        let mut chat = agent.conversation(InMemoryStorage::new());
        let (_, log) = heard(&mut chat, &log, &cx).await;
        assert_eq!(log, [expected]);
    }
}

#[tokio::test]
async fn a_resumed_call_is_reported_the_same_way() {
    let log = Log::default();
    let agent = Agent::new(asks_for(&["a"]))
        .tool(step("a", &log))
        .guard(|_, _| Decision::Ask);
    let mut chat = agent.conversation(InMemoryStorage::new());
    let (stop, before) = heard(&mut chat, &log, &Context::new()).await;
    assert_eq!(stop, StopReason::Paused);
    assert!(before.is_empty(), "{before:?}");

    chat.resume(|_| Decision::Allow)
        .stream(|event| log.lock().unwrap().extend(line(&event)))
        .await
        .expect("resume");

    assert_eq!(
        *log.lock().unwrap(),
        [
            r#"start id-a a {"for":"a"}"#,
            "run a",
            "finish id-a a a output"
        ]
    );
}
```

- [x] Step 2: Run `cargo test --all-features --test tool_events`. It fails to compile, because `AgentEvent::ToolStart` does not exist.
- [x] Step 3: Apply this diff with `git apply`:

```diff
diff --git a/CHANGELOG.md b/CHANGELOG.md
index 617ba9e..e6fd6cf 100644
--- a/CHANGELOG.md
+++ b/CHANGELOG.md
@@ -11,10 +11,12 @@ Notable changes per release. Freyja is pre-1.0, so a minor version may break.
 - `Agent::tool_output_limit` sends the model at most so many bytes of each tool output, as its start and its end around a note saying how much is missing. `Agent::old_tool_output_limit` does the same for output older than the newest few turns that ran tools. Both apply to every request of a run, both are off unless set, and storage keeps the whole output.
 - `Agent::summarize_at` summarizes the older steps of a run when its next request would reach a number of tokens, so a long run stays within the model's context. The latest user message and the newest steps are sent as they are, each summary builds on the one before, and its cost counts against the run's budgets. Storage keeps every step, and a later send or `Conversation::resume` reuses the summary.
 - `Conversation::inbox` returns an `Inbox`, a handle for talking to a conversation while it runs. `Inbox::send` gives the agent a message with its next model call, `Inbox::follow_up` queues one for when it would stop with an answer, and `Inbox::take` takes back what was not delivered.
+- `AgentEvent::ToolStart` tells a streaming caller that a tool is about to run, with its id, name and arguments.
 
 ### Changed
 
 - A run saves each step to storage as it finishes: each model reply before its tools run, and each turn's tool results before the next model call. A run that fails after its first model call, or whose process dies, used to store nothing and now keeps every finished step. Sending the same message again after such a failure repeats it. Continue with `Conversation::resume` instead.
+- `AgentEvent::ToolResult` arrives as soon as its tool finishes, not once every tool of the turn has. Events of one turn come in the order the tools finish, and their `id` says which call each belongs to. What the model sees and what is stored keep the order requested.
 
 ## 0.9.4 - 2026-12-18
 
diff --git a/src/agent/conversation.rs b/src/agent/conversation.rs
index 29ad69c..b1eec93 100644
--- a/src/agent/conversation.rs
+++ b/src/agent/conversation.rs
@@ -96,8 +96,8 @@ macro_rules! run_builder {
             #[doc = concat!("Streams every request of this ", $what, ".")]
             ///
             /// `on_event` sees the model's text, reasoning and tool calls as
-            /// they arrive, and each tool's result before it goes back to the
-            /// model. The returned [`Run`] and what is stored are the same as
+            /// they arrive, and each tool call as it starts and as it finishes.
+            /// It runs inline, so a slow one holds up the run. The returned [`Run`] and what is stored are the same as
             /// without streaming.
             pub fn stream(mut self, on_event: impl FnMut(AgentEvent) + Send + 'c) -> Self {
                 self.options.on_event = Some(Box::new(on_event));
@@ -447,6 +447,7 @@ impl<S: Storage> Conversation<S> {
     ///     .context(&cx)
     ///     .stream(|event| match event {
     ///         AgentEvent::Model(StreamEvent::TextDelta(text)) => print!("{text}"),
+    ///         AgentEvent::ToolStart { name, .. } => println!("[{name} started]"),
     ///         AgentEvent::ToolResult { name, output, .. } => println!("[{name}: {output}]"),
     ///         _ => {}
     ///     })
diff --git a/src/agent/mod.rs b/src/agent/mod.rs
index a8f8193..d104f04 100644
--- a/src/agent/mod.rs
+++ b/src/agent/mod.rs
@@ -140,11 +140,27 @@ pub enum AgentEvent {
     /// Something the model streamed, exactly as [`Model::stream`](crate::Model::stream) yields it.
     /// A tool call arrives here as [`StreamEvent::ToolCall`], before it runs.
     Model(StreamEvent),
-    /// A tool finished, and its output is about to go back to the model.
+    /// A tool is about to run.
+    ///
+    /// Sent when the call gets its turn, so one waiting for other calls to
+    /// finish is not reported yet. A call that runs no tool, because it was
+    /// denied, stopped or names no tool, gets only a
+    /// [`AgentEvent::ToolResult`].
+    ToolStart {
+        /// The id of the call, which its [`AgentEvent::ToolResult`] repeats.
+        id: String,
+        /// The tool that runs.
+        name: String,
+        /// The model's raw JSON arguments.
+        arguments: String,
+    },
+    /// A tool finished.
     ///
-    /// Sent once every call the turn requested has finished, in the order the
-    /// model requested them. A denied or failed call is reported too, with the
-    /// text the model will see.
+    /// Sent as soon as this call finishes, while other calls of the same turn
+    /// may still run, so the order is the one they finish in. The model gets
+    /// every result of the turn at once, in the order it requested them. A
+    /// denied or failed call is reported too, with the text the model will
+    /// see.
     ToolResult {
         /// The id of the call this answers.
         id: String,
diff --git a/src/agent/run.rs b/src/agent/run.rs
index 01cbaf9..e628c4c 100644
--- a/src/agent/run.rs
+++ b/src/agent/run.rs
@@ -8,6 +8,7 @@ use futures_util::StreamExt;
 use serde_json::Value;
 use std::collections::HashMap;
 use std::future::Future;
+use std::sync::Mutex;
 
 /// How many tool calls one turn may run at once.
 ///
@@ -22,6 +23,22 @@ use std::future::Future;
 /// order they were requested.
 const MAX_CONCURRENT_TOOL_CALLS: usize = 8;
 
+/// The caller's event callback, shared by the tool calls of one turn.
+///
+/// The calls run in one task and the lock is held only while the callback
+/// runs, so no call ever waits for it.
+type Events<'a> = Mutex<Option<&'a mut (dyn FnMut(AgentEvent) + Send + 'a)>>;
+
+/// Hands `event` to the callback, if there is one.
+fn emit(events: &Events<'_>, event: impl FnOnce() -> AgentEvent) {
+    let mut sink = events
+        .lock()
+        .unwrap_or_else(|poisoned| poisoned.into_inner());
+    if let Some(sink) = sink.as_deref_mut() {
+        sink(event());
+    }
+}
+
 /// Where a run saves its steps as they finish.
 pub(crate) struct Steps<'s> {
     pub(crate) storage: &'s mut dyn Storage,
@@ -496,17 +513,22 @@ impl Agent {
             .map_or(Decision::Allow, |guard| guard(call, cx))
     }
 
-    /// Runs one turn's calls, concurrently and in order, and returns their
-    /// result messages and the first hook stop. `denials` holds, for each
-    /// call, why it may not run.
+    /// Runs one turn's calls concurrently, and returns their result messages
+    /// in the order requested and the first hook stop. `denials` holds, for
+    /// each call, why it may not run. `sink` hears of each call as it starts
+    /// and as it finishes.
     pub(crate) async fn run_calls(
         &self,
         calls: &[ToolCall],
         denials: Vec<Option<String>>,
         cx: &Context,
         usage: &mut Usage,
-        mut sink: Option<&mut (dyn FnMut(AgentEvent) + Send + '_)>,
+        sink: Option<&mut (dyn FnMut(AgentEvent) + Send + '_)>,
     ) -> (Vec<Message>, Option<String>) {
+        let events: Events<'_> = Mutex::new(match sink {
+            Some(sink) => Some(sink),
+            None => None,
+        });
         // Bounded rather than `join_all`, which starts every requested
         // call at once. How many a turn requests is the model's choice,
         // and a tool that opens a socket or a file handle turns that
@@ -521,7 +543,7 @@ impl Agent {
         let pending: Vec<_> = calls
             .iter()
             .zip(denials)
-            .map(|(call, denial)| self.dispatch(call, denial, cx))
+            .map(|(call, denial)| self.dispatch(call, denial, cx, &events))
             .collect();
         let outputs: Vec<(String, Option<String>, Option<Usage>)> =
             futures_util::stream::iter(pending)
@@ -538,13 +560,6 @@ impl Agent {
             if tool_stop.is_none() {
                 tool_stop = stopped;
             }
-            if let Some(sink) = sink.as_deref_mut() {
-                sink(AgentEvent::ToolResult {
-                    id: call.id.clone(),
-                    name: call.name.clone(),
-                    output: output.clone(),
-                });
-            }
             messages.push(Message::tool_result(call.id.clone(), output));
         }
         (messages, tool_stop)
@@ -564,16 +579,35 @@ impl Agent {
         stream.into_response()
     }
 
+    /// Runs one requested call with [`Agent::call_tool`], and reports its
+    /// output.
+    async fn dispatch(
+        &self,
+        call: &ToolCall,
+        denial: Option<String>,
+        cx: &Context,
+        events: &Events<'_>,
+    ) -> (String, Option<String>, Option<Usage>) {
+        let done = self.call_tool(call, denial, cx, events).await;
+        emit(events, || AgentEvent::ToolResult {
+            id: call.id.clone(),
+            name: call.name.clone(),
+            output: done.0.clone(),
+        });
+        done
+    }
+
     /// Runs one requested call, turning every refusal and failure into text
     /// for the model.
     ///
     /// The caller evaluates the guard and passes a denial, so no call reaches
     /// a tool without passing it.
-    async fn dispatch(
+    async fn call_tool(
         &self,
         call: &ToolCall,
         denial: Option<String>,
         cx: &Context,
+        events: &Events<'_>,
     ) -> (String, Option<String>, Option<Usage>) {
         let ToolCall {
             name, arguments, ..
@@ -599,6 +633,11 @@ impl Agent {
         let run = async {
             match self.tools.iter().find(|tool| tool.name() == name.as_str()) {
                 Some(tool) => {
+                    emit(events, || AgentEvent::ToolStart {
+                        id: call.id.clone(),
+                        name: name.clone(),
+                        arguments: arguments.clone(),
+                    });
                     let (result, usage) = tool.call_metered(arguments, cx).await;
                     #[cfg(feature = "tracing")]
                     if result.is_err() {
```

- [x] Step 4: Run every command of the verify clause.
- [x] Step 5: Commit the files above with the message `Send an event when each tool starts and when it finishes`
