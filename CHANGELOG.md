# Changelog

Notable changes per release. Freyja is pre-1.0, so a minor version may break.

## 0.15.0 - 2026-12-30

An agent can now use [Agent Skills](https://agentskills.io) from folders you name: `.skill("skills/refunds")?`. Nothing breaks.

### Added

- `Agent::skill` and `Agent::skills` add [Agent Skills](https://agentskills.io) from folders you name: `.skill("skills/refunds")?`. The model sees each name and description, and reads the rest through one tool, `read_skill`. Nothing is searched for or run. Read a skill before you add it, because Freyja cannot tell whether its instructions are safe. A skill the model has read is never cut by a tool output limit, and stays in the prompt when a window or a summary drops the message that loaded it.

### Changed

- Anthropic requests mark the end of the system prompt for caching as well as the end of the request, so the system prompt and the tools are still read from the cache after a window drops older messages. With `prompt_cache` on, `system` is sent as a list of one text block. `prompt_cache(false)` still sends plain text and no marks.

## 0.14.0 - 2026-12-24

Several `#[tool]` functions can now be added in one call: `.tools([read, write, execute])`.

### Added

- `FnTool`, the one type every `#[tool]` function now has, which is what lets them share an array. How a tool is written does not change.

### Changed

- **Breaking: `Agent::tools` and `McpServer::tools` accept anything that turns into an `Arc<dyn Tool>`.** Lists of `Arc<dyn Tool>`, such as `mcp.tools().await?`, work as before. A call that relied on the signature to name the item type, such as `.tools([])` or `.tools(iter.collect::<Vec<_>>())` over untyped `Arc::new(tool)` values, now has to name it: `Vec<Arc<dyn Tool>>`.

## 0.13.0 - 2026-12-22

A `#[tool]` function's description now comes from its `///` doc comment. This breaks every tool that used `description = "..."`. The migration below is a one-line move per tool.

### Changed

- **Breaking: a `#[tool]`'s description is its `///` doc comment.** The `description = "..."` attribute is gone, and `strict = true` is the only option left. A doc comment over several lines becomes one description, its lines joined by a space and its paragraphs by a blank line. A tool with no doc comment does not compile, and neither does the old attribute. Both errors say what to write instead.

### Migrating

```rust
// before
#[tool(description = "Adds two numbers", strict = true)]
fn add(a: i64, b: i64) -> i64 { a + b }

// after
/// Adds two numbers
#[tool(strict = true)]
fn add(a: i64, b: i64) -> i64 { a + b }
```

## 0.12.0 - 2026-12-22

freyja-mcp can now serve freyja tools as an MCP server, so the same `#[tool]` functions work in an agent and in Claude Code or any other MCP client. Nothing breaks.

### Added

- `Mcp::server(name, version)` in freyja-mcp serves freyja tools, such as `#[tool]` functions, to any MCP client over stdio. Add tools with `.tool` or `.tools`, shared state with `.context`, then call `.serve_stdio()`, or `.serve(transport)` for any rmcp transport. A new `server` feature, on by default, carries it. See `mcp/examples/mcp_server.rs`.

## 0.11.0 - 2026-12-21

A client is created through `Client` alone, with the key and every setting chained on it. This release breaks client setup code, and the table under Migrating maps each old call to its new form.

### Changed

- **Breaking: a client is created through `Client` alone.** `Client::new(dialect, url)` makes a client for any endpoint with no key, and `Client::from_preset(Preset::X)` makes one for OpenAI, Anthropic or Gemini and reads the preset's usual variable once, when it is built. A preset client with no key fails its first request with `Error::MissingApiKey` naming the variable, so `from_preset` returns a `Client` and not a `Result`.
- `Client` gains chainable methods: `api_key` sets or overrides the key from any source, `label` names the client, and `default_model`, `auth`, `header`, `secret_header`, `path`, `query`, `secret_query`, `body`, `prompt_cache`, `token_limit_field` and `http_client` change the rest. Each takes `self` and returns `Self`.
- `EndpointPreset` is now `Preset`.
- Renamed `Preset::OpenAi` to `Preset::OpenAI`, `Dialect::OpenAiResponses` to `Dialect::OpenAI` and `Dialect::OpenAiChat` to `Dialect::OpenAIChat`.

### Removed

- `Client::from_env`, `Client::custom`, `Client::without_key` and `Client::with_http_client`.
- `EndpointConfig` can no longer be built directly. Its constructor and builder methods are crate-private, and its fields stay public and readable through `Client::config`.

### Migrating

| Old | New |
|---|---|
| `Client::from_env(EndpointPreset::X)?` | `Client::from_preset(Preset::X)` |
| `Client::new(EndpointPreset::X, key)` | `Client::from_preset(Preset::X).api_key(key)` |
| `Client::from_env(EndpointPreset::X.config().default_model(m))?` | `Client::from_preset(Preset::X).default_model(m)` |
| `Client::custom(d, name, url, key)` | `Client::new(d, url).api_key(key).label(name)` |
| `Client::new(EndpointConfig::new(d, name, url).opt(..), key)` | `Client::new(d, url).api_key(key).label(name).opt(..)` |
| `Client::from_env(EndpointConfig::new(d, name, url).api_key_env("V"))?` | `Client::new(d, url).api_key(std::env::var("V")?).label(name)` |
| `Client::without_key(config)` | `Client::new(d, url)` plus the same methods |
| `Client::with_http_client(config, key, http)` | `Client::new(d, url).api_key(key)....http_client(http)` |
| `EndpointPreset::X.config().field` | `Client::from_preset(Preset::X).config().field` |
| `EndpointPreset::X.api_key_env()` / `.dialect()` | `Preset::X.api_key_env()` / `.dialect()` |

## 0.10.0 - 2026-12-20

Long-running agents: a run saves each step as it finishes and can continue after a failure, large and old tool output is shortened, older steps are summarized before the context fills up, and a running agent takes messages. Two behaviors changed, described below.

### Added

- `Conversation::resume` continues any unfinished run from its last saved step, not only one with tool calls waiting: a run whose model call failed, whose process died, or that stopped at its turn limit or budget. Finished tools are not run again.
- `Conversation::unfinished` says whether there is a run to continue, for a program that restarts over the same storage.
- `Agent::tool_output_limit` sends the model at most so many bytes of each tool output, as its start and its end around a note saying how much is missing. `Agent::old_tool_output_limit` does the same for output older than the newest few turns that ran tools. Both apply to every request of a run, both are off unless set, and storage keeps the whole output.
- `Agent::summarize_at` summarizes the older steps of a run when its next request would reach a number of tokens, so a long run stays within the model's context. The latest user message and the newest steps are sent as they are, each summary builds on the one before, and its cost counts against the run's budgets. Storage keeps every step, and a later send or `Conversation::resume` reuses the summary.
- `Conversation::inbox` returns an `Inbox`, a handle for talking to a conversation while it runs. `Inbox::send` gives the agent a message with its next model call, `Inbox::follow_up` queues one for when it would stop with an answer, and `Inbox::take` takes back what was not delivered.
- A `#[tool]` function keeps its visibility, so a `pub fn` can be used as a tool from another module or crate.
- `AgentEvent::ToolStart` tells a streaming caller that a tool is about to run, with its id, name and arguments.

### Changed

- A run saves each step to storage as it finishes: each model reply before its tools run, and each turn's tool results before the next model call. A run that fails after its first model call, or whose process dies, used to store nothing and now keeps every finished step. Sending the same message again after such a failure repeats it. Continue with `Conversation::resume` instead.
- `AgentEvent::ToolResult` arrives as soon as its tool finishes, not once every tool of the turn has. Events of one turn come in the order the tools finish, and their `id` says which call each belongs to. What the model sees and what is stored keep the order requested.

### Fixed

- A Gemini error sent inside a stream, as when the model is overloaded, is now `Error::Stream`. It used to come back as an empty answer with `StopReason::Incomplete`, which was also stored, so `Conversation::resume` found nothing to continue.
- On every provider, a successful streaming reply with no events in it, such as a plain JSON error body, is now `Error::Stream` quoting the start of the body, instead of an empty answer.

## 0.9.4 - 2026-12-18

OpenTelemetry: with the `tracing` feature, a run exports as an agent span with a span per model call and per tool call, following the GenAI semantic conventions.

### Added

- With the `tracing` feature, each model call runs in a `chat` span and each tool call in an `execute_tool` span, under the run's span. The spans follow OpenTelemetry's semantic conventions for generative AI, so with `tracing-opentelemetry` a backend shows a run as a tree named `invoke_agent`, `chat {model}` and `execute_tool {tool}`, with `gen_ai.*` attributes for the provider, the models, the token usage and the tool. A failed call sets the span's status to error and `error.type`. Message text and tool arguments are never put on a span.

### Changed

- The run span records `turns` and its token counts as `i64`, so `tracing-opentelemetry` exports them as numbers instead of strings.

## 0.9.3 - 2026-12-18

Examples for a local model and for a PDF, a case-insensitive eval check, and an `agent` keyword so the crate shows up in agent searches.

### Added

- `freyja::testing::contains_ignore_case`, an eval check that passes when the answer contains a text in any case, so "Declined" passes a check for "declined".
- `examples/local.rs` runs an agent with a tool on a model on your own machine, with no API key. It uses Ollama by default, and `LOCAL_BASE_URL` and `LOCAL_MODEL` point it at another OpenAI-compatible server.
- `examples/ask_pdf.rs` holds a conversation about one PDF, as in the "Chat with a PDF" recipe.

### Changed

- The crate keyword `gemini` is now `agent`.

## 0.9.2 - 2026-12-17

Evals: score an agent's answers over a fixed set of questions, and see whether a change made it better.

### Added

- `freyja::testing::Eval` asks an agent a fixed set of questions and scores the answers, to measure whether a prompt, tool or model change helped. Each case takes a check: `contains`, `called`, or any function of a `Trial`, which holds the `Run` and the tool calls the model asked for. `repeat` asks each question several times, `concurrency` sets how many run at once, and `context` takes a `Cost` or a `Budget`. Printing the `EvalReport` shows the score and the answers that failed.

## 0.9.1 - 2026-12-17

Benchmarks for vector search, and crates.io pages that link to the docs site.

### Added

- Benchmarks for search: `cargo bench --bench retrieval` measures the in-memory store, plain and quantized, over 50,000 texts, and `cargo bench -p freyja-sqlx --features sqlite --bench sqlite` measures the SQLite store. Both report time per search, and the first also reports the memory the store holds.

### Changed

- Every crate sets `homepage` to the docs site, and the `freyja` description reads "Freyja is an open-source Rust library for LLM calls and AI agents".

## 0.9.0 - 2026-12-16

Hybrid search: an `Index` searches by meaning and by words together, so an exact code or name that meaning misses is still found.

### Added

- `Index::search_hybrid` and `Index::search_hybrid_filtered` run a search by meaning and a search by words, the second while the query is embedded, and merge them by reciprocal rank fusion. `IndexTool::hybrid` gives an agent the same search.
- `VectorStore::search_text`, a keyword search with an optional filter. Its default refuses, so a store of your own keeps compiling. `freyja::testing::keyword_search_conformance` checks an implementation, and `freyja::keywords` splits text into the words it matches.
- `InMemoryVectors` ranks words by BM25, over a word index built by the first keyword search and kept up to date after. Over 50,000 texts a search takes under 2 ms.
- `SqliteVectorStore` searches words through an FTS5 index. `migrate` creates it, fills it from the texts already stored, and keeps it in sync with triggers.
- `PgVectorStore` searches words through a GIN index on a stored `tsvector` column in the `simple` configuration. `migrate` adds the column, which rewrites an existing table once.

## 0.8.1 - 2026-12-16

Faster vector search and a smaller in-memory store, and `InMemoryVectors::quantized` for a store a third the size.

### Added

- `InMemoryVectors::quantized()`, a store that keeps each vector as 8-bit integers. 50,000 chunks of 384 numbers take 33 MiB instead of 88 MiB, and a score is within about 0.01 of the exact cosine similarity.

### Changed

- `InMemoryVectors` search copies the text and metadata of only the `k` hits it returns, and selects them without sorting every score. A search over 50,000 vectors of 384 numbers went from 314 ms to about 20 ms, and its peak memory from 44 MB to 1 MB.
- `InMemoryVectors` holds metadata as a list of its top-level keys instead of a JSON map, and trims each text and vector to its length. 50,000 chunks of 384 numbers went from 114 MiB to 88 MiB, against 81 MiB of text, metadata and vectors, with search no slower.
- `cosine_similarity` keeps eight running sums, so the compiler can use vector instructions.
- `SqliteVectorStore` search reads only ids and vectors while it scans, plus metadata when a filter needs it, and reads the text of the `k` hits once the scan is done. A search over 20,000 vectors went from 543 ms to about 130 ms.

## 0.8.0 - 2026-12-16

Typed answers: an agent or a request asks for a Rust type, derived with `ResponseFormat::of`, and reads it back with `Run::parse` or `generate_as`. A minor version, because a Responses API function call now reports `RequiresAction` instead of `Completed`.

### Added

- `ResponseFormat::of::<T>()` derives a strict JSON schema from a type that derives `schemars::JsonSchema`, so a typed answer no longer needs a schema written by hand. Doc comments become descriptions the model reads.
- `Agent::response_format`, which constrains every answer of an agent, and `Run::parse::<T>()`, which reads the final answer back as `T` and fails with `Error::OutputMismatch` like `Client::generate_as`.

### Fixed

- On OpenAI's Responses API, a response that asks for a function call now has status `RequiresAction`, streamed or not, as on every other dialect. The API reports it as `completed`, and Freyja passed that through as `Completed`.
- On Anthropic, a response schema or a strict tool's schema no longer fails for keywords its structured outputs reject, such as the `minimum: 0` and `format: "uint32"` a derived schema puts on a `u32`. Each is taken out and added to the field's description, as Anthropic's SDKs do.

## 0.7.7 - 2026-12-16

SQLite vectors: an index can persist in a SQLite file, with no server and no extension.

### Added

- `freyja_sqlx::SqliteVectorStore`, with the `sqlite` feature, keeps an index's vectors in a SQLite database, so search needs no server and no extension. It implements `search`, `search_filtered` and `delete`, and scans the whole collection on each search, which suits up to tens of thousands of texts.

## 0.7.6 - 2026-12-08

A security update: `serde_json` 1.0.157 or later, for two advisories against earlier versions.

### Security

- `freyja`, `freyja-sqlx` and `freyja-mcp` now need `serde_json` 1.0.157 or later, which fixes RUSTSEC-2026-0649 and RUSTSEC-2026-0650.

## 0.7.5 - 2026-12-04

Filtered search: an index or an agent's search tool can stay inside the texts that belong to one user, source or project.

### Added

- `VectorStore::search_filtered` and `Index::search_filtered`, which search only the texts whose metadata matches a filter such as `{"user": "ana"}`, matched the way `delete` matches. `InMemoryVectors` and `PgVectorStore` implement it. A custom store that does not returns an error, so it keeps compiling.
- `IndexTool::filter`, so the search tool an agent calls stays inside the matching texts. The model cannot see or change the filter.

### Changed

- A filter that is not an object with at least one key now fails with "a filter is an object with at least one key", from `delete` and `search_filtered` alike.

## 0.7.4 - 2026-12-03

Long-term memory: facts kept in an index reach every request, and can be deleted by metadata.

### Added

- `VectorStore::delete` and `Index::delete`, which delete every text whose metadata matches a filter such as `{"source": "a.md"}` and return how many they deleted. `InMemoryVectors` and `PgVectorStore` implement it. A custom store that does not returns an error, so it keeps compiling.
- `Recall::new(model, index)`, a `Model` that searches an index with the newest user message and adds the nearest facts to that message, marked as data rather than instructions. `top` and `min_score` choose how many are kept. Build one per user, customer or project for memory that lasts across conversations.

## 0.7.3 - 2026-12-03

A backup model when the first is down, and batches at half price on OpenAI and Anthropic.

### Added

- `Fallback::new(primary, backup)`, a `Model` that sends a call to `backup` when `primary` fails with a rate limit, a server error, a dropped connection, an unreachable endpoint or a spent quota. Other errors, such as a bad request, are returned from `primary`. Wrap each side in `Retry` to give the primary its tries first, and nest a `Fallback` for a chain of three. Since the same request goes to both, each client names its own model with `default_model`.
- Batches on OpenAI and Anthropic, answered within 24 hours at half price: `Client::submit_batch` sends `BatchRequest`s, `Client::batch` reports a `Batch` with its `BatchStatus` and `BatchCounts`, `Client::batch_results` returns a `BatchResult` per request with an outcome of `Succeeded`, `Failed`, `Cancelled` or `Expired`, and `Client::cancel_batch` stops one. Gemini returns `UnsupportedCapability`, since its batches take a format the Interactions API dialect does not speak.

## 0.7.2 - 2026-12-03

`JsonlStorage::open(path)?` compiles in a function returning `Box<dyn Error>` or `anyhow::Error`.

### Changed

- `JsonlStorage::open` returns a `std::io::Error`, with `InvalidData` for a corrupt line or a newer file format. Its `Box<dyn Error + Send + Sync>` could not pass through `?` in a function returning `Box<dyn Error>` or `freyja::Error`, so the usual `JsonlStorage::open(path)?` did not compile in most code. Code that names the old error type, or returns `freyja::Error` from the same function, needs its error type changed.

## 0.7.1 - 2026-12-03

The model can read files and listen to audio, Anthropic caches prompts so a conversation pays about a tenth for its history, and `Retry` repeats a failed call without repeating the run. Nothing breaks code written for 0.7.0.

### Added

- `InputContent::FileUrl` sends a file the model reads, such as a PDF, by data URI or by link, on OpenAI, OpenAI Chat Completions, Anthropic and Gemini. `InputContent::file(bytes, media_type)` makes one from bytes.
- `InputContent::image(bytes, media_type)` makes an image part from bytes.
- `InputContent::AudioUrl` sends a recording the model listens to, on Gemini and on OpenAI Chat Completions with an audio model. `InputContent::audio(bytes, media_type)` makes one from bytes. Anthropic has no audio input and refuses it as `audio input`.
- A file on a turn the provider refuses is `UnsupportedCapability` with `files outside user messages`, and a link on OpenAI Chat Completions is `UnsupportedCapability` with `files given as links`.
- Anthropic requests ask for prompt caching with a top-level `cache_control`, so each turn reads the transcript the last one wrote at a tenth of the input price. `EndpointConfig::prompt_cache(false)` turns it off. OpenAI and Gemini cache on their own.
- `Usage::cached_input_tokens` and `Usage::cache_write_tokens` report the cached part of the input on all four dialects, and `Usage::cached(read, written)` sets them. `Usage` implements `+=`.
- `Retry` wraps a model and tries a failed call again when the error is retryable, waiting what the endpoint asks or one, two, then four seconds. Only the failed call is repeated, so a tool that already ran in the run does not run again, as it does when the whole run is retried. The caller passes its runtime's sleep.
- `Cost` prices cache reads at a tenth of the input price and writes at a quarter more, and `Cost::cache_rates(read, write)` changes both.

### Changed

- `Agent` allows ten model calls per run by default, up from five. A task that looks five things up spent all five on tool calls and ended `MaxTurns` with an empty answer.

### Fixed

- `HeuristicCounter` counts an image or a file as 1,600 tokens and audio as about 32 tokens a second, instead of by the length of its data URI. A 1 MB PDF counted as about 330,000 tokens, so `Window::tokens` dropped it, and the history before it, on the next turn.
- A media type with parameters, such as `text/plain; charset=utf-8`, now maps like the bare type: a plain text file reaches Anthropic as text, and OpenAI gets the right file name and audio format.

## 0.7.0 - 2026-12-02

Retrieval, databases and MCP arrive, testing needs no spend, and `ask`, `send` and `resume` take their options as builder methods. This release breaks code written for 0.6. See Migrating from 0.6 below.

### Migrating from 0.6

| 0.6 | 0.7 |
|---|---|
| `agent.ask_with(m, &cx)` | `agent.ask(m).context(&cx)` |
| `chat.send_with(m, &cx)` | `chat.send(m).context(&cx)` |
| `chat.send_streaming(m, f)` | `chat.send(m).stream(f)` |
| `chat.send_streaming_with(m, &cx, f)` | `chat.send(m).context(&cx).stream(f)` |
| `chat.resume_with(&cx, d)` | `chat.resume(d).context(&cx)` |
| `chat.resume_streaming(d, f)` | `chat.resume(d).stream(f)` |
| `chat.resume_streaming_with(&cx, d, f)` | `chat.resume(d).context(&cx).stream(f)` |
| `message.content.push(part)` | Collect new parts: `message.content = parts.into()`, since `content` is an `Arc<[InputContent]>` |
| A struct literal for `Message`, `ToolDefinition` or `EndpointConfig` | `Message::new`, `ToolDefinition::new`, `EndpointConfig::new` |
| A `match` on `Dialect`, `EndpointPreset`, `ToolError` or `Flow` | Add a `_` arm |
| `freyja::BODY_IN_MESSAGE`, `freyja::MAX_RETRY_AFTER` | `freyja::error::BODY_IN_MESSAGE`, `freyja::error::MAX_RETRY_AFTER` |

The builders are futures, so `agent.ask(m)` still works in `join!`, `select!` and `try_join_all`. Recordings saved by 0.6 still replay.

### Changed

- **Breaking: `ask`, `send` and `resume` take a context and a stream callback as builder methods.** `agent.ask(m).context(&cx)`, `chat.send(m).stream(on_event)` and `chat.resume(decide).context(&cx).stream(on_event)` replace `ask_with`, `send_with`, `send_streaming`, `send_streaming_with`, `resume_with`, `resume_streaming` and `resume_streaming_with`. The builders, `Asking`, `Sending` and `Resuming`, are futures, so they await, join and select like before, and `ask` can now stream too.
- **Breaking: `BODY_IN_MESSAGE` and `MAX_RETRY_AFTER` live only in `freyja::error`.** They are no longer re-exported at the crate root.
- **Breaking: seven more public types are `#[non_exhaustive]`.** `Dialect`, `EndpointPreset`, `ToolError`, `Flow`, `Message`, `ToolDefinition` and `EndpointConfig` can now gain a variant or field without a breaking release. A `match` on one of the enums outside freyja needs a `_` arm, and `Message`, `ToolDefinition` and `EndpointConfig` are built with their constructors instead of struct literals.
- **Recordings are version 2.** `Recorder` keeps the model and tool names of each call next to its response, and `ScriptedModel::replay` fails a call that asks for a different model or offers different tools, saying what changed. Version 1 files still replay, without the check.
- **Breaking: `Message.content` is an `Arc<[InputContent]>`, not a `Vec<InputContent>`.** Cloning a message now copies a pointer instead of every string in it. A conversation clones its transcript on every send, once to load it from storage and once more through a `Memory`, so a long conversation allocated its whole history again per request. Measured on a 300-turn chat against a local server, bytes allocated per request fell 60%, allocations 61%, peak memory 24% and CPU 13%. To migrate, add `.into()` where a `Vec` is assigned to `content`, since `Message::new` still takes one, and replace `content.push` or `content.retain` with collecting new parts. JSONL files and serialized messages are unchanged.
- Request bodies are serialized into a buffer sized from the transcript, so a large body is allocated once instead of regrown by doubling. No API change.

### Added

- **`testing::Cassette`, record once and replay after.** It replays a recording when the file exists and records one when it does not, so only a test's first run calls the provider. With `CI` set, a missing recording is an error instead of a paid call.
- **`testing::HashEmbedder`, retrieval tests with no embedding model.** It hashes words into vectors, so texts sharing words score close, and the same text gets the same vector on every machine.
- **`ScriptedModel::error` and `ScriptedModel::usage`.** A script can fail a call, to test how a caller handles a rate limit, and give a response token usage, to test a `Budget` or `Cost`, without building a `GenerateResponse` by hand.
- **`Client::embed`, text into vectors.** An `EmbedRequest` names the model and the inputs, and `dimensions` asks for shorter vectors. OpenAI's dialects post to `/embeddings`, the format OpenAI-compatible servers share, and Gemini posts to `batchEmbedContents`. Anthropic has no embeddings API, so an Anthropic endpoint returns `Error::UnsupportedCapability` before anything is sent. `cosine_similarity` compares two vectors.
- **`Index`, search by meaning.** `Index::new(embedder, model)` embeds texts with `add` and returns the closest ones to a query with `search`, closest first. `insert` and `search_vector` work with vectors made earlier, and every method that reaches the store is async. `Index::into_tool` offers the search to an agent, and the tokens spent embedding each query count in the run's usage and are charged to a `Budget` or `Cost` in the context. It keeps its vectors in a `VectorStore`, in memory by default.
- **`Embedder`, the trait `Client` implements for embeddings**, so an `Index` can run on a test double or a local model. `Embeddings::new` builds its answer, and `Hit::new` builds a result for a search of your own, such as one over a vector database.
- **`freyja-sqlx`, conversations in Postgres, MySQL or SQLite.** A new crate in the workspace, so the core compiles no database driver. `PgStorage`, `MySqlStorage` and `SqliteStorage` take a pool and a conversation id, and store any number of conversations in two shared tables, `freyja_messages` and `freyja_state`, which `migrate` creates if they are missing. A turn is written in one transaction, and `migrate` is safe to run from several processes starting at once. Enable the `postgres`, `mysql` or `sqlite` feature, and pick the runtime with your own sqlx 0.9 dependency. MySQL and MariaDB both work, and the `mysql` feature leaves out sqlx's `mysql-rsa`, which carries an unfixed advisory. It needs Rust 1.94, because sqlx 0.9 does, and freyja itself stays at 1.88.
- **`VectorStore`, where an `Index` keeps its vectors.** `Index::new` keeps them in memory in an `InMemoryVectors`, and `Index::with_store` takes any store, starting from what it already holds, so a later process searches without embedding again. `freyja::testing::vector_store_conformance` checks a store.
- **`PgVectorStore` in `freyja-sqlx`, behind a `pgvector` feature.** It keeps an index's vectors in Postgres with pgvector 0.8 or later, in one `freyja_vectors` table shared by named collections, and searches through an HNSW index by cosine distance, so its scores match the in-memory store's. `migrate` takes the embedding size and refuses a table made for another one. No pgvector crate is needed.
- **Metadata on indexed texts.** A `Document` is a text and a JSON `metadata` value, such as its source file, and `Index::add` takes `Document`s as well as plain strings. Every `Hit` returns its metadata, `IndexTool` shows it to the model so an answer can cite a source, and `InMemoryVectors` and `PgVectorStore` keep it, the latter in a `JSONB` column. `VectorStore::insert` takes `(Document, Vec<f32>)` pairs, and `vector_store_conformance` checks that metadata comes back unchanged.
- **`freyja-mcp`, the tools of any MCP server.** A new crate in the workspace, built on rmcp, the official MCP SDK. `Mcp::spawn` starts a local server over stdio, `Mcp::connect(url)` reaches a remote one over Streamable HTTP, with `bearer` for a token, and `tools()` returns the server's tools ready for `Agent::tools`. A failed call reaches the model as text it can recover from, and `prefix` keeps two servers' tool names apart. It needs tokio, unlike freyja itself.

### Removed

- The `examples` folder. The guides at rizukirr.github.io/freyja-web cover every pattern it showed. `dotenvy` is no longer a dev-dependency.

## 0.6.3 - 2026-12-01

One signal can now stop a whole request, `ask` takes a context, and a request's spend can be totalled and capped in dollars. Nothing written for 0.6.2 breaks.

### Added

- **`Cancel`, one stop signal for a whole request.** Insert it into the run's `Context` and call `cancel(reason)` from anywhere, such as a stop button or a timeout. The agent, its `into_tool` helpers and `Team` members all see it. A model call in progress is dropped at once, a tool call not yet started answers `stopped: <reason>` without running, and a tool already running finishes. The run returns `StopReason::Stopped(reason)` with the usage counted so far, and a conversation saves a consistent history.
- **`Agent::ask_with`, `ask` with a `Context`.** One call with no history that still carries a shared `Budget`, a `Cancel` or request state, so steps of a chain or fan-out borrow one context.
- **`Cost`, what a request spends in dollars.** Give it a default price per million tokens and overrides per model, matched by the longest prefix of the model id a response reports, so dated snapshots are priced too. Inserted into the `Context`, it totals every model call in the request, helpers and team members included, and with a `limit` a run stops with `StopReason::OverBudget` before its next call once the limit is reached. Cached input counts at full price, so the total errs high.

## 0.6.2 - 2026-11-30

One token budget can now cap a whole request, helpers and team members included. Nothing written for 0.6.1 breaks.

### Added

- **`Budget`, one token budget for a whole request.** Insert it into the run's `Context`, and the agent, its `into_tool` helpers, `Team` members and resumed runs all charge it. A run stops with `StopReason::OverBudget` before its next model call once it is spent, so calls already in progress can pass it but no new one starts. Kept across requests, it is a running cap per user. A per-agent `token_budget` still applies.

## 0.6.1 - 2026-11-30

Agents can now hand a conversation to each other. Nothing written for 0.6.0 breaks.

### Added

- **`Team`, so agents can hand a conversation to each other.** Each member gets a `transfer_to_<name>` tool for every other member. When it is called, the named agent continues the same `send` on the full history under its own prompt and tools, and later messages go to it, even after a restart. `Run::agent` names the agent that answered, streaming reports `AgentEvent::Handoff`, and more than three handoffs in one send stop with `StopReason::HandedOff`.

## 0.6.0 - 2026-11-29

A run can now pause for a person to approve a tool and resume later. This release also makes three API changes at once, so code written for 0.5 needs updating in the places below.

Upgrading from 0.5:

- `Decision` has `Ask` and is `#[non_exhaustive]`, so a match on it needs a trailing `_` arm.
- The guard takes `&ToolCall` instead of a name and arguments, so it reads `call.name` and `call.arguments`.
- `Hook::before_tool` and `Hook::after_tool` take `&ToolCall` instead of a name and arguments.
- `Run`, `Usage`, `GenerateRequest`, `GenerateResponse`, `InputContent`, `OutputContent`, `ResponseStatus` and `ReasoningEffort` are `#[non_exhaustive]`, so they can grow without another break. A match on one of the enums needs a trailing `_` arm. Build the structs with `GenerateRequest::new` and its builders, `GenerateResponse::new` and `Usage::new` instead of struct literals.
- `#[tool]` sends a returned string as text, not as JSON.

### Added

- **A run can pause for approval and resume later.** A guard that answers `Decision::Ask` stops the run with the new `StopReason::Paused` before any tool of that turn runs. `Conversation::pending` lists the waiting calls, and `resume`, `resume_with`, `resume_streaming` and `resume_streaming_with` run or deny them and carry on, even after a restart with a persistent storage. Results are saved before the model is called again.

## 0.5.3 - 2026-11-29

An agent can now use another agent as a tool, and the inner run's tokens count in the outer one. Nothing written for 0.5.2 breaks.

### Added

- **`Agent::into_tool`, which lets one agent call another.** The calling model passes a `task`, the inner agent runs it with no history, and its answer is the tool result. The inner run's tokens count in the outer run's usage and token budget. `Tool` gains `call_metered`, with a default, so a tool of your own that calls a model can report its tokens too. A wrapper around another tool should forward it.

## 0.5.2 - 2026-11-29

Record a real run once and replay it in tests. The documentation moves to https://rizukirr.github.io/freyja-web/, and the crate docs and examples lead with `Agent`. Nothing written for 0.5.1 breaks.

### Added

- **`freyja::testing::Recorder` saves a real run, and `ScriptedModel::replay` plays it back.** A test runs on answers a real model gave, with no network and no key. The file is JSON Lines with a version header, and `GenerateResponse`, `ResponseStatus`, `OutputContent` and `Usage` now implement `Serialize` and `Deserialize`.

### Changed

- **The documentation lives in its own repository and website.** The `docs/` directory is gone from this repository and from the published crate, and the README links point to https://rizukirr.github.io/freyja-web/docs/.
- **Crate docs and examples lead with `Agent`.** `client.generate` and the other low-level `Client` calls appear only in the examples that are about them, each saying so, and on the website's "Calling the model directly" page. No API changed.

## 0.5.1 - 2026-11-28

`#[tool]` now compiles in a crate whose only dependency is freyja, which 0.5.0 broke for every crate without its own `serde` and `schemars`. The release also adds observability: the `Tracing` hook, a `run` span around each agent run, and a per-run token budget. Nothing written for 0.5.0 breaks.

### Added

- **`Tracing`, a hook that reports every model call and tool call as a `tracing` event, behind the `tracing` feature.** A model call reports `model`, `status`, `elapsed_ms` and the token counts, and a tool call reports `tool`, `elapsed_ms` and `output_bytes`. Content is off unless `with_content` is set, and the feature adds no crate because `tracing` is already in the tree.

- **`Agent::token_budget`, which ends a run once its model calls have used that many tokens.** The run stops with the new `StopReason::OverBudget` after the call that reached the budget, before any tool it requested runs. Each run starts from zero.

- **Each agent run is a `run` span under the `tracing` feature.** The `Tracing` hook's events nest under it, and the span records the stop reason, the turn count and the token counts when the run ends, or the error when it fails.

### Fixed

- **`#[tool]` compiles in a crate whose only dependency is freyja.** The serde and schemars derives it generates named `serde` and `schemars` directly, so a crate without those two dependencies failed with `can't find crate for serde`. They now go through freyja's re-exports, and a workspace crate with freyja as its only dependency checks this in CI.

## 0.5.0 - 2026-11-27

Freyja becomes something a crate outside it can extend. The model, what the model remembers, where a conversation is kept, and the code around each call are now traits with documented rules: `Model`, `Memory`, `Storage` with a state slot, and `Hook`. [Extending Freyja](https://rizukirr.github.io/freyja-web/docs/extending) lists what each must honour, and `freyja::testing` holds a storage conformance check and `ScriptedModel` to test against.

Code written for 0.4.0 breaks in three places:

- `InMemoryStorage` and `JsonlStorage` no longer window or summarize. Set the same behaviour on the agent with `Agent::memory(Window::last(n))`, or `Window::last(n).summarize(summarizer)`.
- `Client::from_env` returns `Result<Client, Error>` in place of `Option<Client>`, so `?` replaces the `Option` handling.
- `StopReason` is `#[non_exhaustive]` and no longer `Copy`, so a match needs a trailing `_` arm and a copy needs `.clone()`.

### Added

- **`Hook`, `Flow` and `Agent::hook`, code that runs around every model call and tool call.** `Hook` has `before_model`, `after_model`, `before_tool` and `after_tool`, each defaulting to `Flow::Continue`, and a method that returns `Flow::Stop(reason)` ends the run. `after_tool` also reports calls the guard refused.
- **`Agent::ask`, which answers one message with no history.** It runs the tool loop over a conversation on an empty `Vec` and keeps nothing, so a second call knows nothing of the first.
- **`Error::MissingApiKey`, which `Client::from_env` returns when it finds no key.** It carries the endpoint and the name of the variable that was unset or empty, or `None` when the endpoint names no variable.
- **`Memory`, a trait set with `Agent::memory` that decides what the model sees.** `Memory::recall` takes the whole stored conversation and returns what to send, and it works with any `Storage`. A memory keeps nothing in itself and uses `State`, so one value serves every conversation. `MemoryError` and `MemoryFuture` are its error and boxed future types.
- **`Window` and `Summarize`, the built-in memories.** `Window::last(n)` and `Window::tokens(budget, counter)` bound by turn group or by estimated token budget, and `Window::summarize(summarizer)` returns a `Summarize` that sends a summary of what the window drops.
- **`State`, a memory's handle on the conversation's state slot.** Reads fall back from an in-process cache to `Storage::state`, and writes go to both.
- **`Storage::state` and `Storage::set_state`, a state slot with defaults that keep nothing.** A backend that keeps state returns the latest value for a key and removes all of it in `clear`.
- **`Conversation::summary` and `Conversation::compact`.** `summary` returns the text of the summary last made. `compact().keep(n).await` summarizes the older part of the conversation now, and returns an error from a memory that does not summarize.
- **`Model` and `ModelFuture`, the trait an agent asks to answer a request.** `Client` implements it, and so do `Arc<T>` and `Box<T>` of any model. `stream` defaults to replaying `generate`, so a model that cannot stream still serves a streaming caller.
- **`EventStream::from_response`, which replays a finished response as a stream.** It is what the default `Model::stream` uses.
- **`freyja::testing::storage_conformance`, a check a backend crate runs from its own tests.** It covers order, `clear` on an empty conversation, and `clear` removing state.
- **`ScriptedModel`, a model that answers from a script, in `freyja::testing`.** `text`, `tool_call` and `respond` add the next response, `requests` returns every request received, and a call after the script runs out returns `Error::InvalidResponse`.

- **`window_by_tokens`, a token-budget window beside `window_by_groups`.** `TokenCounter` is a sync, per-message trait, `fn count(&self, message: &Message) -> usize`, with a blanket impl so a closure is a counter. `HeuristicCounter` estimates by byte length with no dependency, and undercounts code, JSON and CJK. `window_by_tokens` is the public function beside `window_by_groups`, and `Window::tokens(budget, counter)` applies it as a `Memory`.

  The budget covers only the history: the agent's system instruction, the tool schemas and the reply are excluded. It is a target rather than a cap on two counts, a pinned turn is always kept, and the newest group is kept even alone over budget.

- **`Summarizer`, so turns a window drops are summarized instead of lost.** `Summarizer::new(client)` owns its own `Client` and makes one request per summary, with optional `model`, `prompt` and `max_tokens`. It sends the dropped turns as one block of text under its own instruction, not as a replayed conversation, so no provider's rules on turn order apply, and it leaves reasoning parts out. A reply cut short or empty is an `Error::InvalidResponse`, never half a summary.

  `Window::last(n).summarize(summarizer)` sends the summary in place of the dropped turns, as one user message after the pinned turns. It is made at half the window, so one summary serves several turns, and rebuilt from the raw turns once the window needs to drop more than it covers. The backend still holds every raw turn. If the summarizing call fails, the plain window is sent.

- **`JsonlStorage`, a conversation kept in a file.** `JsonlStorage::open(path)` reads the transcript at `path`, creating the file if it is missing, and writes every append through to it, so a later process opening the same path continues the conversation. It holds an `InMemoryStorage`, so `messages` reads the whole transcript, and it adds no dependency.

  The file is JSON Lines: a version header, one line per turn, and each state value as a line of its own, so a reopened conversation does not summarize again. One append is one write, and a final line the process died inside is cut off at `open`. A file from a newer format, or a bad line anywhere but the tail, is an error. File access is blocking `std::fs`, and nothing locks the file against a second process. On Unix a file `open` creates has mode 0600, and an existing file keeps its mode.

- **`Conversation::send_streaming` and `send_streaming_with`, the tool loop with every request streamed.** A callback receives `AgentEvent::Model(StreamEvent)` for text, reasoning, refusals and complete tool calls as they arrive, and `AgentEvent::ToolResult` once a turn's tools have finished. It returns the same `Run` and stores the same turns `send` does. `examples/agent_streaming.rs` shows it.

- **A `cargo audit` workflow**, on pushes to `main`, pull requests, and weekly.

### Changed

- **`StopReason` gains `Stopped(String)`, is `#[non_exhaustive]`, and is no longer `Copy`.** A match on it needs a trailing `_` arm, and a copy needs `.clone()`.
- **`Client::from_env` returns `Result<Client, Error>` in place of `Option<Client>`.** A missing key is an `Error::MissingApiKey` that names the variable, so `?` works and the message says what to set.
- **`Agent::new` and `Summarizer::new` take any `impl Model`.** Existing calls that pass a `Client` compile unchanged.
- **`InMemoryStorage` and `JsonlStorage` are pure stores.** Their `window`, `window_by_tokens`, `summarize` and `summary` methods are removed in favour of `Agent::memory` with `Window` and `Summarize`, and `Conversation::summary` replaces `summary`. `JsonlStorage` writes a `state` record in place of its `summary` record.
- **An error response keeps only the first 64 KiB of its body.** It was read under the 64 MiB success cap and held whole inside the `Error`. `Error::body` returns the kept part.
- **A request body is sent with `Content-Type: application/json` unless an endpoint header names one**, the rule `RequestBuilder::json` followed, so an endpoint's own `Content-Type` replaces it rather than going out twice.
- **Less copying per request and per stream.** Request bodies borrow the transcript instead of cloning it, and serialize straight from the wire struct when there are no extra body fields. A valid UTF-8 response is no longer copied to become a `String`. The SSE buffer parses frames in place and drops consumed bytes once per chunk.

### Fixed

- **The future `Conversation::send` returns is now `Send`**, so it can be passed to `tokio::spawn`. A closure over borrowed tool calls lived across an await, and rustc could not prove it `Send`.

### Security

- **`url` is 2.5.9**, past RUSTSEC-2026-0592. Freyja does not call the affected `Url::origin`.

## 0.4.0 - 2026-09-01

One theme, found by auditing what an endpoint controls. Freyja bounded what a gateway it has never met can make it *hold*, in `MAX_BODY_BYTES`, `MAX_FRAME_BYTES` and `MAX_STREAM_BYTES`, and bounded nothing that gateway can make it *do*. It also withheld a credential in one rendering and printed it in another.

Nothing breaks at compile time: nothing was removed and no signature changed. Four behaviours change, and this is a minor bump rather than a patch so that none of them arrives unannounced on a `cargo update`:

- A redirect that crosses an origin now fails instead of succeeding.
- `EndpointConfig::url` prints `REDACTED` for a credential-shaped query value.
- `EndpointConfig::secret_headers` holds lowercased names.
- `Retry-After` is clamped to one day.

The first is the one to check before upgrading. If an endpoint of yours redirects to another host, that request now returns `Error::Api` carrying the 3xx status, and it was previously handing your API key to whatever answered.

### Added

- **`MAX_RETRY_AFTER`**, the ceiling `Error::retry_after` reports, exported beside `BODY_IN_MESSAGE` because the two are the same kind of thing: a limit a caller may want to read rather than rediscover. What it is for is under Security below.

- **`window_by_groups` is public.** The trimming rule `InMemoryStorage::window` uses, so a backend of your own can apply the same one inside its `load`. It cuts only on group boundaries, where a group is a message except that an assistant turn requesting tools and the results answering it are one, so a cut never separates a call from its answer.

  This unlocks nothing that was impossible: `Message`, `Role` and `InputContent` are all public with public fields, so a backend author could always write it. It is exported to save them forty lines and to keep one rule in one place. `split`, the decomposition underneath it, stays private, because its `Vec<&[Message]>` return type commits to a group being one contiguous run and that is an implementation choice rather than a promise worth freezing.

### Changed

- **The system instruction is prepended to the transcript and taken off again** rather than swapped for a copy carrying it. The copy was a deep clone of every message on every turn of every run. Nothing observable changes: the instruction still reaches the model on each turn and still never enters the caller's transcript.

### Fixed

- **`is_secret_header` matches a classified name whatever its case.** A header name is case-insensitive, and the set held one spelling, so a caller asking with another was told a credential was not one. `secret_header` now stores the lowercased name and `is_secret_header` lowercases what it is asked, while `extra_headers` keeps the spelling the caller wrote, since that is what goes on the wire. `secret_query` is deliberately unchanged: a query parameter name is case-sensitive, so `Sig` and `sig` really are two parameters. Anyone reading the public `secret_headers` field directly now sees lowercased names.

### Security

Two themes. The first three are one omission seen three times: Freyja bounded what an endpoint it has never met can make it *hold*, in `MAX_BODY_BYTES`, `MAX_FRAME_BYTES` and `MAX_STREAM_BYTES`, and bounded nothing that endpoint can make it *do*. They bound where the credential travels, how long the caller sleeps, and how many futures the model can start.

The last two are a credential Freyja withheld in one rendering and printed in another. Neither was a regression: the first shipped in 0.1.0 and was never right, and the second is a claim 0.3.0 made that the code had not met.

- **A redirect no longer carries the credential to another origin.** `reqwest` strips `Authorization`, `Cookie`, `Proxy-Authorization` and `WWW-Authenticate` when a redirect crosses an origin, and it cannot strip a header it has no way to recognize. `Auth::Header` puts the key in `x-api-key` or `x-goog-api-key`, so an endpoint answering `307` with a `Location` elsewhere was handed it. Measured against two local servers, the Anthropic key arrived at the second host and the call returned `Ok` to the caller, while the same test on `Auth::Bearer` did not. Freyja's own client now follows a redirect only when scheme, host and port all match, which is `reqwest`'s own definition of the boundary it strips at, so the hop refused and the hop stripped for are the same hop. A refused hop surfaces as `Error::Api` with the 3xx status rather than a 401 from a host nobody named. A client supplied through `Client::with_http_client` keeps `reqwest`'s default policy, which is now documented beside that constructor.

- **`Retry-After` is clamped to `MAX_RETRY_AFTER`, one day.** It is a number the endpoint hands the caller expecting them to sleep for it, and the pattern in the errors reference does exactly that, so `Retry-After: 99999999999` parked a task for three thousand years. A gateway that meant milliseconds and wrote seconds does the same without meaning to. Only the `delay-seconds` form is read, and the `HTTP-date` form RFC 9110 also allows still reads as `None`, which callers already handle as "use your own backoff".

- **One turn's tool calls run eight at a time.** They all ran at once, and how many a turn requests is the model's choice, so a tool holding a socket or a file handle turned that choice into pressure on the caller's process. Nothing is refused or reordered: calls past the limit wait for a slot and answer in the order they were requested.

- **The API key is marked sensitive under every auth style.** `bearer_auth` set the flag and `header` did not, so the guarantee held for `Auth::Bearer` and for neither of the two other ways a credential reaches a header. Two of the three shipped presets take their key through `Auth::Header`, so Anthropic and Gemini sent it unmarked while OpenAI did not. It now prints as `Sensitive` in any middleware that renders a `HeaderMap`, and HPACK sends it literal rather than indexing it into the dynamic table for the life of the connection. A value classified with `secret_header` is marked the same way. The code was unchanged since 0.1.0, so nothing regressed here, it was never right.

- **`EndpointConfig::url` withholds a credential-shaped query value.** A `secret_query` value was redacted in `Debug` and in transport errors and printed in full by `url()`, which is the one method documented as safe to print and the one people reach for to say where requests go. It now reads `REDACTED`, matching the predicate the other two renderings use, so a credential is hidden in all three or none. The URL a request reaches is unchanged. 0.3.0 shipped the claim that a classified value is withheld from everything Freyja prints, and this is that claim becoming true.

## 0.3.0 - 2026-08-31

Two themes. A conversation now lives behind a `Storage` backend rather than in a vector the caller threads through every call, and the transcript that reaches a provider is repaired rather than assumed well formed. Separately, an endpoint can describe a URL and a credential its dialect did not anticipate.

Pre-1.0, so this breaks. Update imports and error matching with this rename table:

| Before | After |
|---|---|
| `ProviderDialect` | `Dialect` |
| `ProviderConfig` | `EndpointConfig` |
| `ProviderType` | `EndpointPreset` |
| `ProviderError` | `Error` |
| error field `provider` | error field `endpoint` |
| `error.provider()` | `error.endpoint()` |
| `Agent::request(GenerateRequest::new().model(..))` | `Agent::model(..)`, and the same for `max_tokens`, `temperature`, `top_p`, `reasoning_effort`, `tool_choice`, `extra_for` |
| a system prompt on an `Agent` template | `Agent::system(..)` |
| `Agent::run`, `Agent::run_with` | `agent.conversation(&mut history).send(..)`, which extends the vector in place |
| `Agent::chat()` and `Chat::ask` | `agent.conversation(InMemoryStorage::new())` and `chat.send(..)` |
| `Memory`, `MemoryError`, `MemoryFuture` | `Filter`, `FilterError`, `FilterFuture` |
| `Agent::memory(impl Memory)` | a `Storage` implementation trims inside `Storage::load`, supplied to `agent.conversation(..)` |
| `Agent::filter(Window::groups(n))` | `agent.conversation(InMemoryStorage::new().window(n))` |
| `Filter`, `FilterError`, `FilterFuture`, `Window` | removed. A backend trims inside `Storage::load`, and may cut anywhere, because the repair pass drops both halves of a pair the cut separated |
| `Agent::memory(store)` then `agent.message(..)` | `agent.conversation(store)` then `chat.send(..)`, or `agent.conversation(InMemoryStorage::new())` for one held in this process |
| `Agent::messages(&mut history)` | `agent.conversation(&mut history).send(..)`. The vector is still extended in place |
| `InMemoryStorage::new().window(n)` | `agent.conversation(InMemoryStorage::new().window(n))` |
| `InMemoryStorage::all()` | `chat.storage()`, which is the `Vec<Message>` itself |
| `Arc<dyn Storage>` and `impl Storage for Arc<T>` | removed. A conversation owns its backend, so `Storage` takes `&mut self` and needs no interior mutability |
| `Agent::conversation()` | `agent.conversation(InMemoryStorage::new())`. The backend is always named, so nothing chooses one for you |
| `Agent::conversation_in(store)` | `agent.conversation(store)` |
| `Conversation::window(n)` | `InMemoryStorage::new().window(n)`. Windowing is a feature of the backend, and a backend of your own trims inside its own `load` |
| `split`, `window_by_groups` | removed from the public API. A backend may cut anywhere, because the repair pass drops both halves of a pair the cut separated |
| a `match` on `Auth` with no wildcard arm | add one. `Auth` is `#[non_exhaustive]` and has gained `Auth::Query(name)` for endpoints that take the key in the URL |

### Added

- **`Storage`** is where a conversation lives: `load`, `append` and `clear`, each returning a boxed future so the trait stays `dyn`-compatible. One value is one conversation. `InMemoryStorage` implements it for this process, and `InMemoryStorage::window(n)` keeps pinned turns and the most recent `n` turn groups, applied inside `load` so the stored transcript is never shortened. A backend of your own may cut anywhere, because the repair pass drops both halves of a pair a cut separated.

- **`Conversation`**, from `agent.conversation(storage)`. `send` takes anything that becomes a `Message`, including a bare `&str`, so `send("hi")` and `send(Message::new(..))` are one method. `Conversation::clear` empties the backend and leaves the conversation usable: the next `send` loads an empty transcript and continues with the same agent, backend and window. `Storage::clear` now documents that an implementation must succeed on an already-empty conversation, because `Conversation::clear` tells callers a retry is safe, and that sentence is only true of backends honouring it.

- **`Agent::system`**, plus `model`, `max_tokens`, `temperature`, `top_p`, `reasoning_effort`, `tool_choice` and `extra_for` directly on the agent.

- **`EndpointConfig::path` and `EndpointConfig::query`.** `path` replaces the path the dialect would append, for a deployment-scoped URL that resembles neither the dialect nor the vendor. `query` pins a parameter on every request, percent-encoded, with the joining done here so a URL never grows a second `?`.

- **`Auth::Query(name)`**, for an endpoint that takes its key in the URL. The key still comes from `api_key_env` or `Client::new`, and only the presentation changes. It is applied when the request is sent rather than when the URL is built, so `EndpointConfig::url` stays free of credentials and safe to print. A `query` entry of the same name is replaced.

- **`secret_header` and `secret_query`**, for a credential a gateway wants beside the key. Identical to `header` and `query` on the wire; the difference is that the value is withheld from `Debug` and from error messages whatever its name looks like. The classified names are readable as `secret_headers` and `secret_query`, and `is_secret_header` and `is_secret_query` answer the whole question, which is wider than either set because the name heuristic still applies underneath.

### Changed

- **`Storage`'s methods take `&mut self`.** A conversation owns its backend, so no interior mutability is required and the bound is `Send` rather than `Send + Sync`.

- **A header named by two layers goes on the wire once.** `reqwest`'s `header` appends rather than replaces, so a name written by both the dialect and the endpoint went out twice, and a server rejecting the request said nothing about which copy it read. Later wins among required and extra headers, and `auth` outranks both.

- **URLs are assembled through `reqwest::Url`** rather than concatenated, so a `base_url` carrying a query keeps it and the path lands before it rather than inside it. `Dialect::stream_query` returns a `(name, value)` pair instead of a preformatted `alt=sse`, which is why nothing in the crate formats a `?` any more.

- **`Auth` is `#[non_exhaustive]`.** A downstream `match` on it needs a wildcard arm.

- **`EndpointConfig`'s `Debug` withholds more.** Query parameter values are covered as well as headers, since `?key=<secret>` is how some endpoints take credentials, and headers and query parameters are asked separately, so classifying one name says nothing about the other.

- **`Error`'s `Display` and `Debug` trim the endpoint's response body** to `BODY_IN_MESSAGE` bytes, 2048, and say how much they dropped. Providers routinely quote the entire offending request back in a 400: one real OpenAI rejection turned `error.to_string()` into a single 7173 character log line, now 2098. `Debug` is capped too, since `tracing::error!(?error)` is at least as common as `"{error}"`, and it also trims `OutputMismatch`'s `text`, which is the model's whole answer.

  This bounds the size of what reaches your logs, not the content. A provider quoting your user's text back puts it well inside the cap.

  `Error` no longer derives `Debug`. The hand-written impl reproduces the derived shape, so this is only visible if you were matching on that output.

- **`Error::body`** returns the untrimmed response body on the seven status-bearing variants, and `None` on the rest, so nothing the renderings drop is out of reach.

### Removed

- **`Memory`, `MemoryError`, `MemoryFuture`, `Filter`, `FilterError`, `FilterFuture` and `Window`.** A filter named `Memory` stored nothing and remembered nothing between calls, while every neighbour in this ecosystem puts retention behind that word. Trimming is now something a `Storage` backend does inside its own `load`.

- **`Agent::run`, `Agent::run_with`, `Agent::chat`, `Agent::messages`, `Agent::memory`, `Agent::filter`, `Agent::conversation_in` and `Conversation::window`.** All reachable through `agent.conversation(..)`, with the backend always named so nothing chooses one for you.

- **`Arc<dyn Storage>` and `impl Storage for Arc<T>`**, unnecessary once `Storage` takes `&mut self`.

- **`split` and `window_by_groups` from the public API.** A backend may cut anywhere, so it does not need them.

### Fixed

- **A system instruction set on an `Agent` request template now reaches the model.** The template's `messages` and `tools` were overwritten on every turn, so a prompt written there was discarded with no error. All three agent examples did exactly that, so all three shipped a prompt the model never saw. `Agent::system` is the working path.

- **A pinned turn written inside a tool exchange stays in that exchange.** A `System` or `Developer` message between a call and its result used to close the open group, leaving the result in a group with no call in it, which a window could then keep on its own. Every provider rejects that transcript.

- **The repair pass checks ordering, not just presence.** It used to confirm a call and its result both existed somewhere. A backend returning a result ahead of its call still produced a transcript providers reject. A result is now kept only when its call appears strictly earlier, and a call with no later result is dropped, since it would be left unanswered.

- **Repair judges the transcript that will be sent.** It ran on what `load` returned, before the caller's turn was pushed, so a trailing unanswered tool call was deleted one step before the caller supplied the answering result, which is exactly the human-in-the-loop approval shape.

- **A `base_url` carrying a query no longer produces a malformed URL.** The dialect path was concatenated after the query, landing inside the parameter value, and Gemini streaming then appended a second `?`.

- **A tool taking no arguments is now sendable.** `ToolDefinition::new` left `parameters` at `Value::Null`, and all four dialects sent that to the wire, where every provider rejects it: OpenAI answers `expected an object, but got null`, and Anthropic requires `input_schema` to be an object. The constructor now starts at `{"type": "object", "properties": {}}`, and because the field is public, the dialects substitute the same schema for anything that is not a JSON object. `#[tool]` was never affected, since it always generated a schema. `Client::check` still passes such a request, correctly: a schema is a value the endpoint judges, not a capability the dialect lacks.

- **The Chat Completions streaming decoder no longer deep-copies every frame.** It cloned the whole parsed frame into `provider_metadata`, and since every chunk in this dialect carries `id` and `model`, that ran once per token for a field the assembler overwrites on the next one. It now hands over the value it already owns. The other three decoders attach metadata once per stream and were never affected.

- **Server-sent event framing is no longer quadratic in frame size.** Each arriving chunk rescanned the whole accumulated buffer from the start. A cursor now resumes the scan where the last one ended, reaching back three bytes so a separator straddling a chunk boundary is still found. Small text deltas hid this. A large reasoning blob did not.

- **The Chat Completions request builder no longer clones every text part twice.** It built both the string and the array rendering of each turn and discarded one. Which rendering a turn gets depends only on whether an image is in it, which is knowable up front, so it now builds one. An agent loop rebuilds the whole transcript every turn, so the saving scales with both.

### Security

- **A whole streaming body is bounded, not only one frame.** `Client::generate` refused a body past 64 MiB while `Client::stream` refused only a frame past 16 MiB, so an endpoint emitting well-formed frames forever, which is what a gateway stuck in a retry loop does, was accumulated without limit. Counted on arriving bytes, so nothing downstream can hold what never arrived.

- **A credential in the URL is withheld from transport errors.** `reqwest` puts the whole URL in its `Display` and Freyja put that in `Error::Http`'s message, so a key passed as a query parameter was printed in full by every transport failure. `reqwest` already strips userinfo, so the query was what remained. Redaction is unconditional rather than gated on the build profile, and covers what you classified, the parameter `Auth::Query` uses, and the name heuristic.

- **`Client`'s `Debug` no longer prints the HTTP client**, which leaked credentials past every other redaction in the struct. `reqwest::Client` prints its `default_headers` in full, so a client built with an auth header and handed to `Client::with_http_client`, the documented way to share a pool or carry a second credential, put that header in the logs on one `tracing::debug!(?client)`. It now renders as `"<reqwest::Client>"`. This covers what Freyja prints. Logging your own `reqwest::Client` still prints its headers, so mark a credential header with `HeaderValue::set_sensitive` if you do that.

- **One streaming event may buffer 16 MiB, and one response body 64 MiB**, after which the read is abandoned with `Error::Stream` or `Error::InvalidResponse`. Neither had a ceiling before. The read timeout bounds silence rather than volume, so an endpoint that never ends a frame, or never stops sending, was buffered whole until the process ran out of memory. Both limits sit orders of magnitude above anything a provider sends.

## 0.2.1

### Added

- **`Agent::guard`** takes a closure consulted before every tool call, receiving the requested name, the model's raw JSON arguments and the run's `Context`, and returning the new `Decision` enum. `Allow` runs the tool; `Deny(reason)` does not, and sends the model `denied: {reason}` as the tool result instead, the same channel it reads `error: {error}` from, so a refusal is something it can recover from rather than a failure. The guard runs before the tool lookup, so it sees every name requested, including tools registered at runtime and names matching no tool at all. An agent without a guard is unchanged.

- **`examples/guarded_tools.rs`**, the first runnable example of the 0.2.0 tool capabilities: a hand-written tool holding state, a `#[tool]` reading a newtype out of `Context` under `run_with`, a fallible tool whose `Err` the model recovers from, and a guard. The same agent runs twice over two contexts, so allow and deny come from one policy.

### Documentation

- **Per-tool timeouts are out of scope, deliberately**, and no longer listed as planned. Racing a call against a clock needs a timer, and Freyja depends on no async runtime so it has none to reach for. Every caller already does, and a short wrapper tool holding the inner one in an `Arc` applies your runtime's timeout, wrapping an erased `Arc<dyn Tool>` as readily as a tool you wrote. The `Tool` documentation carries the implementation as a compiled doctest, so it cannot drift from the trait it wraps. A call that runs out of budget reaches the model as `error: …`, like any other tool failure.

  The caveat is written down alongside it: a budget bounds a *slow* tool, not a *blocking* one. A timeout resolves only when the inner future yields, and tool calls are polled on the caller's task, so a tool that never awaits starves its siblings and no timer fires.

  This closes Phase 2 of the roadmap.

## 0.2.0

The published `0.1.1` predates most of the current API: its `src/` held a single `provider` module. Everything below happened between that release and this one, so the breaking list is long. If you are upgrading from a git checkout rather than from crates.io, only the tool section is likely to affect you.

### Breaking

**The `provider` module is gone**, replaced by modules named for what they do. Everything is re-exported at the crate root, so `use freyja::X` keeps working for the types that kept their names.

| 0.1.1 | 0.2.0 |
|---|---|
| `provider::Provider` | `Client`, plus `dialect::Dialect` for the wire format |
| `provider::ProviderConfig` | `endpoint::EndpointConfig` |
| `provider::ProviderDialect` | `dialect::Dialect` |
| `provider::ProviderType` | `endpoint::EndpointPreset` |
| `provider::ProviderError` | `error::Error` and `error::TransportError` |

**`ReasoningEffort::Minimal` was removed.** Only one provider accepted it and it did not mean the same thing there.

**`Tool` is a trait rather than a struct.** This one only affects code written against a git checkout, `Tool` was never in a published release.

```rust
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn definition(&self) -> ToolDefinition;
    fn call<'a>(&'a self, arguments: &'a str, cx: &'a Context) -> ToolFuture<'a>;
}
```

`#[tool]` functions are unaffected: the macro emits the impl, and the call site still reads `search`. Otherwise: `Agent::tools([a, b])` becomes `.tool(a).tool(b)`, because each `#[tool]` function has its own type and two types cannot share an array; `Tool::new`, `Tool::new_async` and `Tool::execute` are gone in favour of `impl Tool` and `tool.call(arguments, &cx)`; `Tool` is no longer `Copy`, so dispatch loops drop `.copied()`; and `ToolFuture` gained a lifetime, `ToolFuture<'a>`, because a trait method borrows `&self`.

### Added

**Tool calling, end to end.** `#[tool]` derives a JSON Schema and a typed executor from a sync or `async fn`. `Tool` carries it, `ToolChoice` constrains it, and the full round trip is verified against live APIs.

**`Agent` and `Chat`.** `Agent` drives the tool-calling loop, bounded turns, parallel tool calls dispatched concurrently, `StopReason` saying why it stopped, `Usage` summed across turns. The transcript stays yours: `run` extends a `Vec<Message>` in place. `Chat` keeps its own transcript if you would rather not.

**Tools that hold state.** Implement `Tool` on a struct and its fields survive across calls, a database handle, an HTTP client, a rate limiter.

**`Context`, per-run data.** A type-keyed map handed to every tool call and never sent to the model. `Agent::run_with` and `Chat::ask_with` take one; `run` and `ask` pass an empty one. A `#[tool]` function may take `cx: &Context` as its first parameter, excluded from the generated schema. State known when the tool is built goes in fields; state that arrives with the request goes in `Context`.

**Tools defined at runtime.** `name` returns `&str` and `definition` returns a value, so a tool whose name and schema arrive at runtime, the MCP shape, needs no compile-time type.

**Tools that report failure.** A `#[tool]` returning `Result` maps `Err(e)` to `ToolError::Execution(e.to_string())`, reaching the model as text it can recover from. Detection is textual, so a `Result` behind a type alias is not detected and the value serializes whole.

**`Client::check`**, a pre-flight pass that answers whether a provider will accept a request without sending it.

**`Client::generate_as`**, deserializing the answer straight into a type.

**`strict_schema`**, rewriting a JSON Schema into the subset strict mode accepts.

**`provider_metadata`**, an escape hatch for fields the neutral model does not name.

**Typed errors.** `Error` and `TransportError` classify failures by cause, with `is_retryable()` and `retry_after()`.

**`ToolError` implements `Display` and `std::error::Error`**, so tool failures reach the model as bare messages rather than `Debug` output.

### Changed

**Duplicate tool names replace rather than shadow.** Registering two tools under one name used to keep the first, silently. The last registered now wins.

### Fixed

- Gemini received a request shape its API actually accepts.
- Gemini carries reasoning effort and tool choice after all.
- Gemini metadata is refused rather than sent as a field it rejects.
- Gemini values the format has a field for are no longer refused.
- Images ride on the turns that accept them.
- The Chat Completions token cap accepts either spelling.
- Strict-schema rewriting no longer renames properties as if they were keywords.

### Notes

- Nothing in the tool redesign was verified against a live provider; it is exercised against a scripted local endpoint. The examples compile but were not run against a real key.
- No example yet demonstrates per-tool state, `Context`, runtime-defined tools or fallible tools.

## 0.1.1

First published release. One request model over four wire dialects, streaming, and the tool round trip, behind a single `provider` module.
