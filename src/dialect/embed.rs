//! The embeddings wire formats: OpenAI's, which compatible servers share, and
//! Gemini's. Anthropic has no embeddings API.

use super::Dialect;
use crate::endpoint::EndpointConfig;
use crate::error::Error;
use crate::model::{EmbedRequest, Embeddings, Usage};
use serde::Deserialize;
use serde_json::{Value, json};

/// The path under the base URL and the JSON body for `request`.
pub(crate) fn build(
    request: &EmbedRequest,
    config: &EndpointConfig,
) -> Result<(String, Value), Error> {
    if request.inputs.is_empty() {
        return Err(Error::InvalidRequest {
            endpoint: config.name.clone(),
            message: "an embed request needs at least one input".into(),
        });
    }
    match config.dialect {
        Dialect::OpenAiResponses | Dialect::OpenAiChat => {
            let mut body = json!({
                "model": request.model,
                "input": request.inputs,
                "encoding_format": "float",
            });
            if let Some(dimensions) = request.dimensions {
                body["dimensions"] = dimensions.into();
            }
            Ok(("/embeddings".into(), body))
        }
        Dialect::Gemini => {
            // Gemini names models `models/<id>` in the body and the path.
            let model = request.model.trim_start_matches("models/");
            let requests: Vec<Value> = request
                .inputs
                .iter()
                .map(|text| {
                    let mut item = json!({
                        "model": format!("models/{model}"),
                        "content": {"parts": [{"text": text}]},
                    });
                    if let Some(dimensions) = request.dimensions {
                        item["outputDimensionality"] = dimensions.into();
                    }
                    item
                })
                .collect();
            Ok((
                format!("/models/{model}:batchEmbedContents"),
                json!({ "requests": requests }),
            ))
        }
        Dialect::Anthropic => Err(Error::UnsupportedCapability {
            endpoint: config.name.clone(),
            capability: "embeddings",
        }),
    }
}

#[derive(Deserialize)]
struct OpenAiResponse {
    data: Vec<OpenAiItem>,
    usage: Option<OpenAiUsage>,
}

#[derive(Deserialize)]
struct OpenAiItem {
    index: usize,
    embedding: Vec<f32>,
}

#[derive(Deserialize)]
struct OpenAiUsage {
    prompt_tokens: u64,
}

#[derive(Deserialize)]
struct GeminiResponse {
    embeddings: Vec<GeminiItem>,
}

#[derive(Deserialize)]
struct GeminiItem {
    values: Vec<f32>,
}

/// The vectors in `body`, checked to number `expected`.
pub(crate) fn parse(
    body: &str,
    config: &EndpointConfig,
    expected: usize,
) -> Result<Embeddings, Error> {
    let invalid = |message: String| Error::InvalidResponse {
        endpoint: config.name.clone(),
        message,
    };
    let (vectors, usage): (Vec<Vec<f32>>, _) = match config.dialect {
        Dialect::Gemini => {
            let wire: GeminiResponse = serde_json::from_str(body)
                .map_err(|error| invalid(format!("embeddings response: {error}")))?;
            let vectors = wire
                .embeddings
                .into_iter()
                .map(|item| item.values)
                .collect();
            (vectors, None)
        }
        _ => {
            let mut wire: OpenAiResponse = serde_json::from_str(body)
                .map_err(|error| invalid(format!("embeddings response: {error}")))?;
            // The format carries an index per item rather than promising order.
            wire.data.sort_by_key(|item| item.index);
            let vectors = wire.data.into_iter().map(|item| item.embedding).collect();
            let usage = wire.usage.map(|usage| Usage::new(usage.prompt_tokens, 0));
            (vectors, usage)
        }
    };
    if vectors.len() != expected {
        return Err(invalid(format!(
            "asked for {expected} embeddings and got {}",
            vectors.len()
        )));
    }
    Ok(Embeddings { vectors, usage })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(dialect: Dialect) -> EndpointConfig {
        EndpointConfig::new(dialect, "test", "https://api.test/v1")
    }

    #[test]
    fn openai_body_lists_inputs_and_optional_dimensions() {
        let request = EmbedRequest::new("text-embedding-3-small", ["a", "b"]).dimensions(256);
        let (path, body) = build(&request, &config(Dialect::OpenAiChat)).unwrap();
        assert_eq!(path, "/embeddings");
        assert_eq!(
            body,
            json!({"model": "text-embedding-3-small", "input": ["a", "b"], "encoding_format": "float", "dimensions": 256})
        );
        let (_, body) = build(
            &EmbedRequest::new("m", ["a"]),
            &config(Dialect::OpenAiResponses),
        )
        .unwrap();
        assert!(body.get("dimensions").is_none());
    }

    #[test]
    fn gemini_body_has_one_request_per_input() {
        let request = EmbedRequest::new("models/gemini-embedding-001", ["a", "b"]).dimensions(768);
        let (path, body) = build(&request, &config(Dialect::Gemini)).unwrap();
        assert_eq!(path, "/models/gemini-embedding-001:batchEmbedContents");
        assert_eq!(body["requests"].as_array().unwrap().len(), 2);
        assert_eq!(
            body["requests"][1],
            json!({"model": "models/gemini-embedding-001", "content": {"parts": [{"text": "b"}]}, "outputDimensionality": 768})
        );
    }

    #[test]
    fn anthropic_refuses_before_any_request() {
        let error = build(&EmbedRequest::new("m", ["a"]), &config(Dialect::Anthropic)).unwrap_err();
        assert!(matches!(
            error,
            Error::UnsupportedCapability {
                capability: "embeddings",
                ..
            }
        ));
    }

    #[test]
    fn no_inputs_is_refused() {
        let error = build(
            &EmbedRequest::new("m", Vec::<String>::new()),
            &config(Dialect::OpenAiChat),
        )
        .unwrap_err();
        assert!(matches!(error, Error::InvalidRequest { .. }));
    }

    #[test]
    fn openai_vectors_come_back_in_input_order_with_usage() {
        let body = r#"{"object":"list","data":[{"object":"embedding","index":1,"embedding":[0.0,1.0]},{"object":"embedding","index":0,"embedding":[1.0,0.0]}],"model":"m","usage":{"prompt_tokens":4,"total_tokens":4}}"#;
        let embeddings = parse(body, &config(Dialect::OpenAiChat), 2).unwrap();
        assert_eq!(embeddings.vectors, vec![vec![1.0, 0.0], vec![0.0, 1.0]]);
        assert_eq!(embeddings.usage, Some(Usage::new(4, 0)));
    }

    #[test]
    fn gemini_vectors_parse_without_usage() {
        let body = r#"{"embeddings":[{"values":[0.5,0.5]}]}"#;
        let embeddings = parse(body, &config(Dialect::Gemini), 1).unwrap();
        assert_eq!(embeddings.vectors, vec![vec![0.5, 0.5]]);
        assert_eq!(embeddings.usage, None);
    }

    #[test]
    fn a_missing_vector_is_an_error() {
        let body = r#"{"embeddings":[{"values":[0.5]}]}"#;
        assert!(matches!(
            parse(body, &config(Dialect::Gemini), 2),
            Err(Error::InvalidResponse { .. })
        ));
    }
}
