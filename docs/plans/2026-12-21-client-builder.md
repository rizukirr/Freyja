# client-builder: Implementation Plan

**Spec:** docs/specs/2026-12-21-client-builder-design.md
**Goal:** Every Freyja client is created through `Client::new` or `Client::from_preset`, configured with chainable methods on `Client`.
**Architecture:** `Client` keeps its private `EndpointConfig`. Each new `Client` method applies the matching change to that config and returns `Self`. `EndpointConfig`'s constructor and builders become `pub(crate)`, `EndpointPreset` becomes `Preset`, and the old constructors are deleted.

## Global constraints

- Breaking changes are accepted. Freyja is pre-1.0.
- No new runtime dependency.
- Performance and memory: `Client` gains no fields. Builder methods take `self` by value and move the config, never clone it. `from_preset` reads the environment once, at construction, never per request. `require_key` allocates nothing when a key is present. Cloning a `Client` costs no more than today.
- The API key stays redacted in every `Debug` output.
- `EndpointConfig` stays a public type with its public fields unchanged. Only its construction and builder methods become `pub(crate)`.
- Do not change what any request sends on the wire.
- `Dialect::OpenAiChat` keeps its spelling.
- Plain writing in docs and comments: no em dashes, no semicolons in prose, sentence case headings, no hard wraps inside a markdown paragraph.
- Commit messages carry no Co-Authored-By or generated-by line.
- Invoke the `lazy` skill before writing any code.

## The new API, used by every task

```rust
// any endpoint. No key until .api_key, which takes a key loaded from any source
Client::new(Dialect::OpenAiChat, "https://api.deepseek.com/v1")
    .api_key(std::env::var("DEEPSEEK_API_KEY")?)
    .label("DeepSeek")                // optional, default is the URL's host and port
    .default_model("deepseek-chat");

// a local server: no key
Client::new(Dialect::OpenAiChat, "http://localhost:8080/v1");

// presets
Client::from_preset(Preset::Anthropic);              // reads ANTHROPIC_API_KEY when set
Client::from_preset(Preset::Anthropic).api_key(key); // or overrides it

// every other setting
.auth(Auth::Query("key")) .header(n, v) .secret_header(n, v) .path(p) .query(n, v)
.secret_query(n, v) .body(json) .prompt_cache(bool) .token_limit_field(f) .http_client(reqwest_client)
```

Migration from the old API:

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

A config used only to read fields, such as `config.url()`, is read through `client.config()`.

### Task 1: Client API core → verify: `cargo test --lib --all-features && cargo test --doc --all-features && cargo clippy --lib --all-features -- -D warnings`

**Blocked by:** none

**Files:**
- Modify: `src/client/mod.rs`
- Modify: `src/endpoint/mod.rs`
- Modify: `src/endpoint/presets.rs`
- Modify: `src/lib.rs`
- Modify: `src/client/batch/mod.rs`
- Modify: `src/client/batch/anthropic.rs`
- Modify: `src/client/batch/openai.rs`
- Modify: `src/client/error.rs`
- Modify: `src/client/fallback.rs`
- Modify: `src/client/retry.rs`
- Modify: `src/retrieval/index.rs`
- Modify: `src/testing/cassette.rs`
- Modify: `src/transport/mod.rs`
- Modify: `src/agent/mod.rs`
- Modify: `src/dialect/anthropic/request.rs`
- Modify: `src/dialect/file.rs`
- Modify: `src/dialect/gemini/request.rs`
- Modify: `src/dialect/openai_responses/request.rs`
- Modify: `src/dialect/openai_responses/response.rs`
- Modify: `src/dialect/openai_responses/stream.rs`
- Modify: `src/dialect/openai_chat/request.rs`

- [x] Step 1: In `src/endpoint/presets.rs`, rename `EndpointPreset` to `Preset`. Keep `api_key_env()` and `dialect()` public. Make `config()` `pub(crate)`. Delete `impl From<EndpointPreset> for EndpointConfig`. Update its module docs and tests to the new names.
- [x] Step 2: In `src/endpoint/mod.rs`, make `EndpointConfig::new` and every builder method (`auth`, `api_key_env`, `default_model`, `header`, `secret_header`, `path`, `query`, `secret_query`, `body`, `prompt_cache`, `token_limit_field`) `pub(crate)`. Keep `url`, `stream_url`, `is_secret_header`, `is_secret_query` and all fields public. Rewrite the doc examples on these items to use `Client` methods, since a doctest cannot call a `pub(crate)` item.
- [x] Step 3: In `src/client/mod.rs`, replace the constructors. Delete `custom`, `without_key`, `with_http_client`, the old `new`, `from_env` and the `Optional` trait. Keep `host_label`. Call `self.require_key()?` first in every public `Client` method that sends a request, including `generate`, `generate_as`, `stream`, `embed` and any batch or file method that reaches the network, before any network call. Add:

```rust
    /// Creates a client for any endpoint, with no key.
    ///
    /// Set one with [`Client::api_key`]. A local server such as llama.cpp or
    /// Ollama needs none. The endpoint is labelled with the URL's host and
    /// port until [`Client::label`] names it.
    pub fn new(dialect: Dialect, base_url: impl Into<String>) -> Self {
        let base_url = base_url.into();
        let name = host_label(&base_url);
        Self::build(
            EndpointConfig::new(dialect, name, base_url),
            None,
            crate::transport::default_http(),
        )
    }

    /// Creates a client for a provider Freyja ships, with its URL, dialect,
    /// name and default model.
    ///
    /// The key is read from the preset's usual variable, such as
    /// `ANTHROPIC_API_KEY`, when it is set and not empty. [`Client::api_key`]
    /// overrides it. A client still without a key fails its first request
    /// with [`Error::MissingApiKey`] naming the variable.
    pub fn from_preset(preset: Preset) -> Self {
        let key = std::env::var(preset.api_key_env()).ok().filter(|key| !key.is_empty());
        Self::build(preset.config(), key, crate::transport::default_http())
    }

    /// Fails with [`Error::MissingApiKey`] when the endpoint names a key
    /// variable, as every preset does, and no key was found or set.
    fn require_key(&self) -> Result<(), Error> {
        match (&self.api_key, self.config.api_key_env) {
            (None, Some(variable)) if self.config.auth != Auth::None => Err(Error::MissingApiKey {
                endpoint: self.config.name.clone(),
                variable: Some(variable.to_string()),
            }),
            _ => Ok(()),
        }
    }

    /// Sets the API key, loaded from any source.
    pub fn api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// Names the endpoint in error messages and in [`Error`]'s `endpoint`
    /// field, so logs show which server failed.
    pub fn label(mut self, name: impl Into<std::sync::Arc<str>>) -> Self {
        self.config.name = name.into();
        self
    }

    /// Uses this HTTP client, to control timeouts, proxies or TLS, or to share
    /// one connection pool with the rest of an application.
    pub fn http_client(mut self, http: reqwest::Client) -> Self {
        self.http = http;
        self
    }
```

  Then add one method per remaining setting, each a one-line delegation that keeps the doc comment of the `EndpointConfig` method it wraps:

```rust
    pub fn default_model(mut self, model: impl Into<String>) -> Self { self.config = self.config.default_model(model); self }
    pub fn auth(mut self, auth: Auth) -> Self { self.config = self.config.auth(auth); self }
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self { self.config = self.config.header(name, value); self }
    pub fn secret_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self { self.config = self.config.secret_header(name, value); self }
    pub fn path(mut self, path: impl Into<String>) -> Self { self.config = self.config.path(path); self }
    pub fn query(mut self, name: impl Into<String>, value: impl Into<String>) -> Self { self.config = self.config.query(name, value); self }
    pub fn secret_query(mut self, name: impl Into<String>, value: impl Into<String>) -> Self { self.config = self.config.secret_query(name, value); self }
    pub fn body(mut self, fields: serde_json::Value) -> Self { self.config = self.config.body(fields); self }
    pub fn prompt_cache(mut self, on: bool) -> Self { self.config = self.config.prompt_cache(on); self }
    pub fn token_limit_field(mut self, field: TokenLimitField) -> Self { self.config = self.config.token_limit_field(field); self }
```

  Format them with `cargo fmt`. Rewrite the type-level and method doc examples in this file to the new API.
- [x] Step 4: Replace the unit tests for the deleted constructors with tests that cover: `new` storing no key, and `.api_key("k")` and `.api_key(String::from("k"))` storing `Some("k")`; the default label `localhost:8080` for `http://localhost:8080/v1` and `api.deepseek.com` for `https://api.deepseek.com/v1`; `.label("x")` replacing it; `from_preset` for each of the three presets giving the same `dialect`, `name`, `base_url` and `default_model` as `Preset::X.config()`; `.api_key("k")` on a preset client storing `Some("k")`; a preset client with its `api_key` field set to `None` in the test returning `Error::MissingApiKey` with `variable` equal to the preset's variable from `generate`, without any network call; a `Client::new` client with no key passing `require_key`; no test sets or removes a real provider variable; `client.config().default_model` reading `Some(..)` after `.default_model(..)`. Keep the existing redaction test, rewritten to build with `Client::new`.
- [x] Step 5: In `src/lib.rs`, export `Preset` instead of `EndpointPreset`, keep `EndpointConfig`, `Auth`, `TokenLimitField` and `Client`, and remove `Optional`. Update the crate doc example to `Client::from_preset(Preset::OpenAi)`.
- [x] Step 6: Fix every other file in this task's list: replace `EndpointPreset` with `Preset`, and rewrite each doc example and in-crate test that builds a client with the old constructors, following the migration table. In-crate code may keep calling `EndpointConfig::new` and its builders, since they are `pub(crate)`.
- [x] Step 7: Run `cargo test --lib --all-features && cargo test --doc --all-features && cargo clippy --lib --all-features -- -D warnings`. Integration tests in `tests/` are Task 2 and may not compile yet.
- [x] Step 8: Commit.

### Task 2: Integration tests → verify: `cargo test --all-features --tests`

**Blocked by:** Task 1

**Files:**
- Modify: `tests/endpoint_headers.rs`
- Modify: `tests/embed.rs`
- Modify: `tests/auth_query.rs`
- Modify: `tests/redirect_credentials.rs`
- Modify: `tests/backend.rs`
- Modify: `tests/agent.rs`
- Modify: `tests/endpoint_url.rs`
- Modify: `tests/batch.rs`
- Modify: `tests/jsonl.rs`
- Modify: `tests/memory.rs`
- Modify: `tests/typed_output.rs`
- Modify: `tests/summarize.rs`
- Modify: `tests/classified_secrets.rs`
- Modify: `tests/streaming_transport.rs`
- Modify: `tests/public_api.rs`
- Modify: `tests/compact.rs`
- Modify: `tests/storage.rs`

- [x] Step 1: Rewrite every client construction in these files to the new API using the migration table. Keep every assertion unchanged. A test that inspected a built `EndpointConfig`, such as its `url()`, builds a `Client` and reads `client.config()`.
- [x] Step 2: Add one test in `tests/endpoint_headers.rs` that builds `Client::new(Dialect::OpenAiChat, <mock url>)` with no `.api_key`, sends one request to the mock server, and asserts the request had no `authorization` header.
- [x] Step 3: In `tests/public_api.rs`, replace `EndpointPreset` with `Preset`, and replace building an `EndpointConfig` with reading one from `client.config()`, keeping the check that the type is exported.
- [x] Step 4: Run `cargo test --all-features --tests`.
- [x] Step 5: Commit.

### Task 3: Examples, README, skill and changelog → verify: `cargo clippy --all-targets --all-features -- -D warnings && cargo test --all-features && (cd skill-check && cargo test) && ! grep -rnE "EndpointPreset|EndpointConfig::new|Client::custom|Client::from_env|without_key|with_http_client" README.md skills examples`

**Blocked by:** Task 2

**Files:**
- Modify: `examples/batch.rs`
- Modify: `examples/local.rs`
- Modify: `examples/recall.rs`
- Modify: `examples/support.rs`
- Modify: `examples/ask_pdf.rs`
- Modify: `README.md`
- Modify: `skills/freyja/SKILL.md`
- Modify: `skills/freyja/references/data-and-agents.md`
- Modify: `skills/freyja/references/long-runs.md`
- Modify: `skills/freyja/references/testing.md`
- Modify: `CHANGELOG.md`

- [x] Step 1: Rewrite every client construction in the examples, the README and the skill files to the new API using the migration table. In `skills/freyja/SKILL.md`, the providers table lists `Client::from_preset(Preset::X)` for the presets, saying it reads the usual variable and `.api_key` overrides it, `Client::new(Dialect::OpenAiChat, url).api_key(key)` for other services, and the same without `.api_key` for local servers. Its `clients()` code block shows `from_preset` with `.default_model`, a DeepSeek client with `.api_key(std::env::var("DEEPSEEK_API_KEY")?)` and `.default_model`, and a local client with no key.
- [x] Step 2: In `CHANGELOG.md`, replace the existing `## Unreleased` section with one that says client creation was redesigned around `Client`, lists the new constructors and methods, says the old constructors and `EndpointPreset` were removed and `EndpointConfig` can no longer be built directly, and includes the migration table from this plan.
- [x] Step 3: Run this task's verify command.
- [x] Step 4: Commit.

### Task 4: Docs site → verify: `cd /home/rizukirr/Projects/freyja-web/.vibe-worktrees/client-builder && ! grep -rnE "EndpointPreset|EndpointConfig::new|Client::custom|Client::from_env|without_key|with_http_client" docs src static/llms.txt && npm run build && npm test`

**Blocked by:** Task 1

**Files:**
- Modify: every file under `/home/rizukirr/Projects/freyja-web/.vibe-worktrees/client-builder/docs`, `/home/rizukirr/Projects/freyja-web/.vibe-worktrees/client-builder/src` and `/home/rizukirr/Projects/freyja-web/.vibe-worktrees/client-builder/static/llms.txt` that the verify grep matches, and `docs/reference/client.md` in that worktree.

- [x] Step 1: Run `npm ci` in the docs worktree if `node_modules` is missing.
- [x] Step 2: In `docs/reference/client.md`, replace the constructor sections with `Client::new`, `Client::from_preset` and `api_key`, then one section listing the configuration methods with a one-line description each, using the API block at the top of this plan. Keep the sections for the request methods as they are.
- [x] Step 3: Rewrite every other match of the verify grep to the new API using the migration table. Pages that explain a setting, such as headers or query keys on the custom endpoints page, keep their explanation and show it as a `Client` method.
- [x] Step 4: Run this task's verify command.
- [x] Step 5: Commit in the docs worktree, on its branch `repl-run/client-builder`.

### Task 5: Spell OpenAI in Freyja → verify: `cargo clippy --all-targets --all-features -- -D warnings && cargo test --all-features && (cd skill-check && cargo test) && ! grep -rnE "\bOpenAi(Chat|Responses)?\b" src tests examples skills README.md benches`

**Blocked by:** Task 3

**Files:**
- Modify: every file under `src`, `tests`, `examples`, `skills` and `benches`, and `README.md`, that the verify grep matches
- Modify: `CHANGELOG.md`

- [ ] Step 1: Replace the whole words `OpenAiResponses`, `OpenAiChat` and `OpenAi` with `OpenAI`, `OpenAIChat` and `OpenAI` in those files, in that order, for example with `grep -rlE '\bOpenAi(Chat|Responses)?\b' src tests examples skills README.md benches | xargs sed -i -E 's/\bOpenAiResponses\b/OpenAI/g; s/\bOpenAiChat\b/OpenAIChat/g; s/\bOpenAi\b/OpenAI/g'`. `Dialect::OpenAI` is the Responses API and `Dialect::OpenAIChat` is Chat Completions. Where a doc comment or doc page now reads ambiguously because `OpenAI` names the dialect, add the words "Responses API" next to it. This also renames the crate-internal `Family::OpenAi`, which keeps the code consistent. Longer identifiers such as `OpenAiChatProvider` are not whole-word matches and stay.
- [ ] Step 2: In `CHANGELOG.md`, apply the same replacement only inside the `## Unreleased` section, and add a line there giving each old and new name: `Preset::OpenAi` to `Preset::OpenAI`, `Dialect::OpenAiResponses` to `Dialect::OpenAI`, `Dialect::OpenAiChat` to `Dialect::OpenAIChat`. Leave older release sections unchanged.
- [ ] Step 3: Run `cargo fmt`, then this task's verify command.
- [ ] Step 4: Commit.

### Task 6: Spell OpenAI on the docs site → verify: `cd /home/rizukirr/Projects/freyja-web/.vibe-worktrees/client-builder && ! grep -rnE "\bOpenAi(Chat|Responses)?\b" docs src static/llms.txt && npm run build && npm test`

**Blocked by:** Task 4

**Files:**
- Modify: every file under `docs`, `src` and `static/llms.txt` in `/home/rizukirr/Projects/freyja-web/.vibe-worktrees/client-builder` that the verify grep matches

- [ ] Step 1: Apply the same whole-word replacement as Task 5 Step 1 to those files.
- [ ] Step 2: Run this task's verify command.
- [ ] Step 3: Commit in the docs worktree.
