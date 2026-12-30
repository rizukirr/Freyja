---
name: freyja
description: Build AI agents and LLM calls in Rust with the freyja crate. Use when a project depends on freyja, freyja-mcp or freyja-sqlx, or when the user wants a Rust agent, chatbot, tool calling, structured output, RAG, an MCP client or server or a multi-agent app on OpenAI, Anthropic, Gemini, Ollama or any OpenAI-compatible endpoint.
license: MIT
compatibility: Requires Rust 1.88 or later. The examples use tokio.
metadata:
  version: "0.14"
  repository: https://github.com/rizukirr/Freyja
---

# Freyja

Freyja is a Rust library for LLM calls and AI agents. You write one `Agent`, and it runs on any provider.

This skill describes freyja 0.14. The API changes between minor versions, so check the version in `Cargo.lock` first. If it is not 0.14, read `https://docs.rs/freyja/<version>` and the [changelog](https://github.com/rizukirr/Freyja/blob/main/CHANGELOG.md) before using a name from here. Never guess a method name. If one is not in this skill, look it up in the docs.

## Rules for the code you write

Read [references/best-practices.md](references/best-practices.md) before you create a project, add a tool with side effects, or put an agent behind a server. The short version:

- Write the smallest program that does the job. Use Freyja's own types and add no wrapper, trait or layer around them. Put the agent in one `build_agent(model)` function, so the app and the tests share it.
- Allow tools by name in a guard and let every other one ask. Check arguments inside the tool. Set `max_turns` and a budget.
- Share one `Client` and one `Agent`, never block inside a tool, and keep tool output short.
- Handle every error and every `StopReason`. Leave no made-up data, hidden failure or unfinished step without telling the user.

## Set up

```bash
cargo add freyja@0.14
cargo add tokio --features macros,rt-multi-thread
```

Add these only when the code uses them:

| Need | Command |
|---|---|
| Typed answers, or a struct as a tool argument | `cargo add serde --features derive` and `cargo add schemars@1` |
| `json!` in tests | `cargo add serde_json` |
| `Retry` with tokio's sleep | `cargo add tokio --features time` |
| Tools from an MCP server, or serving tools as one | `cargo add freyja-mcp@0.14` and, to serve, `cargo add tokio --features macros,rt-multi-thread` |
| SQLite, Postgres or MySQL storage | `cargo add freyja-sqlx@0.14 --features sqlite` (or `postgres`, `mysql`, `pgvector`) and `cargo add sqlx@0.9 --features runtime-tokio`. Needs Rust 1.94 |

## Start here

```rust,no_run
use freyja::{Agent, Client, Preset, InMemoryStorage, tool};

/// Looks up an order by its id and returns its status
#[tool]
fn lookup_order(order_id: String) -> Result<String, String> {
    match order_id.as_str() {
        "A1001" => Ok("shipped, arriving Friday".to_string()),
        _ => Err(format!("no order with id {order_id}")),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::from_preset(Preset::OpenAI);

    let agent = Agent::new(client)
        .system("You are a support agent. Look up an order before talking about it.")
        .tool(lookup_order);

    let mut chat = agent.conversation(InMemoryStorage::new());
    println!("{}", chat.send("Where is order A1001?").await?.answer);
    println!("{}", chat.send("Will it arrive this week?").await?.answer);
    Ok(())
}
```

`agent.ask("...")` answers one message and remembers nothing. Use `agent.conversation(storage)` for anything with more than one message.

A real app needs two more things, both in [references/long-runs.md](references/long-runs.md): `Retry` around the client, so one failed call does not end the work, and a memory or `summarize_at`, so a chat that keeps growing still fits the model.

## Choose a provider

| Provider | Client | Key variable |
|---|---|---|
| OpenAI | `Client::from_preset(Preset::OpenAI)` | `OPENAI_API_KEY` |
| Anthropic | `Client::from_preset(Preset::Anthropic)` | `ANTHROPIC_API_KEY` |
| Gemini | `Client::from_preset(Preset::Gemini)` | `GEMINI_API_KEY` |
| DeepSeek, Groq, OpenRouter and others | `Client::new(Dialect::OpenAIChat, url).api_key(key)` | your choice |
| Ollama, llama.cpp, vLLM | `Client::new(Dialect::OpenAIChat, url)`, with no `.api_key` | none |

There are only those three presets. Everything else is a custom endpoint, and it has no default model, so name one:

```rust,no_run
use freyja::{Agent, Client, Dialect, Preset};

fn clients() -> Result<(), Box<dyn std::error::Error>> {
    // A preset with another model.
    let _openai = Client::from_preset(Preset::OpenAI).default_model("gpt-5.4-mini");

    // Any OpenAI-compatible endpoint. The base URL ends before /chat/completions.
    let deepseek = Client::new(Dialect::OpenAIChat, "https://api.deepseek.com/v1")
        .api_key(std::env::var("DEEPSEEK_API_KEY")?)
        .label("DeepSeek")
        .default_model("deepseek-chat");
    let _agent = Agent::new(deepseek);

    // A local server with no key.
    let local = Client::new(Dialect::OpenAIChat, "http://localhost:11434/v1");
    let _agent = Agent::new(local).model("qwen3");
    Ok(())
}
```

A preset client reads its variable once, when it is built, and `.api_key(key)` overrides it. A request fails with `Error::MissingApiKey` when no key was set. Read keys from the environment. Never write one into code, a test or a commit. Use a model name the user gave or the preset's default, and do not invent one.

## Write tools

- `#[tool]` goes on a free function, sync or `async`, and its `///` doc comment is the description the model reads. A tool with no doc comment does not compile, and neither does the old `description = "..."` attribute. Methods, generics and destructured parameters do not compile. Write `pub fn` when the tool is used from another file, because the tool gets the function's visibility.
- The description is what the model reads to decide when to call it. Say when to use it and what it returns.
- Return `Result<T, E>` for anything that can fail. `Result<String, String>` is fine, since any `E` that implements `Display` works. The model reads the error text and can recover. Spell out `Result<...>` in the signature, because the macro does not see through a type alias.
- Argument types need `Deserialize` and `JsonSchema`. Return types need `Serialize`. A `String` is sent as plain text.
- Pass what a tool needs at run time, such as a user id or a database pool, through `Context`. The model never sees it, so it cannot make up another user's id. Values are found by type, so wrap them in your own types.
- Put `.context(&cx)` on every `ask`, `send` and `resume` whose tools read it. It is not remembered between calls, and a tool that requires a missing value returns an error.
- For a tool whose name or schema is only known at run time, implement the [`Tool` trait](https://docs.rs/freyja/0.14/freyja/trait.Tool.html) on a struct. There is no closure constructor.

```rust,no_run
use freyja::{Agent, Context, Error, ToolError, tool};

struct UserId(String);

/// Lists the open orders of the person in this chat
#[tool]
async fn my_orders(cx: &Context) -> Result<String, ToolError> {
    // `cx` must be the first parameter. It is left out of the schema.
    let user = cx.require::<UserId>()?;
    Ok(format!("open orders of {}: A1001", user.0))
}

async fn answer(agent: &Agent) -> Result<String, Error> {
    let mut cx = Context::new();
    cx.insert(UserId("u_42".to_string()));
    Ok(agent.ask("What have I ordered?").context(&cx).await?.answer)
}
```

Tool arguments come from a model, so check them like input from a stranger. A tool that takes a path, a URL, SQL or a shell command needs its own limits.

## Get a typed answer

```rust,no_run
use freyja::{Agent, Client, Error, ResponseFormat};
use schemars::JsonSchema;
use serde::Deserialize;

/// An invoice found in a text.
#[derive(Deserialize, JsonSchema)]
struct Invoice {
    number: String,
    /// The total in cents.
    total_cents: u64,
}

async fn read_invoice(client: Client, text: &str) -> Result<Invoice, Error> {
    let agent = Agent::new(client).response_format(ResponseFormat::of::<Invoice>());
    agent.ask(text).await?.parse()
}
```

Do not ask for JSON in the prompt and parse it by hand.

## Check why a run stopped

`Ok` does not mean the agent finished. A refusal, the turn limit and a pause are all `Ok`, so check `run.stop` before trusting `run.answer`:

```rust,no_run
use freyja::{Run, StopReason};

fn report(run: &Run) -> String {
    match &run.stop {
        StopReason::Answered => run.answer.clone(),
        StopReason::MaxTurns => format!("not finished after {} turns", run.turns),
        StopReason::Paused => "waiting for approval".to_string(),
        other => format!("stopped: {other:?}"),
    }
}
```

`StopReason` and `AgentEvent` are non-exhaustive, so always keep a last arm. A run makes at most 10 model calls unless you set `max_turns`.

## Ask a person before risky tools

Put a guard on every tool that spends money, deletes, sends or runs a command. `Decision::Ask` pauses the run before the tool runs:

```rust,no_run
use freyja::{Agent, Client, Conversation, Decision, Error, Run, StopReason, Storage, tool};

/// Looks up an order by its id and returns its status
#[tool]
fn lookup_order(order_id: String) -> String {
    format!("{order_id}: delivered")
}

/// Refunds an order in full. A person approves it first
#[tool]
fn refund_order(order_id: String) -> String {
    format!("refunded {order_id}")
}

fn build(client: Client) -> Agent {
    Agent::new(client)
        .tool(lookup_order)
        .tool(refund_order)
        .guard(|call, _cx| match call.name.as_str() {
            "lookup_order" => Decision::Allow,
            _ => Decision::Ask,
        })
}

async fn send<S: Storage>(chat: &mut Conversation<S>, text: &str) -> Result<Run, Error> {
    let mut run = chat.send(text).await?;
    while run.stop == StopReason::Paused {
        // Every call of that turn waits, also the ones the guard allows.
        let mut refused = Vec::new();
        for call in chat.pending().await? {
            println!("{} {}\nallow? [y/n]", call.name, call.arguments);
            let answer = std::io::stdin().lines().next();
            if !answer.is_some_and(|line| line.is_ok_and(|line| line.trim() == "y")) {
                refused.push(call.id);
            }
        }
        run = chat
            .resume(|call| match refused.contains(&call.id) {
                true => Decision::Deny("the user said no".into()),
                false => Decision::Allow,
            })
            .await?;
    }
    Ok(run)
}
```

`resume` asks its closure about each waiting call, except those the guard denies. Match calls by `id`, never by position. `send` and `resume` both take `.context(&cx)` and `.stream(...)`, in any order.

A pause needs a conversation. `ask` keeps no history to resume. Approval is not a sandbox: an allowed command runs with the program's own permissions.

## Give the agent skills

`Agent::skill` is newer than 0.14.0, so check that the version in `Cargo.lock` has it. It takes a folder with a `SKILL.md`, and reads it right away, so it returns a `Result`:

```rust,no_run
use freyja::{Agent, Client};

fn build(client: Client) -> std::io::Result<Agent> {
    Agent::new(client).skills(["skills/refunds", "skills/returns"])
}
```

The model sees each name and description, and reads the rest through one tool, `read_skill`. Allow that name in the guard. A skill it has read stays whole for the rest of the conversation, also under output limits, a window or a summary, so keep `SKILL.md` short. A skill instructs the model and Freyja cannot tell whether it is safe, so follow the review steps in [references/best-practices.md](references/best-practices.md#skills) before you add one.

## Stream the answer

```rust,no_run
use freyja::{AgentEvent, Conversation, Error, Run, Storage, StreamEvent};

async fn stream<S: Storage>(chat: &mut Conversation<S>, text: &str) -> Result<Run, Error> {
    chat.send(text)
        .stream(|event| match event {
            AgentEvent::Model(StreamEvent::TextDelta(text)) => print!("{text}"),
            AgentEvent::ToolStart { name, .. } => println!("[{name}]"),
            _ => {}
        })
        .await
}
```

## Read more when the task needs it

- [references/long-runs.md](references/long-runs.md): saving a chat, resuming after a crash, retries, a backup model, budgets, stopping a run, messages to a running agent, keeping long chats inside the context.
- [references/data-and-agents.md](references/data-and-agents.md): retrieval (RAG), SQL storage, MCP servers as tools or serving tools as one, one agent as another's tool, teams.
- [references/testing.md](references/testing.md): tests with no key and no cost, recorded runs, evals.

The full docs are listed for agents at https://rizukirr.github.io/freyja-web/llms.txt.

## Common mistakes

| Mistake | Do this |
|---|---|
| `.tools([add, my_struct_tool])` | `.tools([add, search]).tool(my_struct_tool)`. An array holds `#[tool]` functions only. A type that implements `Tool` by hand goes in `.tool`, and MCP tools go in their own `.tools` call |
| `.send(&text)` with a `String` | `.send(text.as_str())` or `.send(text)` |
| Writing the tool-calling loop by hand | `Agent` already runs it |
| Sending the same message again after an `Err` | If `chat.unfinished().await?` is true, call `chat.resume(...)`, so finished tools do not run twice |
| `Agent::model("...")` together with `Fallback` | Set `default_model` on each client, because both get the same request |
| Writing a tool that reads `SKILL.md` files | `.skill("skills/refunds")?` |
| Storing API keys or user ids in the system prompt | Keys in the environment, user ids in `Context` |
| Calling a real model in unit tests | `ScriptedModel`, see the testing reference |

## Before you say it is done

1. Run `cargo fmt`, `cargo check` and `cargo clippy`, and fix every warning.
2. Run a test with `ScriptedModel`. It needs no key and costs nothing.
3. Go through the review list at the end of [references/best-practices.md](references/best-practices.md).
4. Ask the user before any run that calls a paid model, and keep the prompt short.
