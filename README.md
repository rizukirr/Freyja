# Freyja

[![CI](https://github.com/rizukirr/Freyja/actions/workflows/ci.yml/badge.svg)](https://github.com/rizukirr/Freyja/actions/workflows/ci.yml)

A provider-neutral LLM client for Rust, and the foundation for building agents on top of it.

> [!WARNING]
> Under active development and **not ready for production use**. The public API is unstable and will change without notice before `1.0.0`.

You write one request. Freyja translates it into whatever wire format the model you picked actually speaks, sends it, and translates the answer back. Changing vendor is changing one line.

```rust
let client = Client::from_env(EndpointPreset::OpenAi)?;
// or Anthropic, or Gemini, or any compatible endpoint. Nothing else changes.
```

"Any compatible endpoint" includes ones whose URL follows neither the dialect nor the vendor, and gateways that want a credential of their own beside the key:

```rust
let config = EndpointConfig::new(Dialect::OpenAiChat, "acme-gw", "https://gw.acme.test/v1")
    .api_key_env("ACME_API_KEY")
    .path("/openai/deployments/gpt4/chat/completions") // replaces the dialect's path
    .query("api-version", "2024-02-01")                // pinned on every request
    .header("x-acme-tenant", "engineering")            // printed, it is configuration
    .secret_header("x-acme-passport", &passport);      // withheld, it is a credential
```

Freyja does the URL joining and escaping, so a request never grows a second `?`. A classified value is withheld from `Debug`, from error messages and from `config.url()`. An unclassified one is withheld only if its name happens to look like a credential. For an endpoint that wants the key in the URL rather than a header, `Auth::Query("key")` keeps it out of `config.url()`. See [Custom endpoints](https://rizukirr.github.io/freyja-web/docs/providers/custom).

That matters because every vendor invented a different shape for the same ideas. A tool call is a flat item on OpenAI, a typed step on Gemini, a nested block on Anthropic, and a fourth arrangement on the Chat Completions format most other vendors copy. Your code sees none of it.

## Quick start

```bash
cargo add freyja
cargo add tokio --features macros,rt-multi-thread
```

```rust
use freyja::{Agent, Client, EndpointPreset, InMemoryStorage, tool};

#[tool(description = "adds two numbers. Use it instead of doing arithmetic yourself.")]
fn add(a: i64, b: i64) -> i64 {
    a + b
}

#[tokio::main]
async fn main() -> Result<(), freyja::Error> {
    let client = Client::from_env(EndpointPreset::OpenAi)?;

    let agent = Agent::new(client)
        .tool(add)
        .system("Answer in one short sentence.");

    let mut chat = agent.conversation(InMemoryStorage::new());
    println!("{}", chat.send("What is 20 + 22?").await?.answer);
    println!("{}", chat.send("And double that?").await?.answer);
    Ok(())
}
```

`#[tool]` turns an ordinary Rust function into a tool: its parameters become the argument schema, and the model's JSON is checked against the Rust types before the function runs. `Agent` runs the loop, so when the model asks for `add`, Freyja calls it, sends the result back, and repeats until the model answers. `InMemoryStorage` holds the conversation, so the second question can refer to the first. Once conversations get long, `Agent::memory(Window::last(20))` bounds what is sent each turn and keeps the transcript whole. For a conversation that survives a restart, pass a `JsonlStorage` instead, which keeps it in a file. See [Building an agent](https://rizukirr.github.io/freyja-web/docs/building-an-agent) and [Storage](https://rizukirr.github.io/freyja-web/docs/reference/storage).

`Agent` is built on two calls you can use directly: `Client::generate` sends one request and returns one response, and `Client::stream` delivers the same answer as it arrives, with tool-call arguments assembled for you. See [Requests](https://rizukirr.github.io/freyja-web/docs/reference/requests) and [Streaming](https://rizukirr.github.io/freyja-web/docs/reference/streaming).

```bash
cargo run --example simple           # one question, one answer
cargo run --example streaming        # the same answer, printed as it arrives
cargo run --example tool_loop        # a bounded agent loop
cargo run --example custom_endpoint  # an endpoint with no preset
cargo run --example retry            # a retry loop over the error classification
cargo run --example chat             # an interactive multi-turn conversation
cargo run --example portable         # one request, every vendor, and its limits
cargo run --example structured_output # JSON constrained by a schema, deserialized
cargo run --example images           # an image in a prompt, by URL or data URI
cargo run --example async_tools      # several tool calls running at once
cargo run --example agent            # the loop driven by Agent
cargo run --example guarded_tools    # tool state, run context, failures, and a guard
cargo run --example memory           # bounding what reaches the model, transcript kept whole
cargo run --example persist -- "hi"  # a conversation in a file, continued by the next run
```

## Documentation

Full docs are at [rizukirr.github.io/freyja-web](https://rizukirr.github.io/freyja-web/docs/), written to be read in order:

| Page | What it covers |
|---|---|
| [Introduction](https://rizukirr.github.io/freyja-web/docs/introduction) | What Freyja is, what it is not, and why it exists |
| [Features](https://rizukirr.github.io/freyja-web/docs/features) | What works today, and what does not |
| [Getting started](https://rizukirr.github.io/freyja-web/docs/getting-started) | Install, set a key, make a call |
| [Concepts](https://rizukirr.github.io/freyja-web/docs/concepts) | The five ideas everything else follows from |
| [Building an agent](https://rizukirr.github.io/freyja-web/docs/building-an-agent) | Tools, the loop, and what will bite you |
| [Calling the model directly](https://rizukirr.github.io/freyja-web/docs/calling-the-model-directly) | The low-level calls under Agent |

Then [providers](https://rizukirr.github.io/freyja-web/docs/providers/), the [API reference](https://rizukirr.github.io/freyja-web/docs/#reference), and [internals](https://rizukirr.github.io/freyja-web/docs/internals/architecture) for working on Freyja itself.

## Status

Phases 0 through 2 are complete, and Phase 3 has started: the neutral core is stable, four wire dialects are implemented, tool calling works end to end, typed `#[tool]` functions derive their schemas and dispatchers and may be sync or async, every dialect streams, failures are classified by cause, and a `Memory` set on the agent decides what part of a transcript reaches the model on each turn, over any `Storage` backend.

| Area | State |
|---|---|
| Built-in providers | OpenAI, Gemini, Anthropic, all verified against live APIs |
| Other endpoints | DeepSeek, Groq, OpenRouter, Ollama and friends via `Client::custom` |
| Non-conventional URLs | `path` and `query` reach a gateway whose URL follows neither the dialect nor the vendor |
| Credential safety | The key is redacted wherever Freyja prints itself and marked sensitive on the wire, and `secret_header` and `secret_query` extend both to a second credential |
| Tool calling | Typed `#[tool]` declarations and the full round trip |
| Streaming | All four dialects, text verified live; tool calls offline only |
| Dependencies | `reqwest`, `serde`, `serde_json`, `schemars`, and the companion macro crate |
| Errors | Classified by cause, with `is_retryable()` and `Retry-After` |
| Untrusted endpoints | Same-origin redirects only, and ceilings on body, stream, frame, retry delay and tool fan-out |
| Group-aware trimming | `Window::last`, with `window_by_groups` public for a `Memory` of your own |
| Token-budget trimming | `Window::tokens`, with `window_by_tokens` public for a `Memory` of your own |
| Summarizing dropped turns | `Window::summarize`, with `Conversation::summary` and `Conversation::compact`, and a `Summarizer` that is public for a `Memory` of your own |
| Persistent storage | `JsonlStorage`, one conversation per file, with its state slot in the file and no new dependency |
| Pre-flight checks | `client.check(&request)`, no network call |
| Structured output | `strict_schema()` plus `generate_as::<T>()` |
| Vendor-only fields | `extra_for()`, without forking |

The workspace test suite covers the core, macro expansion, public typed-tool behavior, examples, and doctests. [Features](https://rizukirr.github.io/freyja-web/docs/features) has the honest boundary, including which capabilities each provider refuses.

## Roadmap

The goal: everything you need to build an AI agent in Rust, with no vendor lock-in.

**Phase 0, stabilize the core.** Complete. Portable defaults, tool round trips, opaque reasoning state, pooled HTTP, live verification on every provider.

**Phase 1, production-grade provider layer.** Complete. Four dialects, the dialect/endpoint split, streaming, typed errors, pre-flight checking, typed responses, and strict-mode schema rewriting.

**Phase 2, the agent.** Complete. `Tool` and `#[tool]` derive schemas from sync or async function signatures and provide typed execution, and `Agent` drives the tool-calling loop automatically, dispatching parallel tool calls concurrently, eight at a time. `Tool` is now a trait, so a tool can hold state in its fields, be built at runtime, and report failure as text the model recovers from; `Context` carries per-run data to every call without exposing it to the model. `Agent::guard` vets every requested call before dispatch, so a policy can refuse one and the model reads why. The model is a `Model` trait, so a provider, a cache or a fake model for tests can stand in for `Client`. `Agent::hook` runs code around every model and tool call, and can stop a run, which is where tracing and budgets attach.

**Phase 3, memory and context.** Started. `Storage` is the backend a conversation reads and writes, and it keeps every turn. What reaches the model is decided by a `Memory` set with `Agent::memory`, which works with any `Storage`, so a backend of your own gets windows and summaries without implementing them. `Window::last` bounds a conversation by turn group, and `window_by_groups` is public, so a memory of your own applies the same group-aware rule rather than cutting mid-pair. `Window::tokens` bounds it by an estimated budget instead, given a caller-supplied `TokenCounter`, and the budget covers the transcript only. `Window::summarize` sends a summary of what either window drops, with one extra model call per summary, kept in the storage state slot, and `Conversation::compact` makes one on demand. `JsonlStorage` keeps a conversation in a file, one JSON record per line, so a later process continues it, with its state beside the turns. A backend can be checked with `freyja::testing`, and [extending Freyja](https://rizukirr.github.io/freyja-web/docs/extending) lists the rules. `Client::embed` turns text into vectors on OpenAI-shaped endpoints and Gemini. An `Index` searches texts by meaning, and `Index::into_tool` hands that search to an agent. A database backend is not built.

**Phase 4, orchestration.** The namesake, started. `Agent::into_tool` lets one agent call another, with the inner run's tokens counted in the outer one. A guard can pause a run with `Decision::Ask`, and `Conversation::resume` continues it later. A `Team` lets agents hand a conversation to each other. A `Budget` in the context caps the tokens of a whole request, helpers and team members included, a `Cost` totals and caps its dollars at the prices you give, and a `Cancel` in the context stops all of them at once. Chains, fan-out and shared state need no new types: plain `async` Rust and one shared `Context` cover them, as the [workflows guide](https://rizukirr.github.io/freyja-web/docs/guides/workflows) shows.

**Phase 5, observability and release.** Started. `freyja::testing::ScriptedModel` answers from a script, so an agent is tested without network access. `freyja::Tracing`, behind the `tracing` feature, reports every model call and tool call as a `tracing` event. `Agent::token_budget` ends a run once it has used a given number of tokens. Each run is a `run` span, so its events nest under it. `freyja::testing::Recorder` saves a real run, and `ScriptedModel::replay` plays it back in tests. `Cost` totals and caps a request's spend in dollars at the prices you give.

Out of scope: prompt-template DSLs, a built-in vector database, a web UI or server, and fine-tuning orchestration. Freyja is a library, not a platform.

Also out of scope: **automatic retries**. Backing off means sleeping, and Freyja exposes `async fn` without spawning so the caller picks the runtime; retrying internally would take that choice away to save ten lines. `Error::is_retryable()` and `retry_after()` make the decision cheap instead, and compose with `backon` or `tower::retry`. See [Errors](https://rizukirr.github.io/freyja-web/docs/reference/errors#retries).

## Development

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

Rust edition 2024, minimum toolchain 1.88, verified in CI. `tokio` and `dotenvy` are dev-dependencies used only by the examples, so a consumer does not inherit them.

Contributions: [Architecture](https://rizukirr.github.io/freyja-web/docs/internals/architecture) explains the layout, [Capability model](https://rizukirr.github.io/freyja-web/docs/internals/capability-model) explains what Freyja is allowed to refuse and why that is almost nothing, [Adding a dialect](https://rizukirr.github.io/freyja-web/docs/internals/adding-a-dialect) covers new wire formats, and reaching a new vendor usually needs no code at all, see [Custom providers](https://rizukirr.github.io/freyja-web/docs/providers/custom).

## License

MIT. See [LICENSE](LICENSE).
