//! One agent calling another through `Agent::into_tool`.

use freyja::testing::ScriptedModel;
use freyja::{
    Agent, Context, GenerateResponse, InMemoryStorage, InputContent, MeteredFuture, OutputContent,
    ResponseStatus, Role, StopReason, Tool, ToolDefinition, ToolFuture, Usage, tool,
};
use serde_json::json;
use std::sync::Arc;

fn usage(total: u64) -> Usage {
    Usage {
        input_tokens: total,
        output_tokens: 0,
        total_tokens: total,
    }
}

fn response(total: u64, status: ResponseStatus, content: OutputContent) -> GenerateResponse {
    GenerateResponse {
        id: "r".into(),
        model: "scripted".into(),
        status,
        content: vec![content],
        usage: Some(usage(total)),
        provider_metadata: None,
    }
}

fn call(name: &str, total: u64, arguments: serde_json::Value) -> GenerateResponse {
    response(
        total,
        ResponseStatus::RequiresAction,
        OutputContent::ToolCall {
            id: "call_1".into(),
            name: name.into(),
            arguments: arguments.to_string(),
        },
    )
}

fn answer(total: u64, text: &str) -> GenerateResponse {
    response(
        total,
        ResponseStatus::Completed,
        OutputContent::Text(text.into()),
    )
}

/// The output of the tool result in the outer model's second request.
fn tool_result(model: &ScriptedModel) -> String {
    let requests = model.requests();
    let last = requests[1].messages.last().expect("a message");
    match &last.content[0] {
        InputContent::ToolResult { output, .. } => output.clone(),
        other => panic!("not a tool result: {other:?}"),
    }
}

fn outer_calling_research() -> Arc<ScriptedModel> {
    Arc::new(
        ScriptedModel::new()
            .respond(call("research", 10, json!({"task": "find it"})))
            .respond(answer(20, "done")),
    )
}

#[tokio::test]
async fn the_inner_agent_answers_the_task_and_its_tokens_count() {
    let outer = outer_calling_research();
    let inner = Arc::new(ScriptedModel::new().respond(answer(100, "findings")));
    let researcher = Agent::new(inner.clone()).into_tool("research", "researches");

    let run = Agent::new(outer.clone())
        .tool(researcher)
        .ask("go")
        .await
        .unwrap();

    assert_eq!(run.answer, "done");
    assert_eq!(run.usage, usage(130));
    assert_eq!(tool_result(&outer), "findings");
    let seen = &inner.requests()[0].messages;
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].role, Role::User);
    assert!(matches!(&seen[0].content[0], InputContent::Text(text) if text == "find it"));
}

struct User(&'static str);

#[tool(description = "says who is asking")]
fn whoami(cx: &Context) -> Result<String, String> {
    cx.get::<User>()
        .map(|user| user.0.to_string())
        .ok_or_else(|| "nobody".to_string())
}

#[tokio::test]
async fn the_context_reaches_the_inner_tools() {
    let outer = outer_calling_research();
    let inner = Arc::new(
        ScriptedModel::new()
            .respond(call("whoami", 1, json!({})))
            .respond(answer(1, "ok")),
    );
    let researcher = Agent::new(inner.clone())
        .tool(whoami)
        .into_tool("research", "researches");
    let mut cx = Context::new();
    cx.insert(User("ada"));
    let agent = Agent::new(outer).tool(researcher);
    let mut chat = agent.conversation(InMemoryStorage::new());

    chat.send_with("go", &cx).await.unwrap();

    let last = inner.requests()[1].messages.last().unwrap().clone();
    assert!(
        matches!(&last.content[0], InputContent::ToolResult { output, .. } if output == "\"ada\"")
    );
}

/// A hand-written tool that reports tokens of its own.
struct Metered;

impl Tool for Metered {
    fn name(&self) -> &str {
        "research"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new("research", "spends tokens")
    }

    fn call<'a>(&'a self, _arguments: &'a str, _cx: &'a Context) -> ToolFuture<'a> {
        Box::pin(async { Ok("plain".to_string()) })
    }

    fn call_metered<'a>(&'a self, _arguments: &'a str, _cx: &'a Context) -> MeteredFuture<'a> {
        Box::pin(async { (Ok("metered".to_string()), Some(usage(7))) })
    }
}

#[tokio::test]
async fn a_hand_written_tool_can_report_usage() {
    let outer = outer_calling_research();
    let run = Agent::new(outer.clone())
        .tool(Metered)
        .ask("go")
        .await
        .unwrap();
    assert_eq!(run.usage, usage(37));
    assert_eq!(tool_result(&outer), "metered");
}

#[tokio::test]
async fn tool_usage_over_the_budget_stops_before_the_next_model_call() {
    let outer = outer_calling_research();
    let researcher = Agent::new(ScriptedModel::new().respond(answer(100, "findings")))
        .into_tool("research", "researches");

    let run = Agent::new(outer.clone())
        .tool(researcher)
        .token_budget(50)
        .ask("go")
        .await
        .unwrap();

    assert_eq!(run.stop, StopReason::OverBudget);
    assert_eq!(run.turns, 1);
    assert_eq!(run.usage, usage(110));
    assert_eq!(outer.requests().len(), 1);
}

#[tokio::test]
async fn an_inner_failure_is_an_error_result() {
    let outer = outer_calling_research();
    let researcher = Agent::new(ScriptedModel::new()).into_tool("research", "researches");

    let run = Agent::new(outer.clone())
        .tool(researcher)
        .ask("go")
        .await
        .unwrap();

    assert_eq!(run.stop, StopReason::Answered);
    assert!(tool_result(&outer).starts_with("error: the research agent failed"));
}

#[tokio::test]
async fn an_inner_run_without_an_answer_is_an_error_and_still_counts() {
    let outer = outer_calling_research();
    let researcher = Agent::new(ScriptedModel::new().respond(call("missing", 40, json!({}))))
        .max_turns(1)
        .into_tool("research", "researches");

    let run = Agent::new(outer.clone())
        .tool(researcher)
        .ask("go")
        .await
        .unwrap();

    assert!(tool_result(&outer).starts_with("error: the research agent stopped without answering"));
    assert_eq!(run.usage, usage(70));
}

#[tokio::test]
async fn arguments_without_a_task_are_an_error_result() {
    let outer = Arc::new(
        ScriptedModel::new()
            .respond(call("research", 1, json!({})))
            .respond(answer(1, "done")),
    );
    let researcher = Agent::new(ScriptedModel::new()).into_tool("research", "researches");

    Agent::new(outer.clone())
        .tool(researcher)
        .ask("go")
        .await
        .unwrap();

    assert!(tool_result(&outer).starts_with("error: invalid arguments"));
}
