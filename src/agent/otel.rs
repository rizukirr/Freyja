//! Spans that follow OpenTelemetry's semantic conventions for generative AI,
//! so a trace backend shows a run as an agent span with a span per model call
//! and per tool call under it.
//!
//! The conventions are at
//! <https://github.com/open-telemetry/semantic-conventions-genai>. They are
//! still marked as in development, so the names may change.
//!
//! `otel.name`, `otel.kind` and `otel.status_code` are read by
//! `tracing-opentelemetry` to set the span's name, kind and status. Other
//! subscribers show them as plain fields. Counts are recorded as `i64`,
//! because the bridge turns a `u64` into a string.

use crate::{Error, GenerateResponse, ToolCall};
use tracing::Span;
use tracing::field::Empty;

/// The span for one model call, named `chat {model}` when the request names
/// its model.
pub(crate) fn chat(endpoint: &str, model: Option<&str>) -> Span {
    let name = match model {
        Some(model) => format!("chat {model}"),
        None => "chat".to_string(),
    };
    tracing::info_span!(
        target: "freyja",
        "chat",
        otel.name = %name,
        otel.kind = "client",
        otel.status_code = Empty,
        gen_ai.operation.name = "chat",
        gen_ai.provider.name = %provider(endpoint),
        gen_ai.request.model = model,
        gen_ai.response.model = Empty,
        gen_ai.response.id = Empty,
        gen_ai.usage.input_tokens = Empty,
        gen_ai.usage.output_tokens = Empty,
        "error.type" = Empty,
    )
}

/// Records what a model call returned on its span.
pub(crate) fn record_chat(span: &Span, result: &Result<GenerateResponse, Error>) {
    match result {
        Ok(response) => {
            span.record("gen_ai.response.model", response.model.as_str());
            span.record("gen_ai.response.id", response.id.as_str());
            if let Some(usage) = response.usage {
                span.record("gen_ai.usage.input_tokens", int(usage.input_tokens));
                span.record("gen_ai.usage.output_tokens", int(usage.output_tokens));
            }
        }
        Err(error) => record_error(span, &error_type(error)),
    }
}

/// The span for one tool call, named `execute_tool {tool}`.
pub(crate) fn execute_tool(call: &ToolCall) -> Span {
    tracing::info_span!(
        target: "freyja",
        "execute_tool",
        otel.name = %format!("execute_tool {}", call.name),
        otel.status_code = Empty,
        gen_ai.operation.name = "execute_tool",
        gen_ai.tool.name = %call.name,
        gen_ai.tool.call.id = %call.id,
        gen_ai.tool.type = "function",
        "error.type" = Empty,
    )
}

/// Marks a span as failed with `error_type`.
pub(crate) fn record_error(span: &Span, error_type: &str) {
    span.record("otel.status_code", "error");
    span.record("error.type", error_type);
}

/// `u64` as an `i64`, saturating, so the bridge exports a number.
pub(crate) fn int(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// The `gen_ai.provider.name` for an endpoint name: the conventions' value
/// for a provider they list, and the endpoint name in lower case otherwise.
fn provider(endpoint: &str) -> String {
    let name = endpoint.to_ascii_lowercase();
    match name.as_str() {
        "gemini" => "gcp.gemini".to_string(),
        _ => name,
    }
}

/// A short, low-cardinality name for an error: the HTTP status when there is
/// one, else the kind of failure.
pub(crate) fn error_type(error: &Error) -> String {
    if let Some(status) = error.status() {
        return status.to_string();
    }
    match error {
        Error::Http { .. } => "http",
        Error::Stream { .. } => "stream",
        Error::InvalidResponse { .. } => "invalid_response",
        Error::OutputMismatch { .. } => "output_mismatch",
        Error::UnsupportedCapability { .. } => "unsupported_capability",
        Error::InvalidRequest { .. } => "invalid_request",
        Error::MissingApiKey { .. } => "missing_api_key",
        _ => "_OTHER",
    }
    .to_string()
}
