//! `ScriptedModel` from outside the crate, with no network.

use freyja::testing::ScriptedModel;
use freyja::{
    Agent, Error, GenerateRequest, GenerateResponse, InMemoryStorage, InputContent, Model,
    OutputContent, ResponseStatus, Role, tool,
};
use serde_json::json;
use std::sync::Arc;

#[tool(description = "adds two numbers together")]
fn add(a: i64, b: i64) -> i64 {
    a + b
}

fn add_then_answer() -> ScriptedModel {
    ScriptedModel::new()
        .tool_call("add", json!({"a": 1, "b": 2}))
        .text("3")
}

#[tokio::test]
async fn an_agent_runs_a_tool_call_and_answers_from_the_script() {
    let run = Agent::new(add_then_answer())
        .tool(add)
        .ask("add 1 and 2")
        .await
        .expect("run");

    assert_eq!(run.answer, "3");
    assert_eq!(run.turns, 2);
}

#[tokio::test]
async fn every_request_is_recorded_and_the_second_carries_the_tool_result() {
    let model = Arc::new(add_then_answer());
    Agent::new(model.clone())
        .tool(add)
        .ask("add 1 and 2")
        .await
        .expect("run");

    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    let last = requests[1].messages.last().expect("a message");
    assert_eq!(last.role, Role::Tool);
    assert!(matches!(
        &last.content[0],
        InputContent::ToolResult { output, .. } if output == "3"
    ));
}

#[tokio::test]
async fn a_streaming_run_answers_the_same() {
    let agent = Agent::new(add_then_answer()).tool(add);
    let mut chat = agent.conversation(InMemoryStorage::new());

    let run = chat
        .send("add 1 and 2")
        .stream(|_event| {})
        .await
        .expect("run");

    assert_eq!(run.answer, "3");
}

#[tokio::test]
async fn text_returns_a_completed_answer() {
    let model = ScriptedModel::new().text("hi");
    let response = model
        .generate(&GenerateRequest::default())
        .await
        .expect("a response");

    assert_eq!(response.status, ResponseStatus::Completed);
    assert_eq!(response.output_text(), "hi");
}

#[tokio::test]
async fn tool_call_returns_one_call_with_a_unique_id() {
    let model = ScriptedModel::new()
        .tool_call("add", json!({"a": 1}))
        .tool_call("add", json!({"a": 2}));
    let request = GenerateRequest::default();
    let first = model.generate(&request).await.expect("a response");
    let second = model.generate(&request).await.expect("a response");

    assert_eq!(first.status, ResponseStatus::RequiresAction);
    let calls: Vec<_> = first.tool_calls().collect();
    assert_eq!(calls.len(), 1);
    let (id, name, arguments) = calls[0];
    assert_eq!(name, "add");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(arguments).expect("json"),
        json!({"a": 1})
    );
    let (second_id, _, _) = second.tool_calls().next().expect("a call");
    assert_ne!(id, second_id);
}

#[tokio::test]
async fn respond_returns_the_response_as_given() {
    let mut given = GenerateResponse::new(
        ResponseStatus::Incomplete,
        vec![OutputContent::Text("cut".into())],
    );
    given.id = "mine".into();
    given.model = "m".into();
    let model = ScriptedModel::new().respond(given.clone());

    let response = model
        .generate(&GenerateRequest::default())
        .await
        .expect("a response");

    assert_eq!(response, given);
}

#[tokio::test]
async fn an_empty_script_returns_invalid_response() {
    let error = ScriptedModel::new()
        .generate(&GenerateRequest::default())
        .await
        .expect_err("the script is empty");

    assert!(matches!(
        error,
        Error::InvalidResponse { ref message, .. } if message.contains("ran out")
    ));
}

#[tokio::test]
async fn a_scripted_error_fails_that_call_and_the_script_goes_on() {
    let model = ScriptedModel::new()
        .error(Error::RateLimit {
            endpoint: "scripted".into(),
            retry_after: Some(std::time::Duration::from_secs(2)),
            body: "slow down".into(),
        })
        .text("hi");
    let agent = Agent::new(model);
    let error = agent.ask("hi").await.unwrap_err();
    assert!(error.is_retryable(), "{error}");
    assert_eq!(error.retry_after(), Some(std::time::Duration::from_secs(2)));
    assert_eq!(agent.ask("hi").await.unwrap().answer, "hi");
}

#[tokio::test]
async fn usage_applies_to_the_response_added_last() {
    let model = ScriptedModel::new()
        .tool_call("add", json!({"a": 1, "b": 2}))
        .usage(100, 10)
        .text("3")
        .usage(120, 5);
    let run = Agent::new(model).tool(add).ask("hi").await.unwrap();
    assert_eq!(run.usage.input_tokens, 220);
    assert_eq!(run.usage.output_tokens, 15);
}

#[test]
#[should_panic(expected = "usage applies to the response added last")]
fn usage_with_nothing_added_panics() {
    let _ = ScriptedModel::new().usage(1, 1);
}
