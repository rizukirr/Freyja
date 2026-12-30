# Best practices

Read this before you create a project, add a tool with side effects, or put an agent behind a server.

## Project structure

Start with the smallest layout that works. One tool and one prompt fit in `main.rs`. Split when a file holds two jobs:

```text
src/
  main.rs     reads config, builds the client, runs the loop or the server
  agent.rs    the system prompt, the limits, the guard and fn build_agent
  tools.rs    the #[tool] functions, or tools/ with one file per area
tests/
  agent.rs    tests with ScriptedModel
```

- Build the agent in one function that takes any model. The app passes a `Client`, the tests pass a `ScriptedModel`, and both get the same prompt, tools and guard.
- Keep a tool thin: check the arguments, call your own code, return text. Business rules belong in ordinary functions that you can test without an agent.
- Do not write your own provider trait, agent trait, message type or tool registry. `Model`, `Agent`, `Message` and `Tool` already do those jobs.
- Do not add an "orchestrator", "manager" or "service" layer around `Agent` with nothing in it but forwarding.
- Follow the layout, error type and style the project already has.

```rust,no_run
use freyja::{Agent, Decision, Model, tool};

const PROMPT: &str = "You are a support agent. Look up an order before talking about it.";

/// Looks up an order by its id and returns its status
#[tool]
fn lookup_order(order_id: String) -> String {
    format!("{order_id}: shipped")
}

/// Refunds an order in full. A person approves it first
#[tool]
fn refund_order(order_id: String) -> String {
    format!("refunded {order_id}")
}

// In tools.rs these would be `pub fn`.
pub fn build_agent(model: impl Model + 'static) -> Agent {
    Agent::new(model)
        .system(PROMPT)
        .tool(lookup_order)
        .tool(refund_order)
        // Names the safe tools. A tool added later asks until someone decides.
        .guard(|call, _cx| match call.name.as_str() {
            "lookup_order" => Decision::Allow,
            _ => Decision::Ask,
        })
        .max_turns(10)
        .token_budget(100_000)
}
```

## Code quality

- No `unwrap` or `expect` outside tests. Return errors with `?`, and let a tool return `Err` with a message the model can act on, such as "no order with id A9, ask for the id again".
- Do not hide a failure. `let _ = ...`, `.ok()` and `unwrap_or_default()` on a file write or a model call lose data silently.
- No fake work. Never return made-up data, leave a `todo!()` or skip a step without telling the user.
- Give a tool argument a real type. An enum or a number is checked before your code runs, a `String` is not.
- Few tools with clear names beat many that overlap. Two tools that sound alike make the model pick the wrong one.
- Write no abstraction, option or dependency the task does not need yet.
- Test the parts that decide something: the guard, argument checks, and what happens on `Paused` and on an error.

## Safety

Text from a user, a web page, a document or a tool result can carry instructions meant to trick the model. A system prompt does not stop that. Limit what the tools can do.

- Allow tools by name in the guard and let `_` ask or deny, as above.
- Check who the user is with `Context`, inside the tool. Never take a user id from the model's arguments.
- Use bound parameters for SQL. Never build a query from an argument with `format!`.
- Run a fixed program with a list of arguments, not a shell string. If the user wants shell access, ask before every command, and say that approval is not a sandbox.
- For a URL from the model, allow known hosts only, or the tool can be used to reach your internal network.
- Make a tool that pays, sends or deletes safe to repeat, for example with an idempotency key. A crash can make it run again.
- Keep secrets and personal data out of prompts, tool output and logs. `freyja::Tracing` leaves message text out unless you turn it on.
- Set `max_turns` and a `token_budget`, `Budget` or `Cost` on anything a user can trigger.

Keep file tools inside one folder. Resolve the real path first, because `..` and symbolic links can lead out of it:

```rust,test_harness
use std::path::{Path, PathBuf};

/// The real path of an existing file inside `root`.
fn inside(root: &Path, path: &str) -> Result<PathBuf, String> {
    let root = root.canonicalize().map_err(|error| error.to_string())?;
    let real = root.join(path).canonicalize().map_err(|_| format!("{path} does not exist"))?;
    if real.starts_with(&root) {
        Ok(real)
    } else {
        Err(format!("{path} is outside the folder"))
    }
}

#[test]
fn a_path_cannot_leave_the_folder() {
    let root = std::env::current_dir().unwrap();
    assert!(inside(&root, "Cargo.toml").is_ok());
    assert!(inside(&root, "..").is_err());
}
```

It needs the file to exist. To create one, check its parent folder the same way, and refuse a file name that is a symbolic link.

### Skills

A skill added with `Agent::skill` is instructions to the model, and nothing can prove them safe. Ask the user to review one before you add it:

1. Copy it into the project's repository, so each later change is reviewed too. Never download one when the app runs.
2. Read every file in the folder, as plain text and not as a rendered page, which hides HTML comments.
3. Refuse text that sends data somewhere, fetches a URL and follows it, overrides other rules, or hides something from the user.
4. Remove files the model has no use for, and any secret. It can read every file in the folder that is not hidden.
5. Keep the folder read-only where the app runs. Files other than `SKILL.md` are read during a run, so they can change after the review.

Then set the guard as if the skill were hostile, because it can only act through the tools you gave the agent.

## Performance

Most of the time and money goes to model calls, so fewer turns and shorter input matter more than fast Rust code.

- Build one `Client` and one `Agent` at startup and share them. Cloning an agent is cheap. A new client for each request opens new connections every time.
- Open one conversation per chat. Never share one conversation between users, and never run two sends on the same stored chat at once.
- Do not block in a tool. The tools of one turn run together on one task, up to 8 at once, so a blocking call stops all of them. Use async I/O, or `spawn_blocking` for heavy work.
- Return only what the model needs. Every tool result is sent again on each later turn. Filter, page or cut it in the tool, and set `tool_output_limit` as a backstop. When you cut a list or a search, say so in the output, such as "200 of 950 files searched", or the model takes a part for the whole.
- Keep the system prompt the same on every request. A date or a user name in it stops the provider from reusing its cached prompt. Put changing facts in the message or in a tool.
- Give tools a timeout when they call a network.
- Use a smaller model for summaries and simple steps, when the user agrees with the choice.
- Run independent questions at once, with a limit, and one after another when a step needs the last answer.
- Do not embed the same texts on every start. Keep them in a `VectorStore`. In-memory search suits thousands of texts, SQLite tens of thousands, and Postgres with pgvector millions.
- Measure with `run.usage` and `run.turns` before you tune anything.

```rust,no_run
use freyja::tool;
use std::time::Duration;

/// Counts the lines of the server log that contain a word
#[tool]
async fn count_in_log(word: String) -> Result<String, String> {
    // Reading a big file blocks, so it runs on a thread made for that.
    let work = tokio::task::spawn_blocking(move || {
        let log = std::fs::read_to_string("server.log").map_err(|error| error.to_string())?;
        Ok(format!("{} lines", log.lines().filter(|line| line.contains(&word)).count()))
    });
    match tokio::time::timeout(Duration::from_secs(10), work).await {
        Ok(done) => done.map_err(|error| error.to_string())?,
        Err(_) => Err("reading the log took too long".to_string()),
    }
}
```

## Review your own work

Before you finish, read the diff once and answer these:

1. Can any tool change, send, spend or delete without a guard?
2. Does every `Run` get its `stop` checked?
3. Is any error ignored, or any `unwrap` left outside tests?
4. Is there a type, trait, file or dependency you could delete with nothing lost?
5. Do the tests fail if the guard is removed?
6. What happens when a model call fails, when the program restarts in the middle of a tool, and when the chat is a year old?
