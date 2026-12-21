---
title: client-builder
date: 2026-12-21
status: approved
---

# client-builder: Design

## Problem

A Freyja client is created five ways today: `Client::from_env(config)`, `Client::new(config, key)`, `Client::custom(dialect, name, url, key)`, `Client::without_key(config)` and `Client::with_http_client(config, key, http)`. Most of them first need an `EndpointPreset` or an `EndpointConfig` built by hand. A new user has three types and five constructors to learn before the first request, and the docs show all of them.

The user asked for everything to go through `Client`:

```rust
Client::new(Dialect::OpenAiChat, BASE_URL, optional_key).label("deepseek").default_model("deepseek-chat")
Client::from_preset(Preset::Anthropic, key).default_model(MODEL)
Client::from_env(...)
```

## Goals

1. `Client::new(dialect, base_url)` creates a client for any endpoint, with no key. `.api_key(key)` sets the key from a `&str` or `String` the caller loaded from any source. Without it no credential is sent. Criterion: a unit test checks the stored key is `None` after `new` and `Some` after `.api_key(..)`, and an integration test against a mock server sees no `Authorization` header when no key was set.
2. Without `.label(...)`, the endpoint name is the URL's host and port, such as `localhost:8080`. `.label("deepseek")` replaces it. Criterion: a unit test checks both, through `client.config().name`.
3. `Client::from_preset(Preset::X)` creates a client for OpenAI, Gemini or Anthropic with that preset's URL, dialect, name and default model, and reads the key from the preset's usual variable, such as `ANTHROPIC_API_KEY`, when it is set and not empty. `.api_key(key)` overrides it. Criterion: a unit test per preset checks `config()` matches the old preset values, and a unit test checks `.api_key("k")` replaces whatever was read.
4. A preset client with no key, because the variable was unset and `.api_key` was not called, fails its first request with `Error::MissingApiKey` naming the variable, before anything is sent. A `Client::new` client with no key sends no credential. There is no `Client::from_env`. Criterion: a unit test calls `generate` on a preset client whose key is cleared and gets `MissingApiKey` with the variable's name, and `grep -rn "fn from_env" src/client` finds nothing.
5. There is no `key_from_env`. A custom endpoint's key comes from `.api_key(..)`, loaded however the caller likes. Criterion: `grep -rn "fn key_from_env" src` finds nothing.
6. Every setting `EndpointConfig` has a builder for today is a chainable method on `Client`: `api_key`, `label`, `default_model`, `auth`, `header`, `secret_header`, `path`, `query`, `secret_query`, `body`, `prompt_cache`, `token_limit_field`, plus `http_client(reqwest::Client)`. Criterion: the existing integration tests for headers, query keys, auth styles, paths, token limit field, prompt cache and redaction pass after being rewritten to set these through `Client`.
7. The old ways are gone: `Client::custom`, `Client::without_key`, `Client::with_http_client`, the old `Client::new(config, key)`, the `Client::from_env(config)` that takes a config, the `EndpointPreset` name, `impl From<EndpointPreset> for EndpointConfig`, and every public constructor or builder method on `EndpointConfig`. Criterion: `tests/public_api.rs` still compiles against the new surface, and `grep -rnE "pub fn (custom|without_key|with_http_client)\b" src` finds nothing, and `EndpointConfig::new` is not `pub`.
8. `EndpointConfig` stays a public type, read through `client.config()`, with its public fields unchanged. Criterion: a test reads `client.config().default_model`.
9. Everything builds and passes. Criterion: `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --all-features`, every example builds, and `skill-check` passes, all exit 0.
10. The skill, the README, the examples and the CHANGELOG use only the new API. The CHANGELOG has an `Unreleased` entry with a table from each old call to its new form. Criterion: `grep -rnE "EndpointPreset|EndpointConfig::new|Client::custom|Client::from_env|without_key|with_http_client" README.md skills examples` finds nothing.
11. The docs site uses only the new API. Criterion: the same grep over `freyja-web/docs`, `freyja-web/src` and `freyja-web/static/llms.txt` finds nothing, and `npm run build` and `npm test` there exit 0.
12. `OpenAI` is spelled with a capital I in every public name: `Preset::OpenAI`, `Dialect::OpenAIChat`, and `Dialect::OpenAI` for the Responses API, which was `Dialect::OpenAiResponses`. Criterion: `grep -rnE "\bOpenAi(Chat|Responses)?\b"` over `src`, `tests`, `examples`, `skills`, `README.md`, the CHANGELOG's Unreleased section (apart from its line naming each old and new name), and the docs site's `docs`, `src` and `static/llms.txt` finds nothing, and the goal 9 and 11 checks still pass.

## Non-goals

- Releasing a new version or publishing to crates.io.
- Changing mini-agent, the published article, or its Medium and dev.to copies. They change after the release.
- Changing what any request sends on the wire.
- Redrawing the architecture diagrams in `freyja-web/static/img/diagrams`. They describe internals, where `EndpointConfig` still exists.
- Pushing, opening pull requests or merging.

## Constraints

- Breaking changes are accepted. Freyja is pre-1.0.
- No new runtime dependency.
- Performance and memory: `Client` gains no fields. Builder methods take `self` by value and move the config, never clone it. `from_preset` reads the environment once, at construction, never per request. The per-request key check allocates nothing when a key is present. Cloning a `Client` costs no more than today.
- The API key stays redacted in every `Debug` output, as today.
- `EndpointConfig` stays the type the dialects read. Only its public construction goes away.
- Docs follow the plain writing rules: no em dashes, no semicolons in prose, sentence case headings.
- No Co-Authored-By trailers in commits.
- Run limits: at most 3 verify rounds, $0 on paid runs. No live model calls are needed.

## Approach

`Client` keeps its private `EndpointConfig`. Each builder method on `Client` takes `self`, applies the same change to the inner config that the matching `EndpointConfig` method made, and returns `Self`. The `EndpointConfig` builders become `pub(crate)` so the dialects, the presets and the crate's unit tests keep using them, and only `Client` is offered to users.

`Preset` replaces `EndpointPreset`, with the same three variants and `api_key_env()` and `dialect()`. Its `config()` becomes crate-private.

The key is never a constructor argument. `.api_key(impl Into<String>)` sets it on any client. The `Optional` trait from the `docs-client-custom` branch is removed, since nothing takes an optional argument any more.

Brainstorm answers, decided without the user under repl:

- The user corrected the summary: the key moves out of `new` into `.api_key(key)`, so it can come from any source, and `key_from_env` was dropped.
- The user corrected it again: `from_preset` reads the preset's variable by default and `.api_key` overrides it. `from_env` became redundant and was dropped. A preset client still missing its key fails at the first request with the variable's name, so the clear error `from_env` gave is kept.
- `EndpointPreset` is renamed `Preset`, as the user wrote it.
- After the first review, the user asked for `OpenAI` with a capital I in all three public names, and for `Dialect::OpenAiResponses` to become just `Dialect::OpenAI`. Older CHANGELOG release entries keep the spelling they shipped with.
- The rarer settings become methods on `Client`, so there is one type to learn.
- There is no public way to build a client from an `EndpointConfig`.
- `custom`, `without_key` and `with_http_client` are removed in favour of `new` with `None` and `.http_client(...)`.
- Pushback: the smaller version would add the new methods and keep the old constructors. That leaves five ways in, and the user asked for one, so the larger framing was taken.

## Alternatives considered

- A separate `ClientBuilder` with `.build()`. It adds a type, which the request wants to remove, and an extra call on every setup.
- Adding the new methods and keeping the old constructors and public `EndpointConfig` builders, steering users through the docs only. Smallest change, but users still meet several ways in, through autocomplete and old posts.
- Keeping `Client::from_config(config, key)` as an escape hatch. It keeps two ways to build every client for little gain, since every config setting has a `Client` method.

## Testing

Unit tests in `src/client/mod.rs` cover goals 1 to 5 and 8. The existing integration tests in `tests/` are rewritten to the new API, and they cover goal 6, because they already check headers, query keys, auth, paths, the token limit field and redaction on the wire. `tests/public_api.rs` covers the public surface. `skill-check` compiles the skill. The docs site's own build and tests cover goal 11.

## Open questions

N/A: every question was answered under repl and is listed in Approach.
