//! Embeddings over the wire: where the request goes, what it carries, and what
//! comes back.

use freyja::{Client, Dialect, EmbedRequest, EndpointConfig, Error, cosine_similarity};

mod common;
use common::serve;

fn ok(body: &str) -> &'static str {
    Box::leak(
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_boxed_str(),
    )
}

#[tokio::test]
async fn openai_posts_to_embeddings_under_the_base_with_the_key() {
    let (base, requests) = serve(&[ok(
        r#"{"data":[{"index":0,"embedding":[1.0,0.0]},{"index":1,"embedding":[0.9,0.1]}],"usage":{"prompt_tokens":6,"total_tokens":6}}"#,
    )]);
    let config = EndpointConfig::new(Dialect::OpenAiResponses, "local", base)
        .path("/custom/responses")
        .query("api-version", "1");
    let embeddings = Client::new(config, "sk-test")
        .embed(&EmbedRequest::new("text-embedding-3-small", ["a", "b"]))
        .await
        .unwrap();

    let sent = requests.recv().unwrap();
    assert!(
        sent.starts_with("POST /embeddings?api-version=1 "),
        "{sent}"
    );
    assert!(
        sent.to_lowercase()
            .contains("authorization: bearer sk-test"),
        "{sent}"
    );
    assert!(sent.contains(r#""input":["a","b"]"#), "{sent}");
    assert_eq!(embeddings.vectors.len(), 2);
    assert_eq!(embeddings.usage.unwrap().input_tokens, 6);
    assert!(cosine_similarity(&embeddings.vectors[0], &embeddings.vectors[1]) > 0.9);
}

#[tokio::test]
async fn gemini_posts_to_batch_embed_contents() {
    let (base, requests) = serve(&[ok(r#"{"embeddings":[{"values":[0.1,0.2]}]}"#)]);
    let config = EndpointConfig::new(Dialect::Gemini, "local", format!("{base}/v1beta"));
    let embeddings = Client::new(config, "g-key")
        .embed(&EmbedRequest::new("gemini-embedding-001", ["a"]))
        .await
        .unwrap();

    let sent = requests.recv().unwrap();
    assert!(
        sent.starts_with("POST /v1beta/models/gemini-embedding-001:batchEmbedContents "),
        "{sent}"
    );
    assert!(
        sent.to_lowercase().contains("x-goog-api-key: g-key"),
        "{sent}"
    );
    assert_eq!(embeddings.vectors, vec![vec![0.1, 0.2]]);
}

#[tokio::test]
async fn anthropic_refuses_without_a_request() {
    let (base, requests) = serve(&[]);
    let config = EndpointConfig::new(Dialect::Anthropic, "local", base);
    let error = Client::new(config, "key")
        .embed(&EmbedRequest::new("m", ["a"]))
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        Error::UnsupportedCapability {
            capability: "embeddings",
            ..
        }
    ));
    assert!(requests.try_recv().is_err());
}

#[tokio::test]
async fn an_error_status_is_a_typed_error() {
    let body = r#"{"error":{"message":"bad model"}}"#;
    let response: &'static str = Box::leak(
        format!(
            "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_boxed_str(),
    );
    let (base, _requests) = serve(&[response]);
    let config = EndpointConfig::new(Dialect::OpenAiChat, "local", base);
    let error = Client::new(config, "key")
        .embed(&EmbedRequest::new("nope", ["a"]))
        .await
        .unwrap_err();

    assert!(matches!(error, Error::NotFound { .. }), "{error:?}");
}
