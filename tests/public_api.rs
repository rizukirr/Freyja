//! Compile-time checks for the supported public import paths.

use freyja::dialect::Dialect as CategorizedDialect;
use freyja::endpoint::{
    EndpointConfig as CategorizedEndpointConfig, EndpointPreset as CategorizedEndpointPreset,
};
use freyja::error::Error as CategorizedError;
use freyja::model::GenerateRequest as CategorizedGenerateRequest;
use freyja::stream::StreamEvent;
use freyja::{Client, Dialect, EndpointConfig, EndpointPreset, Error, GenerateRequest};

#[test]
fn public_types_are_available_from_flat_and_categorized_paths() {
    let _: Option<Client> = None;
    let _: Option<Error> = None;
    let _: Option<CategorizedError> = None;

    let dialect = Dialect::OpenAiResponses;
    let _: CategorizedDialect = dialect;

    let config = EndpointConfig::new(dialect, "test", "https://example.test")
        .path("/custom")
        .query("api-version", "2024-02-01")
        .secret_query("sig", "signature")
        .secret_header("x-acme-passport", "passport");
    let _: usize = config.secret_headers.len();
    let _: usize = config.secret_query.len();
    // Each set is one source among several, so both predicates are public too.
    let _: bool = config.is_secret_header("x-acme-passport");
    let _: bool = config.is_secret_query("sig");
    let _: CategorizedEndpointConfig = config;

    let _: Option<(&'static str, &'static str)> = Dialect::Gemini.stream_query();

    // This file is a separate crate, so it sees `Auth` the way a downstream
    // user does. Every variant is listed *and* a wildcard follows, which
    // compiles only while `Auth` is non_exhaustive: drop the attribute and the
    // wildcard becomes unreachable, which the deny below turns into a build
    // failure. So this asserts the attribute rather than restating it.
    let auth = freyja::Auth::Query("key");
    let _: freyja::endpoint::Auth = auth.clone();
    #[deny(unreachable_patterns)]
    let named = match auth {
        freyja::Auth::Bearer => "bearer",
        freyja::Auth::Header(name) => name,
        freyja::Auth::Query(name) => name,
        freyja::Auth::None => "none",
        _ => "a variant added since this was written",
    };
    assert_eq!(named, "key");

    let preset = EndpointPreset::OpenAi;
    let _: CategorizedEndpointPreset = preset;

    let request = GenerateRequest::new();
    let _: CategorizedGenerateRequest = request;

    let _ = StreamEvent::TextDelta(String::new());
}

#[test]
fn the_extension_traits_are_public() {
    fn storage<T: freyja::Storage>() {}
    fn memory<T: freyja::Memory>() {}
    storage::<freyja::InMemoryStorage>();
    storage::<freyja::JsonlStorage>();
    memory::<freyja::Window>();
    memory::<freyja::Summarize>();
    fn model<T: freyja::Model>() {}
    model::<freyja::Client>();
    model::<std::sync::Arc<freyja::Client>>();
    model::<Box<dyn freyja::Model>>();
    let _: fn(&dyn freyja::TokenCounter) = |_| {};
    let _: Option<&dyn freyja::Tool> = None;
    struct Quiet;
    impl freyja::Hook for Quiet {}
    let _ = |client: freyja::Client| freyja::Agent::new(client).hook(Quiet);
    let _: freyja::Flow = freyja::Flow::Continue;
    let _: Option<freyja::State<'static>> = None;
}

#[test]
fn usage_and_response_have_constructors() {
    use freyja::model::{GenerateResponse, OutputContent, ResponseStatus, Usage};

    let usage = Usage::new(3, 4);
    assert_eq!(
        (usage.input_tokens, usage.output_tokens, usage.total_tokens),
        (3, 4, 7)
    );
    assert_eq!(Usage::default().total_tokens, 0);

    let mut response = GenerateResponse::new(
        ResponseStatus::Completed,
        vec![OutputContent::Text("hi".into())],
    );
    assert!(response.id.is_empty() && response.model.is_empty());
    assert!(response.usage.is_none() && response.provider_metadata.is_none());
    response.usage = Some(usage);
    assert_eq!(response.usage, Some(usage));
    assert_eq!(response.content, vec![OutputContent::Text("hi".into())]);
}
