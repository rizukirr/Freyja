//! Every batch method against a scripted server, reading what was sent.

mod common;

use freyja::{
    BatchOutcome, BatchRequest, BatchStatus, Client, Dialect, Error, GenerateRequest, Message, Role,
};

fn http(status: &str, body: &str) -> &'static str {
    Box::leak(
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_boxed_str(),
    )
}

/// A body sent in the given pieces with chunked transfer encoding.
fn chunked(parts: &[&str]) -> &'static str {
    let mut response = String::from(
        "HTTP/1.1 200 OK\r\nContent-Type: application/jsonl\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
    );
    for part in parts {
        response.push_str(&format!("{:x}\r\n{part}\r\n", part.len()));
    }
    response.push_str("0\r\n\r\n");
    Box::leak(response.into_boxed_str())
}

fn hi(id: &str) -> BatchRequest {
    BatchRequest::new(
        id,
        GenerateRequest::new()
            .model("m")
            .message(Message::text(Role::User, "hi")),
    )
}

const RESPONSE: &str = r#"{"id":"resp_1","model":"m","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"hi"}]}]}"#;
const MESSAGE: &str = r#"{"id":"msg_1","type":"message","role":"assistant","model":"m","stop_reason":"end_turn","content":[{"type":"text","text":"hi"}],"usage":{"input_tokens":5,"output_tokens":1}}"#;

/// `serve` drops the blank line between head and body, so the body starts at the first line beginning with `{`.
fn request_body(head: &str) -> &str {
    head.find("\n{").map_or("", |at| &head[at + 1..])
}

#[tokio::test]
async fn openai_uploads_a_jsonl_file_then_creates_the_batch() {
    let (base, sent) = common::serve(&[
        http("200 OK", r#"{"id":"file-1"}"#),
        http(
            "200 OK",
            r#"{"id":"batch_1","status":"validating","request_counts":{"total":2,"completed":0,"failed":0}}"#,
        ),
    ]);
    let client = Client::new(Dialect::OpenAiResponses, base)
        .api_key("key")
        .label("openai");
    let batch = client.submit_batch(&[hi("a"), hi("b")]).await.unwrap();
    assert_eq!(batch.id, "batch_1");
    assert_eq!(batch.status, BatchStatus::InProgress);

    let upload = sent.recv().unwrap();
    assert!(upload.starts_with("POST /files "));
    assert!(upload.contains("multipart/form-data; boundary="));
    assert!(upload.contains("name=\"purpose\"\r\n\r\nbatch"));
    let lines: Vec<serde_json::Value> = request_body(&upload)
        .lines()
        .filter(|line| line.starts_with('{'))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["custom_id"], "a");
    assert_eq!(lines[0]["method"], "POST");
    assert_eq!(lines[0]["url"], "/v1/responses");
    assert_eq!(lines[0]["body"]["model"], "m");

    let create = sent.recv().unwrap();
    assert!(create.starts_with("POST /batches "));
    let create: serde_json::Value = serde_json::from_str(request_body(&create)).unwrap();
    assert_eq!(create["input_file_id"], "file-1");
    assert_eq!(create["endpoint"], "/v1/responses");
    assert_eq!(create["completion_window"], "24h");
}

#[tokio::test]
async fn openai_chat_lines_post_to_chat_completions() {
    let (base, sent) = common::serve(&[
        http("200 OK", r#"{"id":"file-1"}"#),
        http("200 OK", r#"{"id":"batch_1","status":"validating"}"#),
    ]);
    let client = Client::new(Dialect::OpenAiChat, base)
        .api_key("key")
        .label("openai");
    client.submit_batch(&[hi("a")]).await.unwrap();
    let upload = sent.recv().unwrap();
    assert!(upload.contains(r#""url":"/v1/chat/completions""#));
}

#[tokio::test]
async fn openai_results_read_both_files_across_chunks() {
    let output = format!(
        r#"{{"custom_id":"a","response":{{"status_code":200,"body":{RESPONSE}}},"error":null}}"#
    );
    let (head, tail) = output.split_at(output.len() / 2);
    let tail = format!("{tail}\n");
    let failed = r#"{"custom_id":"b","response":{"status_code":400,"body":{"error":{"message":"bad"}}},"error":null}
{"custom_id":"c","response":null,"error":{"code":"batch_expired","message":"late"}}
"#;
    let (base, sent) = common::serve(&[
        http(
            "200 OK",
            r#"{"id":"batch_1","status":"completed","output_file_id":"file-out","error_file_id":"file-err"}"#,
        ),
        chunked(&[head, &tail]),
        chunked(&[failed]),
    ]);
    let client = Client::new(Dialect::OpenAiResponses, base)
        .api_key("key")
        .label("openai");
    let results = client.batch_results("batch_1").await.unwrap();

    assert!(sent.recv().unwrap().starts_with("GET /batches/batch_1 "));
    assert!(
        sent.recv()
            .unwrap()
            .starts_with("GET /files/file-out/content ")
    );
    assert!(
        sent.recv()
            .unwrap()
            .starts_with("GET /files/file-err/content ")
    );
    assert_eq!(results.len(), 3);
    let BatchOutcome::Succeeded(response) = &results[0].outcome else {
        panic!("{:?}", results[0].outcome)
    };
    assert_eq!(response.output_text(), "hi");
    assert!(matches!(
        results[1].outcome,
        BatchOutcome::Failed(Error::BadRequest { .. })
    ));
    assert!(matches!(results[2].outcome, BatchOutcome::Expired));
}

#[tokio::test]
async fn a_parsed_batch_response_equals_what_generate_returns() {
    let wrapped = format!(
        r#"{{"custom_id":"a","response":{{"status_code":200,"body":{RESPONSE}}},"error":null}}"#
    );
    let (base, _sent) = common::serve(&[
        http("200 OK", RESPONSE),
        http(
            "200 OK",
            r#"{"id":"batch_1","status":"completed","output_file_id":"f"}"#,
        ),
        chunked(&[&format!("{wrapped}\n")]),
    ]);
    let client = Client::new(Dialect::OpenAiResponses, base)
        .api_key("key")
        .label("openai");
    let direct = client.generate(&hi("a").request).await.unwrap();
    let results = client.batch_results("batch_1").await.unwrap();
    let BatchOutcome::Succeeded(batched) = &results[0].outcome else {
        panic!("{:?}", results[0].outcome)
    };
    assert_eq!(*batched, direct);
}

#[tokio::test]
async fn anthropic_posts_requests_with_params() {
    let (base, sent) = common::serve(&[http(
        "200 OK",
        r#"{"id":"msgbatch_1","processing_status":"in_progress","request_counts":{"processing":1,"succeeded":0,"errored":0,"canceled":0,"expired":0}}"#,
    )]);
    let client = Client::new(Dialect::Anthropic, base)
        .api_key("key")
        .label("anthropic");
    let batch = client.submit_batch(&[hi("a")]).await.unwrap();
    assert_eq!(batch.id, "msgbatch_1");
    assert_eq!(batch.counts.total, 1);

    let head = sent.recv().unwrap();
    assert!(head.starts_with("POST /messages/batches "));
    let body: serde_json::Value = serde_json::from_str(request_body(&head)).unwrap();
    assert_eq!(body["requests"][0]["custom_id"], "a");
    assert_eq!(body["requests"][0]["params"]["model"], "m");
    assert_eq!(body["requests"][0]["params"]["messages"][0]["role"], "user");
}

#[tokio::test]
async fn anthropic_results_map_every_outcome() {
    let lines = format!(
        "{}\n{}\n{}\n{}\n",
        format_args!(r#"{{"custom_id":"a","result":{{"type":"succeeded","message":{MESSAGE}}}}}"#),
        r#"{"custom_id":"b","result":{"type":"errored","error":{"type":"error","error":{"type":"rate_limit_error","message":"slow"}}}}"#,
        r#"{"custom_id":"c","result":{"type":"canceled"}}"#,
        r#"{"custom_id":"d","result":{"type":"expired"}}"#,
    );
    let (base, sent) = common::serve(&[
        http(
            "200 OK",
            r#"{"id":"msgbatch_1","processing_status":"ended"}"#,
        ),
        chunked(&[&lines]),
    ]);
    let client = Client::new(Dialect::Anthropic, base)
        .api_key("key")
        .label("anthropic");
    let results = client.batch_results("msgbatch_1").await.unwrap();

    assert!(
        sent.recv()
            .unwrap()
            .starts_with("GET /messages/batches/msgbatch_1 ")
    );
    assert!(
        sent.recv()
            .unwrap()
            .starts_with("GET /messages/batches/msgbatch_1/results ")
    );
    let ids: Vec<&str> = results.iter().map(|result| result.id.as_str()).collect();
    assert_eq!(ids, ["a", "b", "c", "d"]);
    let BatchOutcome::Succeeded(response) = &results[0].outcome else {
        panic!("{:?}", results[0].outcome)
    };
    assert_eq!(response.output_text(), "hi");
    assert!(matches!(
        results[1].outcome,
        BatchOutcome::Failed(Error::RateLimit { .. })
    ));
    assert!(matches!(results[2].outcome, BatchOutcome::Cancelled));
    assert!(matches!(results[3].outcome, BatchOutcome::Expired));
}

#[tokio::test]
async fn results_before_the_batch_ends_are_refused() {
    let (base, _sent) = common::serve(&[http(
        "200 OK",
        r#"{"id":"msgbatch_1","processing_status":"in_progress"}"#,
    )]);
    let client = Client::new(Dialect::Anthropic, base)
        .api_key("key")
        .label("anthropic");
    let error = client.batch_results("msgbatch_1").await.unwrap_err();
    assert!(matches!(error, Error::InvalidRequest { .. }));
}

#[tokio::test]
async fn cancel_posts_to_each_providers_cancel_path() {
    let (base, sent) = common::serve(&[
        http("200 OK", r#"{"id":"batch_1","status":"cancelling"}"#),
        http(
            "200 OK",
            r#"{"id":"msgbatch_1","processing_status":"canceling"}"#,
        ),
    ]);
    let openai = Client::new(Dialect::OpenAiResponses, base.clone())
        .api_key("key")
        .label("openai");
    let anthropic = Client::new(Dialect::Anthropic, base)
        .api_key("key")
        .label("anthropic");
    assert_eq!(
        openai.cancel_batch("batch_1").await.unwrap().status,
        BatchStatus::Cancelling
    );
    assert_eq!(
        anthropic.cancel_batch("msgbatch_1").await.unwrap().status,
        BatchStatus::Cancelling
    );
    assert!(
        sent.recv()
            .unwrap()
            .starts_with("POST /batches/batch_1/cancel ")
    );
    assert!(
        sent.recv()
            .unwrap()
            .starts_with("POST /messages/batches/msgbatch_1/cancel ")
    );
}

#[tokio::test]
async fn a_rate_limited_status_check_is_a_rate_limit() {
    let (base, _sent) = common::serve(&[http(
        "429 Too Many Requests",
        r#"{"error":{"message":"slow down"}}"#,
    )]);
    let client = Client::new(Dialect::Anthropic, base)
        .api_key("key")
        .label("anthropic");
    assert!(matches!(
        client.batch("msgbatch_1").await.unwrap_err(),
        Error::RateLimit { .. }
    ));
}

#[tokio::test]
async fn nothing_is_sent_for_a_batch_that_cannot_go() {
    let (base, sent) = common::serve(&[]);
    let anthropic = Client::new(Dialect::Anthropic, base.clone())
        .api_key("key")
        .label("anthropic");
    let gemini = Client::new(Dialect::Gemini, base)
        .api_key("key")
        .label("gemini");

    assert!(matches!(
        anthropic.submit_batch(&[]).await.unwrap_err(),
        Error::InvalidRequest { .. }
    ));
    assert!(matches!(
        anthropic
            .submit_batch(&[hi("a"), hi("a")])
            .await
            .unwrap_err(),
        Error::InvalidRequest { .. }
    ));
    assert!(matches!(
        anthropic
            .submit_batch(&[hi("no spaces")])
            .await
            .unwrap_err(),
        Error::InvalidRequest { .. }
    ));
    assert!(matches!(
        anthropic.batch("../files").await.unwrap_err(),
        Error::InvalidRequest { .. }
    ));
    let continued = GenerateRequest::new()
        .model("m")
        .message(Message::text(Role::User, "hi"))
        .previous_response_id("resp_1");
    let refused = anthropic
        .submit_batch(&[BatchRequest::new("a", continued)])
        .await;
    assert!(matches!(
        refused.unwrap_err(),
        Error::UnsupportedCapability { .. }
    ));
    assert!(matches!(
        gemini.submit_batch(&[hi("a")]).await.unwrap_err(),
        Error::UnsupportedCapability { .. }
    ));
    assert!(sent.try_recv().is_err());
}

#[tokio::test]
async fn extra_body_fields_reach_the_batch_params() {
    let (base, sent) = common::serve(&[http(
        "200 OK",
        r#"{"id":"msgbatch_1","processing_status":"in_progress"}"#,
    )]);
    let client = Client::new(Dialect::Anthropic, base)
        .api_key("key")
        .label("anthropic");
    let request = hi("a").request.extra_for(
        Dialect::Anthropic,
        serde_json::json!({"metadata": {"user_id": "u-1"}}),
    );
    client
        .submit_batch(&[BatchRequest::new("a", request)])
        .await
        .unwrap();
    let head = sent.recv().unwrap();
    let body: serde_json::Value = serde_json::from_str(request_body(&head)).unwrap();
    assert_eq!(body["requests"][0]["params"]["metadata"]["user_id"], "u-1");
}
