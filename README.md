# Freyja

[![CI](https://github.com/rizukirr/Freyja/actions/workflows/ci.yml/badge.svg)](https://github.com/rizukirr/Freyja/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/freyja.svg)](https://crates.io/crates/freyja)
[![docs.rs](https://img.shields.io/docsrs/freyja)](https://docs.rs/freyja)
[![downloads](https://img.shields.io/crates/d/freyja.svg)](https://crates.io/crates/freyja)
[![license](https://img.shields.io/crates/l/freyja.svg)](LICENSE)

Build AI agents in Rust, on any model provider.

You write one agent. Freyja speaks OpenAI, Anthropic, Gemini and any OpenAI-compatible endpoint, such as DeepSeek, Groq, OpenRouter or Ollama, so changing vendor is changing one line.

> [!WARNING]
> Under active development and **not ready for production use**. The public API will change before `1.0.0`.

New here? [Build a customer support agent](https://rizukirr.github.io/freyja-web/docs/recipes/support-agent/) walks through a whole agent in about 120 lines: answers from help articles, order lookups, refunds a person approves, and a test that scores it.

## Quick start

```bash
cargo add freyja
cargo add tokio --features macros,rt-multi-thread
```

```rust
use freyja::{Agent, Client, Preset, InMemoryStorage, tool};

/// adds two numbers
#[tool]
fn add(a: i64, b: i64) -> i64 {
    a + b
}

#[tokio::main]
async fn main() -> Result<(), freyja::Error> {
    let client = Client::from_preset(Preset::OpenAI); // or Anthropic, Gemini

    let agent = Agent::new(client)
        .tool(add)
        .system("Answer in one short sentence.");

    let mut chat = agent.conversation(InMemoryStorage::new());
    println!("{}", chat.send("What is 20 + 22?").await?.answer);
    println!("{}", chat.send("And double that?").await?.answer);
    Ok(())
}
```

`#[tool]` turns a Rust function into a tool the model can call, with its arguments checked against the Rust types. `Agent` runs the loop: it calls the tool, sends the result back and repeats until the model answers. The conversation remembers the first question when the second one arrives.

## Typed answers

Ask for a Rust type instead of text. Derive `JsonSchema` next to `Deserialize`, and the model's answer comes back as your struct.

```bash
cargo add serde --features derive
cargo add schemars
```

```rust
use freyja::{Agent, Client, Preset, ResponseFormat};
use schemars::JsonSchema;
use serde::Deserialize;

/// An invoice found in a text.
#[derive(Deserialize, JsonSchema)]
struct Invoice {
    number: String,
    customer: String,
    total_cents: u64,
}

#[tokio::main]
async fn main() -> Result<(), freyja::Error> {
    let client = Client::from_preset(Preset::Anthropic); // or OpenAI, Gemini

    let agent = Agent::new(client).response_format(ResponseFormat::of::<Invoice>());
    let run = agent.ask("Invoice 42 to Ana Lima comes to $12.50.").await?;

    let invoice: Invoice = run.parse()?;
    println!("#{} for {}: {} cents", invoice.number, invoice.customer, invoice.total_cents);
    Ok(())
}
```

`ResponseFormat::of` derives a strict schema from the type, and doc comments become descriptions the model reads. Tools still work alongside it, so the agent can look things up before it answers.

## Use it with a coding agent

Freyja has a skill that teaches a coding agent to write Freyja code. It is one `SKILL.md` in the open [Agent Skills](https://agentskills.io) format, so the same files work in OpenCode, Claude Code, Codex, Cursor, Gemini CLI, GitHub Copilot, Hermes Agent and others. Run this in your project and pick your agents:

```bash
npx skills add rizukirr/Freyja
```

Without Node, copy [`skills/freyja`](skills/freyja) to `.agents/skills/freyja`, or to `.claude/skills/freyja` for Claude Code. Hermes Agent loads a project's skills only after you run `hermes skills trust` there.

## What it does

| Area | What you get |
|---|---|
| Agents | Tools from plain functions or any MCP server, skills from the folders you name, the same tools served as an MCP server, parallel tool calls, guards that approve or refuse a call, pausing for a human, hooks around every call |
| Conversations | In-memory, file, Postgres, MySQL or SQLite storage, windows, summaries and tool output limits that keep long chats and long runs within the context, runs that save each step and continue after a failure or a crash, and messages and follow-ups sent to an agent while it runs |
| Multi-agent | One agent as another's tool, and teams that hand a conversation to each other |
| Control | Token budgets, dollar cost limits and a stop signal, each shared by every agent in a request, plus retries and a fallback model |
| Retrieval | Embeddings on OpenAI and Gemini, and an index an agent can search by meaning and by words together, in memory, in SQLite or in Postgres with pgvector, filtered by metadata |
| Output | Streaming on every provider, and structured output parsed into your own types |
| Batches | OpenAI and Anthropic batch APIs, at half the price of normal calls |
| Testing | A scripted model, record and replay of real runs, evals that score an agent over fixed questions, and `tracing` spans |

Freyja is a library, not a platform. It picks no async runtime, so `Retry` takes your runtime's sleep function.

## Documentation

The guides are at [rizukirr.github.io/freyja-web](https://rizukirr.github.io/freyja-web/docs/). Start with [Getting started](https://rizukirr.github.io/freyja-web/docs/getting-started) and [Building an agent](https://rizukirr.github.io/freyja-web/docs/building-an-agent).

## Development

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

Two benchmarks print the time and memory of search, with no network and no key. Run them before and after a change on one machine, since the numbers move with the machine:

```bash
cargo bench --bench retrieval
cargo bench -p freyja-sqlx --features sqlite --bench sqlite
```

Rust edition 2024, minimum toolchain 1.88. [Architecture](https://rizukirr.github.io/freyja-web/docs/internals/architecture) explains the layout for contributors.

## License

MIT. See [LICENSE](LICENSE).
