# save-each-step: Implementation Plan

**Spec:** docs/specs/2026-12-19-save-each-step-design.md
**Goal:** Save each finished step of a run to storage, and let `resume` continue from the last one.
**Architecture:** The loop in `src/agent/run.rs` appends to the conversation's storage after each model reply and after each turn's tool results, instead of its callers appending once at the end. `Conversation::resume` then accepts any conversation whose last message still needs the model, and `Conversation::unfinished` reports that.

## Global constraints

- No change to the `Storage` trait, to any stored format, or to dependencies.
- No edit to an existing test's assertions.
- `send`, `resume` and `ask` futures stay `Send`.
- MSRV 1.88.
- No em dash, en dash, semicolon in prose, or curly quote in any comment, doc, changelog line or commit message. Commit messages carry no attribution trailer.

### Task 1: The loop saves each step → verify: `cargo test --all-features` and `cargo clippy --workspace --all-targets --all-features -- -D warnings` exit 0, and `git diff HEAD~1 -- tests` touches no file other than `tests/resume.rs`

**Blocked by:** none

**Files:**
- Create: `tests/resume.rs`
- Modify: `src/agent/run.rs:1-351`
- Modify: `src/agent/conversation.rs:218-273`, `src/agent/conversation.rs:410-416`, `src/agent/conversation.rs:585-604`, `src/agent/conversation.rs:717-738`
- Modify: `src/storage/jsonl.rs:67-70`
- Modify: `CHANGELOG.md:1-5`

- [x] Step 1: Create `tests/resume.rs`:

```rust
//! A run that saves each step, and continues from the last one.

use freyja::testing::ScriptedModel;
use freyja::{
    Agent, Budget, Context, Error, InputContent, Message, Role, StopReason, Storage, StorageFuture,
    Tool, ToolDefinition, ToolFuture,
};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// A backend a tool or a test can read while a run is going on.
#[derive(Clone, Default)]
struct Shared {
    messages: Arc<Mutex<Vec<Message>>>,
    appends: Arc<AtomicUsize>,
}

impl Shared {
    fn held(&self) -> Vec<Message> {
        self.messages.lock().expect("not poisoned").clone()
    }

    fn roles(&self) -> Vec<Role> {
        self.held().iter().map(|message| message.role).collect()
    }
}

impl Storage for Shared {
    fn load(&mut self) -> StorageFuture<'_, Vec<Message>> {
        Box::pin(async move { Ok(self.held()) })
    }

    fn append(&mut self, messages: Vec<Message>) -> StorageFuture<'_, ()> {
        Box::pin(async move {
            self.appends.fetch_add(1, Ordering::SeqCst);
            self.messages.lock().expect("not poisoned").extend(messages);
            Ok(())
        })
    }

    fn clear(&mut self) -> StorageFuture<'_, ()> {
        Box::pin(async move {
            self.messages.lock().expect("not poisoned").clear();
            Ok(())
        })
    }
}

/// A tool that counts its runs and notes what storage held when it ran. Its
/// first run never finishes when `hangs` is set.
#[derive(Clone, Default)]
struct Act {
    runs: Arc<AtomicUsize>,
    seen: Arc<Mutex<Vec<Message>>>,
    storage: Shared,
    hangs: bool,
}

impl Tool for Act {
    fn name(&self) -> &str {
        "act"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new("act", "acts")
    }

    fn call<'a>(&'a self, _arguments: &'a str, _cx: &'a Context) -> ToolFuture<'a> {
        Box::pin(async move {
            *self.seen.lock().expect("not poisoned") = self.storage.held();
            if self.runs.fetch_add(1, Ordering::SeqCst) == 0 && self.hangs {
                std::future::pending::<()>().await;
            }
            Ok("done".to_string())
        })
    }
}

fn down() -> Error {
    Error::RateLimit {
        endpoint: "scripted".into(),
        retry_after: None,
        body: "slow down".into(),
    }
}

#[tokio::test]
async fn a_reply_is_saved_before_its_tools_run() {
    let storage = Shared::default();
    let tool = Act {
        storage: storage.clone(),
        ..Act::default()
    };
    let model = ScriptedModel::new().tool_call("act", json!({})).text("ok");
    let agent = Agent::new(model).tool(tool.clone());

    agent.conversation(storage).send("go").await.unwrap();

    let seen = tool.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0], Message::text(Role::User, "go"));
    assert!(matches!(
        &seen[1].content[0],
        InputContent::ToolCall { name, .. } if name == "act"
    ));
}

#[tokio::test]
async fn a_run_that_fails_later_keeps_its_finished_steps() {
    let storage = Shared::default();
    let model = ScriptedModel::new()
        .tool_call("act", json!({}))
        .error(down());
    let agent = Agent::new(model).tool(Act::default());

    let result = agent.conversation(storage.clone()).send("go").await;

    assert!(result.is_err());
    assert_eq!(
        storage.roles(),
        vec![Role::User, Role::Assistant, Role::Tool]
    );
}

#[tokio::test]
async fn a_finished_run_stores_each_message_once() {
    let storage = Shared::default();
    let model = ScriptedModel::new().tool_call("act", json!({})).text("ok");
    let agent = Agent::new(model).tool(Act::default());

    agent.conversation(storage.clone()).send("go").await.unwrap();

    assert_eq!(
        storage.roles(),
        vec![Role::User, Role::Assistant, Role::Tool, Role::Assistant]
    );
    assert_eq!(storage.appends.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_run_stopped_before_its_first_call_keeps_the_message() {
    let storage = Shared::default();
    let agent = Agent::new(ScriptedModel::new());
    let mut cx = Context::new();
    cx.insert(Budget::tokens(0));

    let run = agent
        .conversation(storage.clone())
        .send("go")
        .context(&cx)
        .await
        .unwrap();

    assert_eq!(run.stop, StopReason::OverBudget);
    assert_eq!(storage.held(), vec![Message::text(Role::User, "go")]);
}

#[tokio::test]
async fn a_dropped_send_leaves_its_call_waiting() {
    let storage = Shared::default();
    let tool = Act {
        hangs: true,
        ..Act::default()
    };
    let model = ScriptedModel::new().tool_call("act", json!({}));
    let agent = Agent::new(model).tool(tool.clone());
    let mut chat = agent.conversation(storage);

    let sent = tokio::time::timeout(std::time::Duration::from_millis(50), chat.send("go")).await;

    assert!(sent.is_err(), "the tool never finishes");
    assert_eq!(tool.runs.load(Ordering::SeqCst), 1);
    assert_eq!(chat.pending().await.unwrap().len(), 1);
}
```

- [x] Step 2: Run `cargo test --test resume` and see the tests for saving before tools, for keeping finished steps, and for a dropped send fail. The other two may pass or fail.
- [x] Step 3: In `src/agent/run.rs`, add `Storage` to the `use crate::{...}` list, and add above `impl Agent`:

```rust
/// Where a run saves its steps as they finish.
pub(crate) struct Steps<'s> {
    pub(crate) storage: &'s mut dyn Storage,
    /// Messages the run sends that `storage` does not hold yet, oldest first.
    pub(crate) unsaved: Vec<Message>,
}
```

- [x] Step 4: Replace `run_loop` with:

```rust
    /// Runs the tool loop over `messages`. See `run_inner`.
    pub(crate) async fn run_loop(
        &self,
        messages: Vec<Message>,
        steps: Steps<'_>,
        cx: &Context,
        sink: Option<&mut (dyn FnMut(AgentEvent) + Send + '_)>,
    ) -> Result<Run, Error> {
        let zero = Usage::default();
        Self::spanned(self.run_inner(messages, steps, cx, sink, zero, false)).await
    }

    /// Appends what `steps` holds unsaved, if anything.
    async fn save(&self, steps: &mut Steps<'_>) -> Result<(), Error> {
        if steps.unsaved.is_empty() {
            return Ok(());
        }
        steps
            .storage
            .append(core::mem::take(&mut steps.unsaved))
            .await
            .map_err(|error| self.storage_error(format!("storage append: {error}")))
    }
```

- [x] Step 5: Change `run_inner`. Its signature becomes:

```rust
    pub(crate) async fn run_inner(
        &self,
        messages: Vec<Message>,
        mut steps: Steps<'_>,
        cx: &Context,
        mut sink: Option<&mut (dyn FnMut(AgentEvent) + Send + '_)>,
        spent: Usage,
        resumed: bool,
    ) -> Result<Run, Error> {
```

Inside it: delete `let original_len = messages.len();`. Replace `request.messages = core::mem::take(messages);` with `request.messages = messages;`. Replace the `Some(Err(error))` arm's body so the arm reads `Some(Err(error)) => return Err(error),`. Replace `request.messages.push(response.to_message());` with:

```rust
            // Saved before the hooks and the tools, so a run that dies from
            // here on leaves the reply in storage and its calls waiting.
            let reply = response.to_message();
            request.messages.push(reply.clone());
            steps.unsaved.push(reply);
            self.save(&mut steps).await?;
```

Replace `request.messages.extend(results);` with:

```rust
            request.messages.extend(results.iter().cloned());
            steps.unsaved.extend(results);
            self.save(&mut steps).await?;
```

Replace `*messages = core::mem::take(&mut request.messages);` after the loop with:

```rust
        // Only a run stopped before its first reply has anything left here:
        // the caller's message.
        self.save(&mut steps).await?;
```

- [x] Step 6: Replace the doc comment's first two paragraphs on `run_inner` (from `Runs the tool loop over` to `behind.`) with:

```rust
    /// Runs the tool loop over `messages`, saving each step as it finishes.
    ///
    /// Crate-private: the public way in is [`crate::Conversation::send`]. A
    /// step is one model reply, or the results of the tools one reply asked
    /// for. What `steps` holds unsaved on entry goes in with the first reply,
    /// so a run whose first request fails stores nothing, and one that fails
    /// later leaves every finished step for [`crate::Conversation::resume`].
```

- [x] Step 7: In `src/agent/conversation.rs`, import `use super::run::Steps;`. In `hand_off`, replace everything from `let before = history.len();` through the end of the `self.storage.append(...)` statement with:

```rust
            let steps = Steps {
                storage: &mut self.storage,
                unsaved: Vec::new(),
            };
            run = Agent::spanned(self.agent.run_inner(
                history,
                steps,
                cx,
                sink.as_deref_mut(),
                Usage::default(),
                false,
            ))
            .await?;
```

In `resume_run`, replace everything from `let before = history.len();` through `Ok(run)` with:

```rust
            let steps = Steps {
                storage: &mut self.storage,
                unsaved: Vec::new(),
            };
            self.agent
                .run_inner(history, steps, cx, sink.as_deref_mut(), usage, true)
                .await
```

In `run`, replace everything from `let before = history.len();` to the end of the `self.storage.append(new)` statement with:

```rust
        // The caller's turn is recorded whether or not `repair` kept it in the
        // request. `repair` never writes back, so content it drops from a
        // loaded transcript stays in storage and is dropped again next time,
        // and the caller's turn follows the same rule. Discarding it would
        // return `Ok` while the message existed nowhere.
        let steps = Steps {
            storage: &mut self.storage,
            unsaved: vec![turn],
        };
        let run = self
            .agent
            .run_loop(history, steps, cx, sink.as_deref_mut())
            .await?;
```

Correct the comment at the top of `run` that speaks of an append boundary: `turn` is held because it is compared with what `repair` left and then saved with the first reply.

- [x] Step 8: On `Conversation::send`, replace the paragraph starting `Loads from storage, repairs the transcript` with:

```rust
    /// Loads from storage, repairs the transcript, appends the turn and runs
    /// the loop. Each step is saved as it finishes: your message with the
    /// model's first reply, then every later reply, and the results of the
    /// tools each reply asked for. A run whose first model call fails stores
    /// nothing, so send the message again. One that fails later, or whose
    /// process dies, leaves its finished steps in storage, and sending the
    /// message again would repeat it.
```

- [x] Step 9: In `src/storage/jsonl.rs`, change the sentence about a final line so it says a crash loses at most the step being written.
- [x] Step 10: In `CHANGELOG.md`, add above `## 0.9.4 - 2026-12-18`:

```markdown
## Unreleased

### Changed

- A run saves each step to storage as it finishes: each model reply before its tools run, and each turn's tool results before the next model call. A run that fails after its first model call, or whose process dies, used to store nothing and now keeps every finished step. Sending the same message again after such a failure repeats it.
```

- [x] Step 11: Run `cargo fmt --all`, then `cargo test --all-features`, then `cargo clippy --workspace --all-targets --all-features -- -D warnings`.
- [x] Step 12: Commit as `Save each step of a run as it finishes`.

### Task 2: Resume continues from the last step → verify: `cargo test --all-features`, `cargo test -p freyja-sqlx --all-features`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo fmt --all --check` and `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features -p freyja` exit 0, and `git diff HEAD~1 -- tests` touches no file other than `tests/resume.rs`

**Blocked by:** Task 1

**Files:**
- Modify: `src/agent/run.rs` (the `after_model` timing in `run_inner`)
- Modify: `src/agent/conversation.rs` (`pending`, `resume`, `resume_run`, `send` docs, and the free functions at the end)
- Modify: `tests/resume.rs`
- Modify: `CHANGELOG.md`
- Modify: `README.md:89`

- [x] Step 1: Add to `tests/resume.rs`, extending its `use freyja::{...}` list with `Decision`, `InMemoryStorage`, `JsonlStorage`, `Team` and `ToolChoice`:

```rust
#[tokio::test]
async fn a_failed_run_resumes_after_its_last_results() {
    let model = Arc::new(
        ScriptedModel::new()
            .tool_call("act", json!({}))
            .error(down())
            .text("finished"),
    );
    let tool = Act::default();
    let agent = Agent::new(model.clone())
        .tool(tool.clone())
        .tool_choice(ToolChoice::Required);
    let mut chat = agent.conversation(InMemoryStorage::new());
    assert!(chat.send("go").await.is_err());
    assert!(chat.unfinished().await.unwrap());

    let run = chat
        .resume(|_| panic!("no call is waiting"))
        .await
        .unwrap();

    assert_eq!(run.stop, StopReason::Answered);
    assert_eq!(run.answer, "finished");
    assert_eq!(run.turns, 1);
    assert_eq!(tool.runs.load(Ordering::SeqCst), 1);
    let requests = model.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2].messages, requests[1].messages);
    assert_eq!(requests[2].messages.last().unwrap().role, Role::Tool);
    assert_eq!(requests[2].tool_choice, Some(ToolChoice::Auto));
    assert!(!chat.unfinished().await.unwrap());
}

#[tokio::test]
async fn a_failed_run_resumes_from_a_reopened_file() {
    let path = std::env::temp_dir().join(format!("freyja-resume-{}.jsonl", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let tool = Act::default();
    let first = Agent::new(
        ScriptedModel::new()
            .tool_call("act", json!({}))
            .error(down()),
    )
    .tool(tool.clone());
    let mut chat = first.conversation(JsonlStorage::open(&path).unwrap());
    assert!(chat.send("go").await.is_err());
    drop(chat);

    let second = Agent::new(ScriptedModel::new().text("finished")).tool(tool.clone());
    let mut chat = second.conversation(JsonlStorage::open(&path).unwrap());
    let unfinished = chat.unfinished().await.unwrap();
    let run = chat.resume(|_| Decision::Allow).await.unwrap();
    let _ = std::fs::remove_file(&path);

    assert!(unfinished);
    assert_eq!(run.answer, "finished");
    assert_eq!(tool.runs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_dropped_send_resumes_by_running_its_call() {
    let tool = Act {
        hangs: true,
        ..Act::default()
    };
    let model = ScriptedModel::new()
        .tool_call("act", json!({}))
        .text("finished");
    let agent = Agent::new(model).tool(tool.clone());
    let mut chat = agent.conversation(InMemoryStorage::new());
    let sent = tokio::time::timeout(std::time::Duration::from_millis(50), chat.send("go")).await;
    assert!(sent.is_err(), "the tool never finishes");
    assert!(chat.unfinished().await.unwrap());

    let run = chat.resume(|_| Decision::Allow).await.unwrap();

    assert_eq!(run.answer, "finished");
    assert_eq!(tool.runs.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_message_stopped_before_its_first_call_resumes() {
    let model = Arc::new(ScriptedModel::new().text("finished"));
    let agent = Agent::new(model.clone()).tool_choice(ToolChoice::Required);
    let mut chat = agent.conversation(InMemoryStorage::new());
    let mut cx = Context::new();
    cx.insert(Budget::tokens(0));
    chat.send("go").context(&cx).await.unwrap();
    assert!(chat.unfinished().await.unwrap());

    let run = chat.resume(|_| Decision::Allow).await.unwrap();

    assert_eq!(run.answer, "finished");
    assert_eq!(
        model.requests()[0].tool_choice,
        Some(ToolChoice::Required),
        "no call was forced yet"
    );
}

#[tokio::test]
async fn a_finished_or_empty_conversation_has_nothing_to_resume() {
    let agent = Agent::new(ScriptedModel::new().text("ok"));
    let mut chat = agent.conversation(InMemoryStorage::new());
    assert!(!chat.unfinished().await.unwrap());
    assert!(chat.resume(|_| Decision::Allow).await.is_err());

    chat.send("go").await.unwrap();

    assert!(!chat.unfinished().await.unwrap());
    let error = chat.resume(|_| Decision::Allow).await.unwrap_err();
    assert!(error.to_string().contains("nothing to resume"), "{error}");
}

#[tokio::test]
async fn a_team_resumes_with_the_member_it_handed_to() {
    let desk = Arc::new(ScriptedModel::new().tool_call("transfer_to_billing", json!({})));
    let billing = Arc::new(ScriptedModel::new().error(down()).text("refunded"));
    let team = Team::new()
        .agent("desk", "Routes users", Agent::new(desk.clone()))
        .agent(
            "billing",
            "Answers invoice questions",
            Agent::new(billing.clone()).tool_choice(ToolChoice::Required),
        );
    let mut chat = team.conversation("desk", InMemoryStorage::new());
    assert!(chat.send("charged twice").await.is_err());

    let run = chat.resume(|_| Decision::Allow).await.unwrap();

    assert_eq!(run.answer, "refunded");
    assert_eq!(run.agent.as_deref(), Some("billing"));
    assert_eq!(desk.requests().len(), 1);
    assert_eq!(
        billing.requests()[1].tool_choice,
        Some(ToolChoice::Required)
    );
}
```

- [x] Step 2: Run `cargo test --test resume` and see it fail to compile for want of `unfinished`.
- [x] Step 3: In `src/agent/conversation.rs`, add after `pending`:

```rust
    /// Whether the last run stopped before the model finished, so
    /// [`Conversation::resume`] has something to continue.
    ///
    /// True when the last stored message is a user's, is a tool's result, or
    /// is a model turn with calls still waiting. A program that restarts asks
    /// this to pick up where it died:
    ///
    /// ```no_run
    /// # async fn run(agent: freyja::Agent) -> Result<(), Box<dyn std::error::Error>> {
    /// use freyja::{Decision, JsonlStorage};
    ///
    /// let mut chat = agent.conversation(JsonlStorage::open("chat.jsonl")?);
    /// if chat.unfinished().await? {
    ///     let run = chat.resume(|_call| Decision::Allow).await?;
    ///     println!("{}", run.answer);
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub async fn unfinished(&mut self) -> Result<bool, Error> {
        let stored = self
            .storage
            .load()
            .await
            .map_err(|error| self.agent.storage_error(format!("storage load: {error}")))?;
        Ok(is_unfinished(&stored))
    }
```

and above `unanswered` at the end of the file:

```rust
/// Whether the model still owes the conversation a turn.
fn is_unfinished(stored: &[Message]) -> bool {
    stored.last().is_some_and(|last| match last.role {
        Role::User | Role::Tool => true,
        Role::Assistant => !unanswered(stored).is_empty(),
        Role::System | Role::Developer => false,
    })
}

/// Whether the active member already made its forced call, which is so when
/// `stored` ends in tool results, unless they hand the conversation to it.
fn already_called(stored: &[Message], active: Option<&str>) -> bool {
    let handed = active.map(|name| format!("transferred to {name}"));
    let mut results = stored
        .iter()
        .rev()
        .take_while(|message| message.role == Role::Tool)
        .flat_map(|message| message.content.iter())
        .peekable();
    results.peek().is_some()
        && !results.any(|content| {
            matches!(content, InputContent::ToolResult { output, .. }
                if Some(output) == handed.as_ref())
        })
}
```

- [x] Step 4: In `resume_run`, replace the `if calls.is_empty()` refusal with:

```rust
        if !is_unfinished(&stored) {
            return Err(self
                .agent
                .storage_error("nothing to resume: the last run finished".into()));
        }
        // Waiting calls were made by the active member, so they count too.
        let resumed = !calls.is_empty() || already_called(&stored, active.as_deref());
```

Wrap the `self.storage.append(results)` statement in `if !results.is_empty() { ... }`, and pass `resumed` instead of `true` to `run_inner`. With no waiting call, the loops over `calls`, `run_calls` and `transfer_target` all do nothing.

- [x] Step 5: Update the docs. `resume` opens with `Continues an unfinished run from its last saved step.` Then say that with calls waiting it settles them first, as the existing text describes, and with none waiting it goes straight to the model and never calls `decide`. Say it continues a run that failed, whose process died, or that stopped at its turn limit or budget. Keep the sentences about the results being saved first, about a tool running again after a crash, and about the new turn limit and budget. Its `# Errors` section says it fails when the conversation is empty or its last run finished, see `Conversation::unfinished`. End the `send` paragraph written in Task 1 with the sentence `Continue with [`Conversation::resume`] instead.` The `Resuming` struct doc says `Continuing an unfinished run.`
- [x] Step 6: In `CHANGELOG.md` under `## Unreleased`, add above `### Changed`:

```markdown
### Added

- `Conversation::resume` continues any unfinished run from its last saved step, not only one with tool calls waiting: a run whose model call failed, whose process died, or that stopped at its turn limit or budget. Finished tools are not run again.
- `Conversation::unfinished` says whether there is a run to continue, for a program that restarts over the same storage.
```

and end the existing `### Changed` line with `Continue with Conversation::resume instead.`, the method name in backticks.

- [x] Step 7: In `README.md`, extend the Conversations row with `, and runs that save each step and continue after a failure or a crash`.
- [x] Step 8: In `run_inner` in `src/agent/run.rs`, move `let elapsed = started.elapsed();` up to just before the comment `// Saved before the hooks and the tools`, so the duration `after_model` gets is the model call's and not the storage write's. Add this test to `tests/resume.rs`, with `Flow`, `GenerateResponse` and `Hook` added to the `use freyja::{...}` list. First read `src/agent/hook.rs` and match the trait's real `after_model` signature if it differs:

```rust
/// A backend whose writes take a while.
struct Slow(Vec<Message>);

impl Storage for Slow {
    fn load(&mut self) -> StorageFuture<'_, Vec<Message>> {
        self.0.load()
    }

    fn append(&mut self, messages: Vec<Message>) -> StorageFuture<'_, ()> {
        Box::pin(async move {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            self.0.append(messages).await
        })
    }

    fn clear(&mut self) -> StorageFuture<'_, ()> {
        Storage::clear(&mut self.0)
    }
}

/// Keeps how long the last model call was said to take.
struct Timer(Arc<Mutex<std::time::Duration>>);

impl Hook for Timer {
    fn after_model(
        &self,
        _response: &GenerateResponse,
        elapsed: std::time::Duration,
        _cx: &Context,
    ) -> Flow {
        *self.0.lock().expect("not poisoned") = elapsed;
        Flow::Continue
    }
}

#[tokio::test]
async fn a_slow_save_is_not_counted_as_model_time() {
    let took = Arc::new(Mutex::new(std::time::Duration::MAX));
    let agent = Agent::new(ScriptedModel::new().text("ok")).hook(Timer(took.clone()));

    agent.conversation(Slow(Vec::new())).send("go").await.unwrap();

    assert!(*took.lock().unwrap() < std::time::Duration::from_millis(200));
}
```

- [x] Step 9: Run `cargo fmt --all`, then every command of this task's verify clause.
- [x] Step 10: Commit as `Resume a run from its last saved step`.

### Task 3: A resumed run keeps the message that began it → verify: `cargo test --all-features`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo fmt --all --check` and `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features -p freyja` exit 0, and `git diff HEAD~1 -- tests` touches no file other than `tests/resume.rs`

**Blocked by:** Task 2

**Files:**
- Modify: `src/agent/conversation.rs` (`resume_run`, the docs of `resume` and `unfinished`, and the free functions at the end)
- Modify: `tests/resume.rs`

- [x] Step 1: Add to `tests/resume.rs`, with `HeuristicCounter` and `Window` added to the `use freyja::{...}` list:

```rust
/// Runs three tool turns, fails, resumes, and returns the roles of the
/// request the resume made.
async fn resumed_roles(memory: Window) -> Vec<Role> {
    let model = Arc::new(
        ScriptedModel::new()
            .tool_call("act", json!({}))
            .tool_call("act", json!({}))
            .tool_call("act", json!({}))
            .error(down())
            .text("finished"),
    );
    let agent = Agent::new(model.clone())
        .tool(Act::default())
        .memory(memory);
    let mut chat = agent.conversation(InMemoryStorage::new());
    assert!(chat.send("the task").await.is_err());

    chat.resume(|_| Decision::Allow).await.unwrap();

    let sent = model.requests().pop().expect("a request").messages;
    let task = Message::text(Role::User, "the task");
    assert_eq!(sent.iter().filter(|message| **message == task).count(), 1);
    sent.iter().map(|message| message.role).collect()
}

#[tokio::test]
async fn a_window_cannot_drop_the_message_a_resumed_run_began_with() {
    let one_step = [Role::User, Role::Assistant, Role::Tool];
    assert_eq!(resumed_roles(Window::last(1)).await, one_step);
    assert_eq!(
        resumed_roles(Window::tokens(0, HeuristicCounter)).await,
        one_step
    );
    assert_eq!(resumed_roles(Window::last(20)).await.len(), 7);
}
```

- [x] Step 2: Run `cargo test --test resume` and see the new test fail.
- [x] Step 3: In `src/agent/conversation.rs`, add above `unanswered`:

```rust
/// Puts the message that began the run back into `history` when the memory
/// left it out, ahead of the steps it kept. A send never loses it, since the
/// memory sees only what came before.
fn keep_task(history: &mut Vec<Message>, task: Option<Message>) {
    let Some(task) = task.filter(|task| !history.contains(task)) else {
        return;
    };
    let at = history
        .iter()
        .position(|message| message.role == Role::Assistant)
        .unwrap_or(history.len());
    history.insert(at, task);
}
```

In `resume_run`, inside the async block, replace `let mut history = self.recall(stored).await?;` with:

```rust
            let task = stored
                .iter()
                .rfind(|message| message.role == Role::User)
                .cloned();
            let mut history = self.recall(stored).await?;
            keep_task(&mut history, task);
```

- [x] Step 4: In the docs of `resume`, rewrap the over-long line so every line of the paragraph is at most 80 columns, and add the sentence `The agent's memory applies, but the message that began the run is always sent.` In the docs of `unfinished`, add after the sentence about the last stored message: `A message whose first model call failed was never stored, so it is not what this reports on.`
- [x] Step 5: Run `cargo fmt --all`, then every command of this task's verify clause.
- [x] Step 6: Commit as `Keep the message that began a run when it resumes`.
