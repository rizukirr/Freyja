//! Anthropic's Message Batches API at `/messages/batches`.

use super::{
    Batch, BatchCounts, BatchOutcome, BatchRequest, BatchResult, BatchStatus, body, ended,
    malformed, missing, parse, read_json, to_bytes,
};
use crate::client::Client;
use crate::endpoint::EndpointConfig;
use crate::error::Error;
use reqwest::Method;
use serde_json::{Value, json};

pub(super) async fn submit(client: &Client, requests: &[BatchRequest]) -> Result<Batch, Error> {
    let config = client.config();
    let requests = requests
        .iter()
        .map(|request| {
            Ok(json!({
                "custom_id": request.id,
                "params": body(config, &request.request)?,
            }))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let bytes = to_bytes(config, &json!({ "requests": requests }))?;
    let response = client
        .batch_call(
            Method::POST,
            "/messages/batches",
            Some((bytes, "application/json")),
        )
        .await?;
    batch_from(config, &read_json(config, response).await?)
}

pub(super) async fn get(client: &Client, id: &str) -> Result<Batch, Error> {
    let config = client.config();
    let response = client
        .batch_call(Method::GET, &format!("/messages/batches/{id}"), None)
        .await?;
    batch_from(config, &read_json(config, response).await?)
}

pub(super) async fn cancel(client: &Client, id: &str) -> Result<Batch, Error> {
    let config = client.config();
    let response = client
        .batch_call(
            Method::POST,
            &format!("/messages/batches/{id}/cancel"),
            None,
        )
        .await?;
    batch_from(config, &read_json(config, response).await?)
}

pub(super) async fn results(client: &Client, id: &str) -> Result<Vec<BatchResult>, Error> {
    let config = client.config();
    ended(config, &get(client, id).await?)?;
    let response = client
        .batch_call(
            Method::GET,
            &format!("/messages/batches/{id}/results"),
            None,
        )
        .await?;
    let mut results = Vec::new();
    crate::transport::for_each_line(
        response,
        &config.name,
        crate::transport::MAX_BODY_BYTES,
        |line| {
            results.push(result_from(config, line)?);
            Ok(())
        },
    )
    .await?;
    Ok(results)
}

fn batch_from(config: &EndpointConfig, value: &Value) -> Result<Batch, Error> {
    let id = value["id"].as_str().ok_or_else(|| missing(config, "id"))?;
    let status = match value["processing_status"].as_str() {
        Some("in_progress") => BatchStatus::InProgress,
        Some("canceling") => BatchStatus::Cancelling,
        Some("ended") => BatchStatus::Ended,
        other => return Err(malformed(config, format!("unknown batch status {other:?}"))),
    };
    let counts = &value["request_counts"];
    let count = |field: &str| counts[field].as_u64().unwrap_or(0);
    let failed = count("errored") + count("canceled") + count("expired");
    Ok(Batch {
        id: id.to_string(),
        status,
        counts: BatchCounts {
            total: count("processing") + count("succeeded") + failed,
            succeeded: count("succeeded"),
            failed,
        },
    })
}

fn result_from(config: &EndpointConfig, line: &str) -> Result<BatchResult, Error> {
    let value: Value = serde_json::from_str(line)
        .map_err(|error| malformed(config, format!("batch result line: {error}")))?;
    let id = value["custom_id"]
        .as_str()
        .ok_or_else(|| missing(config, "custom_id"))?
        .to_string();
    let result = &value["result"];
    let outcome = match result["type"].as_str() {
        Some("succeeded") => match parse(config, &result["message"].to_string()) {
            Ok(response) => BatchOutcome::Succeeded(response),
            Err(error) => BatchOutcome::Failed(error),
        },
        Some("errored") => BatchOutcome::Failed(errored(config, &result["error"])),
        Some("canceled") => BatchOutcome::Cancelled,
        Some("expired") => BatchOutcome::Expired,
        other => return Err(malformed(config, format!("unknown result type {other:?}"))),
    };
    Ok(BatchResult { id, outcome })
}

/// The error the Messages API would have answered with, from its error body
/// `{"type": "error", "error": {"type": ..., "message": ...}}`.
fn errored(config: &EndpointConfig, error: &Value) -> Error {
    let status = match error["error"]["type"].as_str() {
        Some("invalid_request_error") => 400,
        Some("authentication_error") => 401,
        Some("permission_error") => 403,
        Some("not_found_error") => 404,
        Some("request_too_large") => 413,
        Some("rate_limit_error") => 429,
        Some("overloaded_error") => 529,
        _ => 500,
    };
    Error::from_status(config.name.clone(), status, None, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::endpoint::EndpointPreset;

    fn config() -> EndpointConfig {
        EndpointPreset::Anthropic.config()
    }

    #[test]
    fn every_status_maps() {
        for (status, expected) in [
            ("in_progress", BatchStatus::InProgress),
            ("canceling", BatchStatus::Cancelling),
            ("ended", BatchStatus::Ended),
        ] {
            let value = json!({"id": "b", "processing_status": status});
            assert_eq!(
                batch_from(&config(), &value).unwrap().status,
                expected,
                "{status}"
            );
        }
        assert!(batch_from(&config(), &json!({"id": "b", "processing_status": "new"})).is_err());
    }

    #[test]
    fn counts_add_up_the_five_kinds() {
        let value = json!({"id": "b", "processing_status": "ended", "request_counts": {"processing": 1, "succeeded": 2, "errored": 3, "canceled": 4, "expired": 5}});
        let counts = batch_from(&config(), &value).unwrap().counts;
        assert_eq!((counts.total, counts.succeeded, counts.failed), (15, 2, 12));
    }

    #[test]
    fn an_errored_request_keeps_its_error_kind() {
        let line = r#"{"custom_id":"a","result":{"type":"errored","error":{"type":"error","error":{"type":"invalid_request_error","message":"bad"}}}}"#;
        let outcome = result_from(&config(), line).unwrap().outcome;
        assert!(matches!(
            outcome,
            BatchOutcome::Failed(Error::BadRequest { .. })
        ));
    }
}
