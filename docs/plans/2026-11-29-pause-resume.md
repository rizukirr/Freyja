# pause-resume: Implementation Plan

**Spec:** docs/specs/2026-11-29-pause-resume-design.md
**Goal:** A guard can answer `Decision::Ask`, which pauses a conversation before any tool of the turn runs, and `Conversation::resume` continues it later from storage.
**Architecture:** The loop in `src/agent.rs` evaluates the guard for every call up front and stops with `StopReason::Paused` on `Ask`. `src/conversation.rs` gains `pending` and the `resume` family, which read the waiting calls from storage, run them through the same tool path as the loop, append the results, and run the loop on. Crate tasks run in `REPO = /home/rizukirr/Projects/freyja/.vibe-worktrees/pause-resume`, the website task in `WEB = /home/rizukirr/Projects/freyja-web/.vibe-worktrees/pause-resume`.

## Global constraints
- Rust 2024, MSRV 1.88. No new dependency. No `Storage` trait change.
- No live LLM calls. Use `cargo --offline`.
- Plain writing: no em or en dash, no semicolon in prose, one line per paragraph in Markdown.
- No commit carries a Co-Authored-By line or any other trailer.

### Task 1: Ask, Paused, pending and resume, with tests (REPO) → verify: in REPO, `cargo --offline test --all-features`, `cargo --offline test`, `cargo --offline test -p downstream`, `cargo --offline clippy --all-features --all-targets -- -D warnings`, `RUSTDOCFLAGS='-D warnings' cargo --offline doc --no-deps --all-features` and `cargo --offline build --examples --all-features` all exit 0

**Blocked by:** none

**Files:**
- Modify: `src/agent.rs`
- Modify: `src/conversation.rs`
- Modify: `src/lib.rs`
- Create: `tests/approval.rs`

- [x] Step 1: Read `src/agent.rs` and `src/conversation.rs` whole.

- [x] Step 2: In `src/agent.rs`, add `Ask` to `Decision`, mark it `#[non_exhaustive]`, and update its doc:

```rust
/// What a guard decided about one requested tool call.
///
/// A `Deny` reaches the model as tool-result text, so the reason is the
/// model's only route to recovering, apologising, asking for permission, or
/// trying something else. A denial with no usable reason burns turns.
///
/// An `Ask` pauses the run with [`StopReason::Paused`] before any tool of
/// that turn runs, until [`crate::Conversation::resume`] settles it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Decision {
    /// Run the tool.
    Allow,
    /// Refuse, and tell the model why.
    Deny(String),
    /// Wait for someone to decide.
    Ask,
}
```

Add to `StopReason`, after `OverBudget`:

```rust
    /// The guard answered [`Decision::Ask`]. The turn's tool calls wait for
    /// [`crate::Conversation::resume`].
    Paused,
```

Add near `Decision`:

```rust
/// A tool call the model asked for that has no result yet.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PendingCall {
    /// The call's correlation id.
    pub id: String,
    /// The tool's name.
    pub name: String,
    /// The model's raw JSON arguments.
    pub arguments: String,
}
```

In `src/lib.rs`, add `PendingCall` to the `pub use agent::{...}` list.

- [x] Step 3: In `src/agent.rs`, add these methods and change `dispatch`:

```rust
    /// The guard's answer for one call, `Allow` when there is no guard.
    pub(crate) fn decide(&self, call: &PendingCall, cx: &Context) -> Decision {
        self.guard.as_ref().map_or(Decision::Allow, |guard| {
            guard(&call.name, &call.arguments, cx)
        })
    }
```

`dispatch` stops calling the guard itself. Its signature becomes `async fn dispatch(&self, name: &str, arguments: &str, denial: Option<String>, cx: &Context) -> (String, Option<String>, Option<Usage>)`, and its first block becomes `if let Some(reason) = denial { let output = format!("denied: {reason}"); ... return (output, stop, None); }`, keeping the `after_tool` hook call exactly as it is now. Update its doc comment: the caller evaluates the guard and passes a denial, so no call reaches a tool without passing it.

Move the tool-running block of the loop (from building the `pending` futures through pushing each `Message::tool_result`) into:

```rust
    /// Runs one turn's calls, concurrently and in order, and returns their
    /// result messages and the first hook stop. `denials` holds, for each
    /// call, why it may not run.
    pub(crate) async fn run_calls(
        &self,
        calls: &[PendingCall],
        denials: Vec<Option<String>>,
        cx: &Context,
        usage: &mut Usage,
        mut sink: Option<&mut EventSink<'_>>,
    ) -> (Vec<Message>, Option<String>) {
```

Keep the existing comment about `buffered` and collecting the futures before streaming them, and keep the order of usage summing, `tool_stop`, the `AgentEvent::ToolResult` sink call and the result message. The exact type of `sink` may be adjusted to whatever borrows cleanly, for example `Option<&mut (dyn FnMut(AgentEvent) + Send)>`.

In the loop, build `calls: Vec<PendingCall>` from `response.tool_calls()`, then:

```rust
            let decisions: Vec<Decision> = calls.iter().map(|call| self.decide(call, cx)).collect();
            if decisions.contains(&Decision::Ask) {
                answer = response.output_text();
                stop = StopReason::Paused;
                break;
            }
            let denials = decisions
                .into_iter()
                .map(|decision| match decision {
                    Decision::Deny(reason) => Some(reason),
                    _ => None,
                })
                .collect();
            let (results, tool_stop) = self
                .run_calls(&calls, denials, cx, &mut usage, sink.as_deref_mut())
                .await;
            request.messages.extend(results);
```

and keep the `tool_stop` and budget checks after it.

- [x] Step 4: Split the span from the loop. Rename the two cfg-gated `run_loop` methods into two cfg-gated `pub(crate) async fn spanned<F>(run: F) -> Result<Run, Error> where F: Future<Output = Result<Run, Error>>` associated functions: without `tracing` it is `run.await`, with it the existing span, `instrument` and record code wraps `run`. Give the loop a starting usage: `run_inner(&self, messages, cx, sink, spent: Usage)` begins `let mut usage = spent;`. Add a `pub(crate) async fn run_loop(&self, messages, cx, sink) -> Result<Run, Error>` that is `Self::spanned(self.run_inner(messages, cx, sink, zero_usage)).await`, where the zero value is a `Usage` with all three fields 0.

The budget check after tools in the loop uses `usage`, so resume's tool usage counts.

- [x] Step 5: In `src/conversation.rs`, factor the history building of `run` into:

```rust
    /// What the model sees of `stored`, after the agent's memory.
    async fn recall(&mut self, stored: Vec<Message>) -> Result<Vec<Message>, Error> {
```

holding the existing `match self.agent.memory_handle()` code, and have `run` call it. Add a free function:

```rust
/// The calls of the last model turn that have no result yet.
fn unanswered(messages: &[Message]) -> Vec<PendingCall> {
    let mut answered = Vec::new();
    for message in messages.iter().rev() {
        if message.role == Role::Tool {
            for content in &message.content {
                if let InputContent::ToolResult { call_id, .. } = content {
                    answered.push(call_id.as_str());
                }
            }
            continue;
        }
        return message
            .content
            .iter()
            .filter_map(|content| match content {
                InputContent::ToolCall {
                    id,
                    name,
                    arguments,
                } if !answered.contains(&id.as_str()) => Some(PendingCall {
                    id: id.clone(),
                    name: name.clone(),
                    arguments: arguments.clone(),
                }),
                _ => None,
            })
            .collect();
    }
    Vec::new()
}
```

- [x] Step 6: Add to `impl<S: Storage> Conversation<S>`, after `send_streaming_with`:

```rust
    /// The tool calls waiting for an answer: every unanswered call of the
    /// last model turn in storage.
    ///
    /// A run that paused on [`crate::Decision::Ask`] leaves its calls here,
    /// and so does one a hook or the token budget stopped before its tools
    /// ran. Empty when nothing waits.
    pub async fn pending(&mut self) -> Result<Vec<PendingCall>, Error> {
        let stored = self
            .storage
            .load()
            .await
            .map_err(|error| self.agent.storage_error(format!("storage load: {error}")))?;
        Ok(unanswered(&stored))
    }

    /// Settles the waiting calls and carries the conversation on.
    ///
    /// `decide` is asked about each call of [`Conversation::pending`] that the
    /// guard does not deny. `Allow` runs it, `Deny` tells the model why not,
    /// and `Ask` for any call leaves everything waiting: nothing runs and the
    /// run returns [`crate::StopReason::Paused`]. The results are saved before
    /// the model is called again, so a call that ran is not run twice when
    /// that request fails. A process that dies while a tool runs can still
    /// run it again on the next resume, so a tool with a side effect should be
    /// safe to repeat.
    ///
    /// This is a new run, with its own turn limit and token budget.
    /// Sending a new message instead abandons the waiting calls.
    ///
    /// ```no_run
    /// # async fn run(agent: freyja::Agent) -> Result<(), freyja::Error> {
    /// use freyja::{Decision, InMemoryStorage, StopReason};
    ///
    /// let mut chat = agent.conversation(InMemoryStorage::new());
    /// let run = chat.send("Email the report to Sam").await?;
    /// if run.stop == StopReason::Paused {
    ///     for call in chat.pending().await? {
    ///         println!("{} wants to run with {}", call.name, call.arguments);
    ///     }
    ///     chat.resume(|_call| Decision::Allow).await?;
    /// }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when no call is waiting, and as [`Conversation::send`] does.
    pub async fn resume(
        &mut self,
        decide: impl FnMut(&PendingCall) -> Decision + Send,
    ) -> Result<Run, Error> {
        self.resume_with(&Context::new(), decide).await
    }

    /// [`Conversation::resume`] with per-run context.
    pub async fn resume_with(
        &mut self,
        cx: &Context,
        decide: impl FnMut(&PendingCall) -> Decision + Send,
    ) -> Result<Run, Error> {
        self.resume_run(cx, decide, None).await
    }

    /// [`Conversation::resume`], streaming as [`Conversation::send_streaming`]
    /// does.
    pub async fn resume_streaming(
        &mut self,
        decide: impl FnMut(&PendingCall) -> Decision + Send,
        on_event: impl FnMut(AgentEvent) + Send,
    ) -> Result<Run, Error> {
        self.resume_streaming_with(&Context::new(), decide, on_event)
            .await
    }

    /// [`Conversation::resume_streaming`] with per-run context.
    pub async fn resume_streaming_with(
        &mut self,
        cx: &Context,
        decide: impl FnMut(&PendingCall) -> Decision + Send,
        mut on_event: impl FnMut(AgentEvent) + Send,
    ) -> Result<Run, Error> {
        self.resume_run(cx, decide, Some(&mut on_event)).await
    }
```

and the private body:

```rust
    async fn resume_run(
        &mut self,
        cx: &Context,
        mut decide: impl FnMut(&PendingCall) -> Decision + Send,
        mut sink: Option<EventSink<'_>>,
    ) -> Result<Run, Error> {
        let stored = self
            .storage
            .load()
            .await
            .map_err(|error| self.agent.storage_error(format!("storage load: {error}")))?;
        let calls = unanswered(&stored);
        if calls.is_empty() {
            return Err(self
                .agent
                .storage_error("nothing to resume: no tool call is waiting".into()));
        }

        let mut denials = Vec::with_capacity(calls.len());
        let mut waiting = false;
        for call in &calls {
            let decision = match self.agent.decide(call, cx) {
                Decision::Deny(reason) => Decision::Deny(reason),
                _ => decide(call),
            };
            denials.push(match decision {
                Decision::Allow => None,
                Decision::Deny(reason) => Some(reason),
                Decision::Ask => {
                    waiting = true;
                    None
                }
            });
        }
        let mut usage = Usage {
            input_tokens: 0,
            output_tokens: 0,
            total_tokens: 0,
        };
        if waiting {
            return Ok(Run {
                answer: String::new(),
                stop: StopReason::Paused,
                usage,
                turns: 0,
            });
        }

        Agent::spanned(async {
            // run the calls, save their results, then continue
        })
        .await
    }
```

Fill the `spanned` block with: `let (results, tool_stop) = self.agent.run_calls(&calls, denials, cx, &mut usage, sink.as_deref_mut()).await;`, then `self.storage.append(results)` mapped to `storage_error(format!("storage append: {error}"))`. If `tool_stop` is `Some(reason)`, return `Run { answer: String::new(), stop: StopReason::Stopped(reason), usage, turns: 0 }`. If the agent's token budget is set and `usage.total_tokens >= budget`, return the same with `StopReason::OverBudget` (add a `pub(crate) fn over_budget(&self, total: u64) -> bool` on `Agent` and use it in the loop's checks too). Otherwise load storage again, `self.recall(stored)`, `crate::repair::repair(&mut history)`, `let before = history.len();`, `let run = self.agent.run_inner(&mut history, cx, sink, usage).await?;` (make `run_inner` `pub(crate)`), append `history.split_off(before)` to storage, and return `run`.

- [x] Step 7: Create `tests/approval.rs` covering, each as its own `#[tokio::test]`, driven by `ScriptedModel` and a counting tool:
  1. A turn with one call the guard allows and one it asks about: `StopReason::Paused`, `turns == 1`, neither tool ran, the guard was evaluated exactly once per call, and `pending()` lists both calls with their ids, names and arguments.
  2. `resume(|_| Decision::Allow)`: the tool runs once, the run is `Answered`, the model's next request holds the tool results, `pending()` is empty.
  3. `resume` with `Decision::Deny("no".into())`: the tool does not run and the model reads `denied: no`.
  4. A guard that denies one call and asks about another: `resume` asks `decide` only about the asked one, and the denied one reads its guard reason.
  5. `resume` returning `Decision::Ask`: nothing runs, `Paused`, `turns == 0`, the calls still pending.
  6. A script with only the paused turn: `resume(Allow)` errs on the model call, the tool ran once, `pending()` is empty, and a second `resume` errs without running the tool again.
  7. `resume` on a fresh conversation errs.
  8. `send` on a paused conversation: the model's request holds no tool call and the run answers.
  9. With `JsonlStorage::open` on a file under `std::env::temp_dir()` (name with `std::process::id()`): pause, drop the conversation, reopen the file in a new conversation, `resume(Allow)` answers. Remove the file.
  10. `resume_streaming` sends an `AgentEvent::ToolResult` for the resumed call.
  11. A function `fn assert_send<T: Send>(_: T) {}` called on `chat.resume(|_| Decision::Allow)` without awaiting it.
  12. A sub-agent whose guard asks, used through `into_tool`: the outer model reads a result starting `error:`.
  13. A token budget and a hand-written tool overriding `call_metered`: tool tokens on resume count in `run.usage`, and over budget the run is `OverBudget` with no model call.

- [x] Step 8: Run `cargo --offline fmt`, then every command in the verify clause. Fix any other code in the crate that the new `Decision` variant or `#[non_exhaustive]` breaks, within the Files block.
- [x] Step 9: Commit the files in the Files block as "Pause a run for approval, and resume it from storage".

### Task 2: Changelog and roadmap (REPO) → verify: in REPO, `grep -c "Decision::Ask" CHANGELOG.md` is at least 1 and `grep -c "pause" README.md` is at least 1

**Blocked by:** Task 1

**Files:**
- Modify: `CHANGELOG.md`
- Modify: `README.md`

- [x] Step 1: In `CHANGELOG.md`, under `## Unreleased`, add a blank line, the paragraph "Code written for 0.5 breaks in one place: `Decision` has a new `Ask` variant and is `#[non_exhaustive]`, so a match on it needs a trailing `_` arm.", a blank line, `### Added`, a blank line, and this bullet on one line: "- **A run can pause for approval and resume later.** A guard that answers `Decision::Ask` stops the run with the new `StopReason::Paused` before any tool of that turn runs. `Conversation::pending` lists the waiting calls, and `resume`, `resume_with`, `resume_streaming` and `resume_streaming_with` run or deny them and carry on, even after a restart with a persistent storage. Results are saved before the model is called again." Then a blank line, `### Changed`, a blank line and "- **`Decision` is `#[non_exhaustive]` and has `Ask`.**"
- [x] Step 2: In `README.md`, in the line starting "**Phase 4, orchestration.**", add after the `into_tool` sentence "A guard can pause a run with `Decision::Ask`, and `Conversation::resume` continues it later." and remove "and human-in-the-loop pause and resume" from the unbuilt list, keeping the list grammatical.
- [x] Step 3: Commit both files as "Document pause and resume".

### Task 3: Website (WEB) → verify: in WEB, `npm test` and `npm run build` exit 0, `grep -c "Decision::Ask" docs/building-an-agent.md` is at least 1 and `grep -c "resume" docs/building-an-agent.md` is at least 1

**Blocked by:** Task 1

**Files:**
- Modify: `docs/building-an-agent.md`

- [ ] Step 1: Read `docs/building-an-agent.md`, and in REPO the `resume` docs in `src/conversation.rs`.
- [ ] Step 2: Before `## An agent as a tool`, add `## Asking a person first` with this example and prose covering: `Ask` pauses before any tool of the turn, `pending()` reads the calls from storage so it works after a restart with `JsonlStorage` or a database, `resume` asks about each call the guard does not deny, returning `Ask` keeps waiting, results are saved before the next model call but a process dying mid-tool can repeat it, a new `send` abandons the calls, `Agent::ask` cannot be resumed, a sub-agent that pauses returns an error, each resume is a new run, and the calls a hook or budget stop left can be resumed too.

```rust
let agent = Agent::new(client)
    .tool(send_email)
    .guard(|name, _arguments, _cx| match name {
        "send_email" => Decision::Ask,
        _ => Decision::Allow,
    });

let mut chat = agent.conversation(JsonlStorage::open("chat.jsonl")?);
let run = chat.send("Email the report to Sam").await?;

if run.stop == StopReason::Paused {
    for call in chat.pending().await? {
        println!("{} wants to run with {}", call.name, call.arguments);
    }
}

// Later, even after a restart, with the same file:
let run = chat.resume(|_call| Decision::Allow).await?;
println!("{}", run.answer);
```

- [ ] Step 3: Where the page lists the reasons in `run.stop`, add `Paused`.
- [ ] Step 4: Run `npm test` and `npm run build`.
- [ ] Step 5: Commit in WEB as "Document asking a person first".
