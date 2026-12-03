//! OpenAI's batch API: a JSONL file uploaded to `/files`, then `/batches`.

use super::{
    Batch, BatchCounts, BatchOutcome, BatchRequest, BatchResult, BatchStatus, batch_id, body,
    ended, malformed, missing, parse, read_json, to_bytes,
};
use crate::client::Client;
use crate::endpoint::EndpointConfig;
use crate::error::Error;
use reqwest::Method;
use serde_json::{Value, json};

pub(super) async fn submit(
    client: &Client,
    endpoint: &str,
    requests: &[BatchRequest],
) -> Result<Batch, Error> {
    let config = client.config();
    let mut file = Vec::new();
    for request in requests {
        let line = json!({
            "custom_id": request.id,
            "method": "POST",
            "url": endpoint,
            "body": body(config, &request.request)?,
        });
        file.extend(to_bytes(config, &line)?);
        file.push(b'\n');
    }

    let (upload, media_type) = multipart(&file);
    let uploaded = client
        .batch_call(Method::POST, "/files", Some((upload, &media_type)))
        .await?;
    let uploaded = read_json(config, uploaded).await?;
    let file_id = uploaded["id"]
        .as_str()
        .ok_or_else(|| missing(config, "id"))?;

    let create = json!({
        "input_file_id": file_id,
        "endpoint": endpoint,
        "completion_window": "24h",
    });
    let created = client
        .batch_call(
            Method::POST,
            "/batches",
            Some((to_bytes(config, &create)?, "application/json")),
        )
        .await?;
    batch_from(config, &read_json(config, created).await?)
}

/// The batch, and the provider's object it was read from.
pub(super) async fn get(client: &Client, id: &str) -> Result<(Batch, Value), Error> {
    let config = client.config();
    let response = client
        .batch_call(Method::GET, &format!("/batches/{id}"), None)
        .await?;
    let value = read_json(config, response).await?;
    Ok((batch_from(config, &value)?, value))
}

pub(super) async fn cancel(client: &Client, id: &str) -> Result<Batch, Error> {
    let config = client.config();
    let response = client
        .batch_call(Method::POST, &format!("/batches/{id}/cancel"), None)
        .await?;
    batch_from(config, &read_json(config, response).await?)
}

/// Results from the output file and the error file, which holds the requests
/// that failed.
pub(super) async fn results(client: &Client, id: &str) -> Result<Vec<BatchResult>, Error> {
    let config = client.config();
    let (batch, value) = get(client, id).await?;
    ended(config, &batch)?;

    let mut results = Vec::new();
    for field in ["output_file_id", "error_file_id"] {
        let Some(file) = value[field].as_str() else {
            continue;
        };
        let file = batch_id(config, file)?;
        let response = client
            .batch_call(Method::GET, &format!("/files/{file}/content"), None)
            .await?;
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
    }
    Ok(results)
}

fn batch_from(config: &EndpointConfig, value: &Value) -> Result<Batch, Error> {
    let id = value["id"].as_str().ok_or_else(|| missing(config, "id"))?;
    let status = match value["status"].as_str() {
        Some("validating" | "in_progress" | "finalizing") => BatchStatus::InProgress,
        Some("cancelling") => BatchStatus::Cancelling,
        Some("completed" | "expired" | "cancelled") => BatchStatus::Ended,
        Some("failed") => BatchStatus::Failed,
        other => return Err(malformed(config, format!("unknown batch status {other:?}"))),
    };
    let counts = &value["request_counts"];
    let count = |field: &str| counts[field].as_u64().unwrap_or(0);
    Ok(Batch {
        id: id.to_string(),
        status,
        counts: BatchCounts {
            total: count("total"),
            succeeded: count("completed"),
            failed: count("failed"),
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

    let error = &value["error"];
    let outcome = if !error.is_null() {
        match error["code"].as_str() {
            Some("batch_expired") => BatchOutcome::Expired,
            Some("batch_cancelled") => BatchOutcome::Cancelled,
            _ => BatchOutcome::Failed(malformed(
                config,
                format!("the batch failed this request: {error}"),
            )),
        }
    } else {
        let response = &value["response"];
        let status = response["status_code"]
            .as_u64()
            .ok_or_else(|| missing(config, "response.status_code"))?;
        let body = response["body"].to_string();
        if (200..300).contains(&status) {
            match parse(config, &body) {
                Ok(response) => BatchOutcome::Succeeded(response),
                Err(error) => BatchOutcome::Failed(error),
            }
        } else {
            let status = u16::try_from(status).unwrap_or(500);
            BatchOutcome::Failed(Error::from_status(config.name.clone(), status, None, body))
        }
    };
    Ok(BatchResult { id, outcome })
}

/// `file` as a `multipart/form-data` upload with `purpose=batch`, and the
/// media type that names its boundary.
fn multipart(file: &[u8]) -> (Vec<u8>, String) {
    // A boundary must not occur in the content, and request text is the
    // caller's, so take the first candidate the file does not hold.
    let boundary = (0u32..)
        .map(|n| format!("freyja-batch-{n}"))
        .find(|boundary| {
            !file
                .windows(boundary.len())
                .any(|window| window == boundary.as_bytes())
        })
        .expect("a file cannot hold every boundary");

    let mut body = Vec::with_capacity(file.len() + 256);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"purpose\"\r\n\r\nbatch\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"batch.jsonl\"\r\n\
             Content-Type: application/jsonl\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(file);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (body, format!("multipart/form-data; boundary={boundary}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::endpoint::EndpointPreset;

    fn config() -> EndpointConfig {
        EndpointPreset::OpenAi.config()
    }

    #[test]
    fn every_status_maps() {
        for (status, expected) in [
            ("validating", BatchStatus::InProgress),
            ("in_progress", BatchStatus::InProgress),
            ("finalizing", BatchStatus::InProgress),
            ("cancelling", BatchStatus::Cancelling),
            ("completed", BatchStatus::Ended),
            ("expired", BatchStatus::Ended),
            ("cancelled", BatchStatus::Ended),
            ("failed", BatchStatus::Failed),
        ] {
            let batch = batch_from(&config(), &json!({"id": "b", "status": status})).unwrap();
            assert_eq!(batch.status, expected, "{status}");
        }
        assert!(batch_from(&config(), &json!({"id": "b", "status": "new"})).is_err());
    }

    #[test]
    fn counts_come_from_request_counts() {
        let value = json!({"id": "b", "status": "completed", "request_counts": {"total": 3, "completed": 2, "failed": 1}});
        let counts = batch_from(&config(), &value).unwrap().counts;
        assert_eq!((counts.total, counts.succeeded, counts.failed), (3, 2, 1));
    }

    #[test]
    fn expired_and_cancelled_codes_are_their_own_outcomes() {
        let line = |code: &str| {
            format!(
                r#"{{"custom_id":"a","response":null,"error":{{"code":"{code}","message":"m"}}}}"#
            )
        };
        assert!(matches!(
            result_from(&config(), &line("batch_expired"))
                .unwrap()
                .outcome,
            BatchOutcome::Expired
        ));
        assert!(matches!(
            result_from(&config(), &line("batch_cancelled"))
                .unwrap()
                .outcome,
            BatchOutcome::Cancelled
        ));
        assert!(matches!(
            result_from(&config(), &line("other")).unwrap().outcome,
            BatchOutcome::Failed(Error::InvalidResponse { .. })
        ));
    }

    #[test]
    fn the_boundary_avoids_the_files_bytes() {
        let (body, media_type) = multipart(b"freyja-batch-0 is in here");
        assert!(media_type.ends_with("boundary=freyja-batch-1"));
        assert!(body.starts_with(b"--freyja-batch-1\r\n"));
        assert!(body.ends_with(b"\r\n--freyja-batch-1--\r\n"));
    }
}
