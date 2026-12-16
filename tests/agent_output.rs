//! Typed answers from an agent: `ResponseFormat::of` derives the schema,
//! `Agent::response_format` sends it, and `Run::parse` reads the answer back.

use freyja::testing::ScriptedModel;
use freyja::{
    Agent, Error, GenerateResponse, OutputContent, ResponseFormat, ResponseStatus, StopReason,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

/// An invoice found in a text.
#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
struct Invoice {
    /// The invoice number, as printed.
    number: String,
    total_cents: u64,
    customer: Customer,
    note: Option<String>,
}

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
struct Customer {
    name: String,
}

#[derive(Deserialize, JsonSchema)]
struct Wrapper<T> {
    #[allow(dead_code)]
    value: T,
}

const ANSWER: &str = r#"{"number":"42","total_cents":1250,"customer":{"name":"Ana"},"note":null}"#;

#[test]
fn of_derives_a_strict_schema_from_the_type() {
    let ResponseFormat::JsonSchema {
        name,
        schema,
        strict,
    } = ResponseFormat::of::<Invoice>()
    else {
        panic!("a schema format");
    };
    assert_eq!(name, "Invoice");
    assert!(strict);
    assert!(schema.get("$schema").is_none(), "the draft URL is dropped");
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["description"], "An invoice found in a text.");
    assert_eq!(
        schema["properties"]["number"]["description"],
        "The invoice number, as printed."
    );
    let mut required: Vec<&str> = schema["required"]
        .as_array()
        .expect("required")
        .iter()
        .map(|name| name.as_str().expect("a name"))
        .collect();
    required.sort_unstable();
    assert_eq!(required, ["customer", "note", "number", "total_cents"]);
    // The nested type is strict too, wherever schemars put it.
    let customer = schema["$defs"]["Customer"].clone();
    assert_eq!(customer["additionalProperties"], false, "{schema}");
}

#[test]
fn of_gives_a_generic_type_a_name_providers_accept() {
    let ResponseFormat::JsonSchema { name, .. } = ResponseFormat::of::<Wrapper<Invoice>>() else {
        panic!("a schema format");
    };
    assert!(
        name.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
        "{name}"
    );
    assert!(name.len() <= 64, "{name}");
}

#[tokio::test]
async fn an_agent_sends_the_format_and_parses_the_answer() {
    let model = Arc::new(ScriptedModel::new().text(ANSWER));
    let agent = Agent::new(model.clone()).response_format(ResponseFormat::of::<Invoice>());

    let run = agent.ask("Invoice 42, $12.50, for Ana.").await.unwrap();
    let invoice: Invoice = run.parse().unwrap();

    assert_eq!(
        invoice,
        Invoice {
            number: "42".into(),
            total_cents: 1250,
            customer: Customer { name: "Ana".into() },
            note: None,
        }
    );
    assert_eq!(
        model.requests()[0].response_format,
        Some(ResponseFormat::of::<Invoice>())
    );
}

#[tokio::test]
async fn the_format_rides_every_turn_of_a_tool_loop() {
    #[freyja::tool(description = "looks up a customer")]
    fn customer(id: u32) -> String {
        format!("customer {id} is Ana")
    }

    let model = Arc::new(
        ScriptedModel::new()
            .tool_call("customer", json!({"id": 7}))
            .text(ANSWER),
    );
    let agent = Agent::new(model.clone())
        .tool(customer)
        .response_format(ResponseFormat::of::<Invoice>());

    let run = agent.ask("Invoice 42 for customer 7.").await.unwrap();
    assert_eq!(run.turns, 2);
    assert_eq!(run.parse::<Invoice>().unwrap().customer.name, "Ana");
    for request in model.requests() {
        assert_eq!(
            request.response_format,
            Some(ResponseFormat::of::<Invoice>())
        );
    }
}

#[tokio::test]
async fn a_wrong_shape_keeps_the_answer() {
    let agent = Agent::new(ScriptedModel::new().text(r#"{"number":42}"#));
    let run = agent.ask("Extract it.").await.unwrap();

    match run.parse::<Invoice>() {
        Err(Error::OutputMismatch {
            endpoint,
            text,
            truncated,
            ..
        }) => {
            assert_eq!(&*endpoint, "scripted");
            assert_eq!(text, r#"{"number":42}"#);
            assert!(!truncated);
        }
        other => panic!("expected OutputMismatch, got {other:?}"),
    }
}

#[tokio::test]
async fn a_cut_off_answer_says_so() {
    let cut = GenerateResponse::new(
        ResponseStatus::Incomplete,
        vec![OutputContent::Text(r#"{"number":"4"#.into())],
    );
    let agent = Agent::new(ScriptedModel::new().respond(cut));
    let run = agent.ask("Extract it.").await.unwrap();
    assert_eq!(run.stop, StopReason::Incomplete);

    match run.parse::<Invoice>() {
        Err(Error::OutputMismatch { truncated, .. }) => assert!(truncated),
        other => panic!("expected OutputMismatch, got {other:?}"),
    }
}
