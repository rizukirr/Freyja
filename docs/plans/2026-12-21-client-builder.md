# client-builder: Implementation Plan

**Spec:** docs/specs/2026-12-21-client-builder-design.md
**Goal:** Every Freyja client is created through `Client::new`, `Client::from_preset` or `Client::from_env`, configured with chainable methods on `Client`.
**Architecture:** `Client` keeps its private `EndpointConfig`. Each new `Client` method applies the matching change to that config and returns `Self`. `EndpointConfig`'s constructor and builders become `pub(crate)`, `EndpointPreset` becomes `Preset`, and the old constructors are deleted.

## Global constraints

- Breaking changes are accepted. Freyja is pre-1.0.
- No new runtime dependency.
- The API key stays redacted in every `Debug` output.
- `EndpointConfig` stays a public type with its public fields unchanged. Only its construction and builder methods become `pub(crate)`.
- Do not change what any request sends on the wire.
- `Dialect::OpenAiChat` keeps its spelling.
- Plain writing in docs and comments: no em dashes, no semicolons in prose, sentence case headings, no hard wraps inside a markdown paragraph.
- Commit messages carry no Co-Authored-By or generated-by line.
- Invoke the `lazy` skill before writing any code.

## The new API, used by every task

```rust
// any endpoint. key: &str, String, &String, or None
Client::new(Dialect::OpenAiChat, "https://api.deepseek.com/v1", key)
    .label("DeepSeek")                // optional, default is the URL's host and port
    .default_model("deepseek-chat");

// custom endpoint, key read from a variable, fails with Error::MissingApiKey naming it
Client::new(Dialect::OpenAiChat, "https://api.deepseek.com/v1", None)
    .key_from_env("DEEPSEEK_API_KEY")?;

// presets
Client::from_preset(Preset::Anthropic, key);     // key: impl Into<String>
Client::from_env(Preset::Anthropic)?;            // reads ANTHROPIC_API_KEY

// every other setting
.auth(Auth::Query("key")) .header(n, v) .secret_header(n, v) .path(p) .query(n, v)
.secret_query(n, v) .body(json) .prompt_cache(bool) .token_limit_field(f) .http_client(reqwest_client)
```

Migration from the old API:

| Old | New |
|---|---|
| `Client::from_env(EndpointPreset::X)?` | `Client::from_env(Preset::X)?` |
| `Client::new(EndpointPreset::X, key)` | `Client::from_preset(Preset::X, key)` |
| `Client::from_env(EndpointPreset::X.config().default_model(m))?` | `Client::from_env(Preset::X)?.default_model(m)` |
| `Client::custom(d, name, url, key)` | `Client::new(d, url, key).label(name)` |
| `Client::new(EndpointConfig::new(d, name, url).opt(..), key)` | `Client::new(d, url, key).label(name).opt(..)` |
| `Client::from_env(EndpointConfig::new(d, name, url).api_key_env("V"))?` | `Client::new(d, url, None).label(name).key_from_env("V")?` |
| `Client::without_key(config)` | `Client::new(d, url, None)` plus the same methods |
| `Client::with_http_client(config, key, http)` | `Client::new(d, url, key)....http_client(http)` |
| `EndpointPreset::X.config().field` | `Client::from_preset(Preset::X, "k").config().field` |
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

- [ ] Step 1: In `src/endpoint/presets.rs`, rename `EndpointPreset` to `Preset`. Keep `api_key_env()` and `dialect()` public. Make `config()` `pub(crate)`. Delete `impl From<EndpointPreset> for EndpointConfig`. Update its module docs and tests to the new names.
- [ ] Step 2: In `src/endpoint/mod.rs`, make `EndpointConfig::new` and every builder method (`auth`, `api_key_env`, `default_model`, `header`, `secret_header`, `path`, `query`, `secret_query`, `body`, `prompt_cache`, `token_limit_field`) `pub(crate)`. Keep `url`, `stream_url`, `is_secret_header`, `is_secret_query` and all fields public. Rewrite the doc examples on these items to use `Client` methods, since a doctest cannot call a `pub(crate)` item.
- [ ] Step 3: In `src/client/mod.rs`, replace the constructors. Delete `custom`, `without_key`, `with_http_client`, the old `new` and the old `from_env`. Keep the `Optional` trait and `host_label`. Add:

```rust
    /// Creates a client for any endpoint.
    ///
    /// `api_key` takes a `&str`, a `String`, a `&String`, or `None` for a
    /// server that needs no key, such as a local llama.cpp or Ollama server.
    /// The endpoint is labelled with the URL's host and port until
    /// [`Client::label`] names it.
    pub fn new(dialect: Dialect, base_url: impl Into<String>, api_key: impl Optional) -> Self {
        let base_url = base_url.into();
        let name = host_label(&base_url);
        Self::build(
            EndpointConfig::new(dialect, name, base_url),
            api_key.into_option(),
            crate::transport::default_http(),
        )
    }

    /// Creates a client for a provider Freyja ships: its URL, dialect, name
    /// and default model.
    pub fn from_preset(preset: Preset, api_key: impl Into<String>) -> Self {
        Self::build(preset.config(), Some(api_key.into()), crate::transport::default_http())
    }

    /// Creates a client for a preset, reading the key from its usual
    /// variable, such as `ANTHROPIC_API_KEY`.
    ///
    /// Fails with [`Error::MissingApiKey`] when the variable is unset or empty.
    pub fn from_env(preset: Preset) -> Result<Self, Error> {
        Client::from_preset(preset, String::new()).key_from_env(preset.api_key_env())
    }

    /// Sets the key from an environment variable.
    ///
    /// Fails with [`Error::MissingApiKey`] naming the variable when it is
    /// unset or empty.
    pub fn key_from_env(mut self, variable: &str) -> Result<Self, Error> {
        match std::env::var(variable) {
            Ok(key) if !key.is_empty() => {
                self.api_key = Some(key);
                Ok(self)
            }
            _ => Err(Error::MissingApiKey {
                endpoint: self.config.name.clone(),
                variable: Some(variable.to_string()),
            }),
        }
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
- [ ] Step 4: Replace the unit tests for the deleted constructors with tests that cover: `new` storing the key for `"k"`, `String::from("k")`, `&String` and `None`; the default label `localhost:8080` for `http://localhost:8080/v1` and `api.deepseek.com` for `https://api.deepseek.com/v1`; `.label("x")` replacing it; `from_preset` for each of the three presets giving the same `dialect`, `name`, `base_url` and `default_model` as `Preset::X.config()`; `from_env` failing with `Error::MissingApiKey` whose `variable` is the preset's variable when that variable is unset (use a variable name unique to the test by testing `key_from_env` directly for the unset case, and `from_env` only through `key_from_env`'s logic, so no test mutates a real provider variable); `key_from_env` succeeding when a test-unique variable is set and failing with its name when unset; `client.config().default_model` reading `Some(..)` after `.default_model(..)`. Keep the existing redaction test, rewritten to build with `Client::new`.
- [ ] Step 5: In `src/lib.rs`, export `Preset` instead of `EndpointPreset`, keep `EndpointConfig`, `Auth`, `TokenLimitField`, `Client` and `Optional`. Update the crate doc example to `Client::from_env(Preset::OpenAi)?`.
- [ ] Step 6: Fix every other file in this task's list: replace `EndpointPreset` with `Preset`, and rewrite each doc example and in-crate test that builds a client with the old constructors, following the migration table. In-crate code may keep calling `EndpointConfig::new` and its builders, since they are `pub(crate)`.
- [ ] Step 7: Run `cargo test --lib --all-features && cargo test --doc --all-features && cargo clippy --lib --all-features -- -D warnings`. Integration tests in `tests/` are Task 2 and may not compile yet.
- [ ] Step 8: Commit.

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

- [ ] Step 1: Rewrite every client construction in these files to the new API using the migration table. Keep every assertion unchanged. A test that inspected a built `EndpointConfig`, such as its `url()`, builds a `Client` and reads `client.config()`.
- [ ] Step 2: Add one test in `tests/endpoint_headers.rs` that builds `Client::new(Dialect::OpenAiChat, <mock url>, None)`, sends one request to the mock server, and asserts the request had no `authorization` header.
- [ ] Step 3: In `tests/public_api.rs`, replace `EndpointPreset` with `Preset`, and replace building an `EndpointConfig` with reading one from `client.config()`, keeping the check that the type is exported.
- [ ] Step 4: Run `cargo test --all-features --tests`.
- [ ] Step 5: Commit.

### Task 3: Examples, README, skill and changelog → verify: `cargo clippy --all-targets --all-features -- -D warnings && cargo test --all-features && (cd skill-check && cargo test) && ! grep -rnE "EndpointPreset|EndpointConfig::new|Client::custom|without_key|with_http_client" README.md skills examples`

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

- [ ] Step 1: Rewrite every client construction in the examples, the README and the skill files to the new API using the migration table. In `skills/freyja/SKILL.md`, the providers table lists `Client::from_env(Preset::X)?` for the presets, `Client::new(Dialect::OpenAiChat, url, key)` for other services, and the same with `None` for local servers. Its `clients()` code block shows `from_env` with `.default_model`, a DeepSeek client with `.key_from_env("DEEPSEEK_API_KEY")?` and `.default_model`, and a local client with `None`.
- [ ] Step 2: In `CHANGELOG.md`, replace the existing `## Unreleased` section with one that says client creation was redesigned around `Client`, lists the new constructors and methods, says the old constructors and `EndpointPreset` were removed and `EndpointConfig` can no longer be built directly, and includes the migration table from this plan.
- [ ] Step 3: Run this task's verify command.
- [ ] Step 4: Commit.

### Task 4: Docs site → verify: `cd /home/rizukirr/Projects/freyja-web/.vibe-worktrees/client-builder && ! grep -rnE "EndpointPreset|EndpointConfig::new|Client::custom|without_key|with_http_client" docs src static/llms.txt && npm run build && npm test`

**Blocked by:** Task 1

**Files:**
- Modify: every file under `/home/rizukirr/Projects/freyja-web/.vibe-worktrees/client-builder/docs`, `/home/rizukirr/Projects/freyja-web/.vibe-worktrees/client-builder/src` and `/home/rizukirr/Projects/freyja-web/.vibe-worktrees/client-builder/static/llms.txt` that the verify grep matches, and `docs/reference/client.md` in that worktree.

- [ ] Step 1: Run `npm ci` in the docs worktree if `node_modules` is missing.
- [ ] Step 2: In `docs/reference/client.md`, replace the constructor sections with `Client::new`, `Client::from_preset`, `Client::from_env` and `key_from_env`, then one section listing the configuration methods with a one-line description each, using the API block at the top of this plan. Keep the sections for the request methods as they are.
- [ ] Step 3: Rewrite every other match of the verify grep to the new API using the migration table. Pages that explain a setting, such as headers or query keys on the custom endpoints page, keep their explanation and show it as a `Client` method.
- [ ] Step 4: Run this task's verify command.
- [ ] Step 5: Commit in the docs worktree, on its branch `repl-run/client-builder`.
