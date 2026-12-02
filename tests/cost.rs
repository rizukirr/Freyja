//! A money budget shared by every run in a request.

use freyja::testing::ScriptedModel;
use freyja::{
    Agent, Context, Cost, GenerateResponse, InMemoryStorage, OutputContent, ResponseStatus,
    StopReason, Usage,
};
use std::sync::Arc;

fn reply(model: &str, content: OutputContent, status: ResponseStatus) -> GenerateResponse {
    let mut response = GenerateResponse::new(status, vec![content]);
    response.model = model.into();
    // One million input tokens, so a price per million is the charge.
    response.usage = Some(Usage::new(1_000_000, 0));
    response
}

fn text(model: &str) -> GenerateResponse {
    reply(
        model,
        OutputContent::Text("done".into()),
        ResponseStatus::Completed,
    )
}

fn call(model: &str, name: &str, arguments: &str) -> GenerateResponse {
    reply(
        model,
        OutputContent::ToolCall {
            id: "1".into(),
            name: name.into(),
            arguments: arguments.into(),
        },
        ResponseStatus::RequiresAction,
    )
}

fn scripted(responses: Vec<GenerateResponse>) -> Arc<ScriptedModel> {
    Arc::new(
        responses
            .into_iter()
            .fold(ScriptedModel::new(), |m, r| m.respond(r)),
    )
}

fn context(cost: &Cost) -> Context {
    let mut cx = Context::new();
    cx.insert(cost.clone());
    cx
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

#[test]
fn the_longest_matching_model_id_sets_the_price() {
    let cost = Cost::per_million(10.0, 0.0)
        .model("gpt-5", 2.0, 0.0)
        .model("gpt-5-nano", 1.0, 0.0);
    cost.charge("gpt-5-nano-2025-08-07", &Usage::new(1_000_000, 0));
    assert!(close(cost.spent(), 1.0));
    cost.charge("gpt-5.6-sol", &Usage::new(1_000_000, 0));
    assert!(close(cost.spent(), 3.0));
    cost.charge("claude-opus-5", &Usage::new(1_000_000, 0));
    assert!(close(cost.spent(), 13.0));
}

#[test]
fn output_tokens_use_the_output_price() {
    let cost = Cost::per_million(1.0, 4.0);
    cost.charge("m", &Usage::new(500_000, 250_000));
    assert!(close(cost.spent(), 1.5));
}

#[test]
fn clones_share_one_total_and_a_limit_is_optional() {
    let cost = Cost::per_million(1.0, 0.0);
    let other = cost.clone();
    other.charge("m", &Usage::new(2_000_000, 0));
    assert!(close(cost.spent(), 2.0));
    assert_eq!(cost.remaining(), None);
    assert!(!cost.is_spent());

    let capped = Cost::per_million(1.0, 0.0).limit(1.5);
    capped.charge("m", &Usage::new(1_000_000, 0));
    assert!(close(capped.remaining().unwrap(), 0.5));
    capped.charge("m", &Usage::new(1_000_000, 0));
    assert!(capped.is_spent());
    assert_eq!(capped.remaining(), Some(0.0));
}

#[tokio::test]
async fn a_run_charges_by_the_reported_model_and_stops_at_the_limit() {
    let model = scripted(vec![call("cheap-1", "noop", "{}"), text("never")]);
    let cost = Cost::per_million(100.0, 0.0)
        .model("cheap", 1.0, 0.0)
        .limit(1.0);
    let run = Agent::new(model.clone())
        .conversation(InMemoryStorage::new())
        .send("go")
        .context(&context(&cost))
        .await
        .unwrap();

    assert!(close(cost.spent(), 1.0));
    assert_eq!(run.stop, StopReason::OverBudget);
    assert_eq!(model.requests().len(), 1);
}

#[tokio::test]
async fn a_spent_limit_stops_before_any_call() {
    let model = scripted(vec![text("m")]);
    let cost = Cost::per_million(1.0, 0.0).limit(1.0);
    cost.charge("m", &Usage::new(1_000_000, 0));
    let run = Agent::new(model.clone())
        .ask("go")
        .context(&context(&cost))
        .await
        .unwrap();

    assert_eq!(run.stop, StopReason::OverBudget);
    assert!(model.requests().is_empty());
}

#[tokio::test]
async fn a_helper_on_another_model_charges_the_same_cost() {
    let helper_model = scripted(vec![text("pricey-2")]);
    let helper = Agent::new(helper_model.clone()).into_tool("research", "Researches");
    let main_model = scripted(vec![
        call("cheap-1", "research", r#"{"task":"find"}"#),
        text("cheap-1"),
    ]);
    let cost = Cost::per_million(0.0, 0.0)
        .model("cheap", 1.0, 0.0)
        .model("pricey", 5.0, 0.0);
    let run = Agent::new(main_model.clone())
        .tool(helper)
        .ask("go")
        .context(&context(&cost))
        .await
        .unwrap();

    assert_eq!(run.stop, StopReason::Answered);
    assert!(close(cost.spent(), 7.0));
}
