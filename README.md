# Freyja

[![CI](https://github.com/rizukirr/Freyja/actions/workflows/ci.yml/badge.svg)](https://github.com/rizukirr/Freyja/actions/workflows/ci.yml)

Build AI agents in Rust, on any model provider.

> [!WARNING]
> Under active development and **not ready for production use**. The public API will change before `1.0.0`.

You write one agent. Freyja speaks OpenAI, Anthropic, Gemini and any OpenAI-compatible endpoint, such as DeepSeek, Groq, OpenRouter or Ollama, so changing vendor is changing one line.

## Quick start

```bash
cargo add freyja
cargo add tokio --features macros,rt-multi-thread
```

```rust
use freyja::{Agent, Client, EndpointPreset, InMemoryStorage, tool};

#[tool(description = "adds two numbers")]
fn add(a: i64, b: i64) -> i64 {
    a + b
}

#[tokio::main]
async fn main() -> Result<(), freyja::Error> {
    let client = Client::from_env(EndpointPreset::OpenAi)?; // or Anthropic, Gemini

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

## What it does

| Area | What you get |
|---|---|
| Agents | Tools from plain functions, parallel tool calls, guards that approve or refuse a call, pausing for a human, hooks around every call |
| Conversations | In-memory, file, Postgres, MySQL or SQLite storage, windows and summaries that keep long chats within the context |
| Multi-agent | One agent as another's tool, and teams that hand a conversation to each other |
| Control | Token budgets, dollar cost limits and a stop signal, each shared by every agent in a request |
| Retrieval | Embeddings on OpenAI and Gemini, and an index an agent can search by meaning, in memory or in Postgres with pgvector |
| Output | Streaming on every provider, and structured output parsed into your own types |
| Testing | A scripted model, record and replay of real runs, and `tracing` spans |

Freyja is a library, not a platform. It does not retry for you, because retrying means sleeping and the caller picks the runtime. `Error::is_retryable()` and `retry_after()` make that decision cheap.

## Documentation

The guides are at [rizukirr.github.io/freyja-web](https://rizukirr.github.io/freyja-web/docs/). Start with [Getting started](https://rizukirr.github.io/freyja-web/docs/getting-started) and [Building an agent](https://rizukirr.github.io/freyja-web/docs/building-an-agent).

The [examples](examples) run against a real provider once its key is set, such as `OPENAI_API_KEY`:

```bash
cargo run --example agent
```

## Development

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

Rust edition 2024, minimum toolchain 1.88. [Architecture](https://rizukirr.github.io/freyja-web/docs/internals/architecture) explains the layout for contributors.

## License

MIT. See [LICENSE](LICENSE).
