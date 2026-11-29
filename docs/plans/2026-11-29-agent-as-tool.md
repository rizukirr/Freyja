# agent-as-tool: Implementation Plan

**Spec:** docs/specs/2026-11-29-agent-as-tool-design.md
**Goal:** One agent can call another through `Agent::into_tool`, and the inner run's tokens count in the outer run and its budget.
**Architecture:** `Tool` gains a defaulted `call_metered` that also returns usage. A new `AgentTool` overrides it, and `Agent::run_loop` sums tool usage and checks the budget again after tools. Crate tasks run in `REPO = /home/rizukirr/Projects/freyja/.vibe-worktrees/agent-as-tool`, the website task in `WEB = /home/rizukirr/Projects/freyja-web/.vibe-worktrees/agent-as-tool`.

## Global constraints
- Rust 2024, MSRV 1.88. No new dependency.
- Existing `Tool` implementations keep compiling.
- No live LLM calls. Use `cargo --offline`.
- Plain writing: no em or en dash, no semicolon in prose, one line per paragraph in Markdown.
- No commit carries a Co-Authored-By line or any other trailer.

### Task 1: call_metered, AgentTool and their tests (REPO) → verify: in REPO, `cargo --offline test --all-features`, `cargo --offline test`, `cargo --offline test -p downstream`, `cargo --offline clippy --all-features --all-targets -- -D warnings` and `RUSTDOCFLAGS='-D warnings' cargo --offline doc --no-deps --all-features` all exit 0

**Blocked by:** none

**Files:**
- Create: `src/agent_tool.rs`
- Create: `tests/agent_tool.rs`
- Modify: `src/model/tools.rs`
- Modify: `src/model/mod.rs`
- Modify: `src/agent.rs`
- Modify: `src/lib.rs`

- [x] Step 1: In `src/model/tools.rs`, after the `ToolFuture` alias, add:

```rust
/// The future returned by [`Tool::call_metered`]: what the call returned, and
/// the tokens it spent on model calls of its own, if any.
pub type MeteredFuture<'a> =
    Pin<Box<dyn Future<Output = (Result<String, ToolError>, Option<Usage>)> + Send + 'a>>;
```

Import `Usage` in that file from where `ToolChoice` and friends get their types (`use super::Usage;` or `use crate::Usage;`). Inside `trait Tool`, after `fn call`, add:

```rust
    /// Runs the tool and also reports the tokens it spent on model calls of
    /// its own.
    ///
    /// This is what [`crate::Agent`] calls. The default runs [`Tool::call`]
    /// and reports nothing, which is right for a tool that calls no model.
    /// Override it in a tool that does, and the usage is added to the run's
    /// [`Run::usage`](crate::Run::usage) and counted against its
    /// [`token_budget`](crate::Agent::token_budget). A wrapper around another
    /// tool must forward this method as well as `call`, or the wrapped tool's
    /// tokens are not counted.
    fn call_metered<'a>(&'a self, arguments: &'a str, cx: &'a Context) -> MeteredFuture<'a> {
        Box::pin(async move { (self.call(arguments, cx).await, None) })
    }
```

- [x] Step 2: In the `Timeout` doc example on `Tool` in `src/model/tools.rs`, add `MeteredFuture` to its `use freyja::{...}` line and add this method to its `impl Tool for Timeout<T>` block, after `call`:

```rust
///     fn call_metered<'a>(&'a self, arguments: &'a str, cx: &'a Context) -> MeteredFuture<'a> {
///         Box::pin(async move {
///             tokio::time::timeout(self.budget, self.inner.call_metered(arguments, cx))
///                 .await
///                 .unwrap_or_else(|_| {
///                     let error = format!("timed out after {:?}", self.budget);
///                     (Err(ToolError::Execution(error)), None)
///                 })
///         })
///     }
```

and add one sentence to the prose above or below the example: "A wrapper forwards `call_metered` too, so the tokens of a wrapped tool that calls a model are still counted."

- [x] Step 3: In `src/model/mod.rs` add `MeteredFuture` to the `pub use tools::{...}` list, and in `src/lib.rs` add `MeteredFuture` to the `pub use model::{...}` list.

- [x] Step 4: Create `src/agent_tool.rs`:

```rust
//! An agent offered to another agent as a tool.

use crate::{Agent, Context, MeteredFuture, StopReason, Tool, ToolDefinition, ToolError, ToolFuture};
use serde::Deserialize;
use serde_json::json;
use std::fmt;

/// An [`Agent`] another agent can call, made by [`Agent::into_tool`].
///
/// The calling model passes one string, `task`. Each call runs the inner agent
/// on it with no history, so the inner agent sees nothing of the outer
/// conversation and remembers nothing between calls. Only its final answer
/// goes back. The outer run's [`Context`] reaches the inner agent's tools.
///
/// When the inner run ends any way but [`StopReason::Answered`], or fails, the
/// calling model gets an `error:` result saying why and its run carries on.
/// The inner run's tokens are added to the outer run's usage and count against
/// its budget, except for a run that failed with an [`crate::Error`].
///
/// The outer agent's guard and hooks see only this one call. To vet the inner
/// agent's tools, set a guard on the inner agent.
#[derive(Clone)]
pub struct AgentTool {
    agent: Agent,
    name: String,
    description: String,
}

#[derive(Deserialize)]
struct Task {
    task: String,
}

impl AgentTool {
    pub(crate) fn new(agent: Agent, name: String, description: String) -> Self {
        Self {
            agent,
            name,
            description,
        }
    }
}

impl fmt::Debug for AgentTool {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AgentTool")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl Tool for AgentTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new(&self.name, &self.description)
            .parameters(json!({
                "type": "object",
                "properties": {
                    "task": {
                        "type": "string",
                        "description": "What to do, with everything needed to do it."
                    }
                },
                "required": ["task"],
                "additionalProperties": false
            }))
            .strict(true)
    }

    fn call<'a>(&'a self, arguments: &'a str, cx: &'a Context) -> ToolFuture<'a> {
        Box::pin(async move { self.call_metered(arguments, cx).await.0 })
    }

    fn call_metered<'a>(&'a self, arguments: &'a str, cx: &'a Context) -> MeteredFuture<'a> {
        Box::pin(async move {
            let task = match serde_json::from_str::<Task>(arguments) {
                Ok(parsed) => parsed.task,
                Err(error) => return (Err(ToolError::Arguments(error)), None),
            };
            match self
                .agent
                .conversation(Vec::new())
                .send_with(task, cx)
                .await
            {
                Ok(run) => {
                    let result = if run.stop == StopReason::Answered {
                        Ok(run.answer)
                    } else {
                        Err(ToolError::Execution(format!(
                            "the {} agent stopped without answering: {:?}",
                            self.name, run.stop
                        )))
                    };
                    (result, Some(run.usage))
                }
                Err(error) => (
                    Err(ToolError::Execution(format!(
                        "the {} agent failed: {error}",
                        self.name
                    ))),
                    None,
                ),
            }
        })
    }
}
```

If `ToolDefinition::new` does not accept `&String`, pass `self.name.clone()` and `self.description.clone()`. If `task` (a `String`) does not convert into `Message`, wrap it as `Message::text(crate::Role::User, task)`.

- [x] Step 5: In `src/lib.rs` add `mod agent_tool;` beside `mod agent;` and `pub use agent_tool::AgentTool;` beside the other `pub use` lines.

- [x] Step 6: In `src/agent.rs`, add this method to `impl Agent`, right after `conversation`:

```rust
    /// Turns this agent into a tool that another agent can call.
    ///
    /// The calling model sees `name` and `description` and passes one string,
    /// `task`. See [`crate::AgentTool`] for what a call does.
    ///
    /// ```no_run
    /// # async fn run(client: freyja::Client) -> Result<(), freyja::Error> {
    /// use freyja::Agent;
    ///
    /// let researcher = Agent::new(client.clone())
    ///     .system("You research one question and report what you found.")
    ///     .into_tool("research", "Researches a question and returns the findings");
    ///
    /// let run = Agent::new(client)
    ///     .tool(researcher)
    ///     .ask("What changed in the last Rust release?")
    ///     .await?;
    /// println!("{}", run.answer);
    /// # Ok(())
    /// # }
    /// ```
    pub fn into_tool(
        self,
        name: impl Into<String>,
        description: impl Into<String>,
    ) -> crate::AgentTool {
        crate::AgentTool::new(self, name.into(), description.into())
    }
```

If `Client` is not `Clone`, build both agents from `Client::from_env` style values instead, matching how other doc examples get a client.

- [x] Step 7: In `src/agent.rs`, change `dispatch` to return `(String, Option<String>, Option<Usage>)`. The two early returns (guard deny and hook stop) return `None` as the third value. Replace the tool lookup with:

```rust
        let started = std::time::Instant::now();
        let (output, usage) = match self.tools.iter().find(|tool| tool.name() == name) {
            Some(tool) => {
                let (result, usage) = tool.call_metered(arguments, cx).await;
                (
                    result.unwrap_or_else(|error| format!("error: {error}")),
                    usage,
                )
            }
            None => (format!("error: unknown tool '{name}'"), None),
        };
```

and return `(output, stop, usage)` at the end. In `run_loop` (the method holding the turn loop, named `run_inner`), change the collected type to `Vec<(String, Option<String>, Option<Usage>)>`, and in the loop over the results destructure `(output, stopped, tool_usage)` and add, before pushing the tool result:

```rust
                if let Some(tool_usage) = tool_usage {
                    usage.input_tokens += tool_usage.input_tokens;
                    usage.output_tokens += tool_usage.output_tokens;
                    usage.total_tokens += tool_usage.total_tokens;
                }
```

After the existing `if let Some(reason) = tool_stop { ... break; }` block, add:

```rust
            // Tools that call a model spend too, so the budget is checked
            // again before the next request.
            if self
                .token_budget
                .is_some_and(|budget| usage.total_tokens >= budget)
            {
                answer = response.output_text();
                stop = StopReason::OverBudget;
                break;
            }
```

Update the `token_budget` doc comment: the sum includes what tools report through [`Tool::call_metered`], it is checked after each model call and again after a turn's tools, and when tools take the run over, those tools have run and no further model call is made.

- [x] Step 8: Create `tests/agent_tool.rs`:

```rust
//! One agent calling another through `Agent::into_tool`.

use freyja::testing::ScriptedModel;
use freyja::{
    Agent, Context, GenerateResponse, InMemoryStorage, InputContent, MeteredFuture, OutputContent,
    ResponseStatus, Role, StopReason, Tool, ToolDefinition, ToolFuture, Usage, tool,
};
use serde_json::json;
use std::sync::Arc;

fn usage(total: u64) -> Usage {
    Usage {
        input_tokens: total,
        output_tokens: 0,
        total_tokens: total,
    }
}

fn response(total: u64, status: ResponseStatus, content: OutputContent) -> GenerateResponse {
    GenerateResponse {
        id: "r".into(),
        model: "scripted".into(),
        status,
        content: vec![content],
        usage: Some(usage(total)),
        provider_metadata: None,
    }
}

fn call(name: &str, total: u64, arguments: serde_json::Value) -> GenerateResponse {
    response(
        total,
        ResponseStatus::RequiresAction,
        OutputContent::ToolCall {
            id: "call_1".into(),
            name: name.into(),
            arguments: arguments.to_string(),
        },
    )
}

fn answer(total: u64, text: &str) -> GenerateResponse {
    response(total, ResponseStatus::Completed, OutputContent::Text(text.into()))
}

/// The output of the tool result in the outer model's second request.
fn tool_result(model: &ScriptedModel) -> String {
    let requests = model.requests();
    let last = requests[1].messages.last().expect("a message");
    match &last.content[0] {
        InputContent::ToolResult { output, .. } => output.clone(),
        other => panic!("not a tool result: {other:?}"),
    }
}

fn outer_calling_research() -> Arc<ScriptedModel> {
    Arc::new(
        ScriptedModel::new()
            .respond(call("research", 10, json!({"task": "find it"})))
            .respond(answer(20, "done")),
    )
}

#[tokio::test]
async fn the_inner_agent_answers_the_task_and_its_tokens_count() {
    let outer = outer_calling_research();
    let inner = Arc::new(ScriptedModel::new().respond(answer(100, "findings")));
    let researcher = Agent::new(inner.clone()).into_tool("research", "researches");

    let run = Agent::new(outer.clone())
        .tool(researcher)
        .ask("go")
        .await
        .unwrap();

    assert_eq!(run.answer, "done");
    assert_eq!(run.usage, usage(130));
    assert_eq!(tool_result(&outer), "findings");
    let seen = &inner.requests()[0].messages;
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].role, Role::User);
    assert!(matches!(&seen[0].content[0], InputContent::Text(text) if text == "find it"));
}

struct User(&'static str);

#[tool(description = "says who is asking")]
fn whoami(cx: &Context) -> Result<String, String> {
    cx.get::<User>()
        .map(|user| user.0.to_string())
        .ok_or_else(|| "nobody".to_string())
}

#[tokio::test]
async fn the_context_reaches_the_inner_tools() {
    let outer = outer_calling_research();
    let inner = Arc::new(
        ScriptedModel::new()
            .respond(call("whoami", 1, json!({})))
            .respond(answer(1, "ok")),
    );
    let researcher = Agent::new(inner.clone())
        .tool(whoami)
        .into_tool("research", "researches");
    let mut cx = Context::new();
    cx.insert(User("ada"));
    let agent = Agent::new(outer).tool(researcher);
    let mut chat = agent.conversation(InMemoryStorage::new());

    chat.send_with("go", &cx).await.unwrap();

    let last = inner.requests()[1].messages.last().unwrap().clone();
    assert!(matches!(&last.content[0], InputContent::ToolResult { output, .. } if output == "ada"));
}

/// A hand-written tool that reports tokens of its own.
struct Metered;

impl Tool for Metered {
    fn name(&self) -> &str {
        "research"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new("research", "spends tokens")
    }

    fn call<'a>(&'a self, _arguments: &'a str, _cx: &'a Context) -> ToolFuture<'a> {
        Box::pin(async { Ok("plain".to_string()) })
    }

    fn call_metered<'a>(&'a self, _arguments: &'a str, _cx: &'a Context) -> MeteredFuture<'a> {
        Box::pin(async { (Ok("metered".to_string()), Some(usage(7))) })
    }
}

#[tokio::test]
async fn a_hand_written_tool_can_report_usage() {
    let outer = outer_calling_research();
    let run = Agent::new(outer.clone())
        .tool(Metered)
        .ask("go")
        .await
        .unwrap();
    assert_eq!(run.usage, usage(37));
    assert_eq!(tool_result(&outer), "metered");
}

#[tokio::test]
async fn tool_usage_over_the_budget_stops_before_the_next_model_call() {
    let outer = outer_calling_research();
    let researcher = Agent::new(ScriptedModel::new().respond(answer(100, "findings")))
        .into_tool("research", "researches");

    let run = Agent::new(outer.clone())
        .tool(researcher)
        .token_budget(50)
        .ask("go")
        .await
        .unwrap();

    assert_eq!(run.stop, StopReason::OverBudget);
    assert_eq!(run.turns, 1);
    assert_eq!(run.usage, usage(110));
    assert_eq!(outer.requests().len(), 1);
}

#[tokio::test]
async fn an_inner_failure_is_an_error_result() {
    let outer = outer_calling_research();
    let researcher = Agent::new(ScriptedModel::new()).into_tool("research", "researches");

    let run = Agent::new(outer.clone())
        .tool(researcher)
        .ask("go")
        .await
        .unwrap();

    assert_eq!(run.stop, StopReason::Answered);
    assert!(tool_result(&outer).starts_with("error: the research agent failed"));
}

#[tokio::test]
async fn an_inner_run_without_an_answer_is_an_error_and_still_counts() {
    let outer = outer_calling_research();
    let researcher = Agent::new(ScriptedModel::new().respond(call("missing", 40, json!({}))))
        .max_turns(1)
        .into_tool("research", "researches");

    let run = Agent::new(outer.clone())
        .tool(researcher)
        .ask("go")
        .await
        .unwrap();

    assert!(tool_result(&outer).starts_with("error: the research agent stopped without answering"));
    assert_eq!(run.usage, usage(70));
}

#[tokio::test]
async fn arguments_without_a_task_are_an_error_result() {
    let outer = Arc::new(
        ScriptedModel::new()
            .respond(call("research", 1, json!({})))
            .respond(answer(1, "done")),
    );
    let researcher = Agent::new(ScriptedModel::new()).into_tool("research", "researches");

    Agent::new(outer.clone())
        .tool(researcher)
        .ask("go")
        .await
        .unwrap();

    assert!(tool_result(&outer).starts_with("error: invalid arguments"));
}
```

Check `Context`'s read method name in `src/model/tools.rs` and use it in place of `get` if it differs. Check how `#[tool]` takes `cx: &Context` in `tests/tool_macro.rs`.

- [x] Step 9: Run `cargo --offline fmt`, then every command in the verify clause.
- [x] Step 10: Commit the files in the Files block as "One agent can call another as a tool, and its tokens count".

### Task 2: Changelog and roadmap (REPO) → verify: in REPO, `grep -l into_tool CHANGELOG.md README.md` lists both files

**Blocked by:** Task 1

**Files:**
- Modify: `CHANGELOG.md`
- Modify: `README.md`

- [ ] Step 1: In `CHANGELOG.md`, under `## Unreleased`, add a blank line, `### Added`, a blank line, and this bullet on one line: "- **`Agent::into_tool`, which lets one agent call another.** The calling model passes a `task`, the inner agent runs it with no history, and its answer is the tool result. The inner run's tokens count in the outer run's usage and token budget. `Tool` gains `call_metered`, with a default, so a tool of your own that calls a model can report its tokens too. A wrapper around another tool should forward it."
- [ ] Step 2: In `README.md`, in the line starting "**Phase 4, orchestration.**", keep the existing sentences that describe the phase and add "Started. `Agent::into_tool` lets one agent call another, with the inner run's tokens counted in the outer one. Handoff, workflow primitives, propagated cancellation and pause and resume are not built." Rewrite the line so it reads like the Phase 3 and Phase 5 lines: the bold label, then "Started.", then what ships, then what does not.
- [ ] Step 3: Commit both files as "Document agents as tools".

### Task 3: Website pages (WEB) → verify: in WEB, `npm test` and `npm run build` exit 0, `grep -c into_tool docs/building-an-agent.md` is at least 1 and `grep -c call_metered docs/reference/tools.md` is at least 1

**Blocked by:** Task 1

**Files:**
- Modify: `docs/building-an-agent.md`
- Modify: `docs/reference/tools.md`

- [ ] Step 1: Read `docs/building-an-agent.md`, `docs/reference/tools.md`, and in REPO `src/agent_tool.rs`.
- [ ] Step 2: In `docs/building-an-agent.md`, before `## Next`, add a section `## An agent as a tool` with this code block and short prose on one line per paragraph covering: the calling model passes one `task` string, each call starts fresh with no history, only the answer returns, any other ending is an `error:` result, the inner tokens count in `run.usage` and the outer `token_budget` (a run that fails with an error is not counted, and the total can pass the budget by up to one inner run), and the outer guard and hooks see only the one call, so guard the inner agent's tools on the inner agent.

```rust
let researcher = Agent::new(client.clone())
    .system("You research one question and report what you found.")
    .tool(search)
    .token_budget(5_000)
    .into_tool("research", "Researches a question and returns the findings");

let agent = Agent::new(client)
    .tool(researcher)
    .token_budget(20_000);

let run = agent.ask("What changed in the last Rust release?").await?;
println!("{} ({} tokens)", run.answer, run.usage.total_tokens);
```

- [ ] Step 3: In `docs/reference/tools.md`, add a section `## Reporting tokens` after the section that documents the `Tool` trait: explain `call_metered` and `MeteredFuture`, that the default calls `call` and reports nothing, that the agent adds reported usage to the run and its budget, and that a wrapper must forward it. Link `../building-an-agent.md#an-agent-as-a-tool`.
- [ ] Step 4: Run `npm test` and `npm run build`.
- [ ] Step 5: Commit both files in WEB as "Document agents as tools".
