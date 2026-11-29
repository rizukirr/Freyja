//! A run that pauses for approval, and resumes from storage.

use freyja::testing::ScriptedModel;
use freyja::{
    Agent, AgentEvent, Context, Decision, GenerateResponse, InMemoryStorage, InputContent,
    JsonlStorage, MeteredFuture, OutputContent, PendingCall, ResponseStatus, StopReason, Tool,
    ToolChoice, ToolDefinition, ToolFuture, Usage,
};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A tool that counts its runs and optionally reports tokens of its own.
struct Act {
    name: &'static str,
    runs: Arc<AtomicUsize>,
    tokens: u64,
}

impl Act {
    fn new(name: &'static str) -> (Self, Arc<AtomicUsize>) {
        let runs = Arc::new(AtomicUsize::new(0));
        let tool = Self {
            name,
            runs: runs.clone(),
            tokens: 0,
        };
        (tool, runs)
    }
}

impl Tool for Act {
    fn name(&self) -> &str {
        self.name
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new(self.name, "acts")
    }

    fn call<'a>(&'a self, _arguments: &'a str, _cx: &'a Context) -> ToolFuture<'a> {
        Box::pin(async move {
            self.runs.fetch_add(1, Ordering::SeqCst);
            Ok("done".to_string())
        })
    }

    fn call_metered<'a>(&'a self, arguments: &'a str, cx: &'a Context) -> MeteredFuture<'a> {
        Box::pin(async move {
            let result = self.call(arguments, cx).await;
            let usage = (self.tokens > 0).then_some(Usage {
                input_tokens: self.tokens,
                output_tokens: 0,
                total_tokens: self.tokens,
            });
            (result, usage)
        })
    }
}

fn response(status: ResponseStatus, content: Vec<OutputContent>, total: u64) -> GenerateResponse {
    GenerateResponse {
        id: "r".into(),
        model: "scripted".into(),
        status,
        content,
        usage: (total > 0).then_some(Usage {
            input_tokens: total,
            output_tokens: 0,
            total_tokens: total,
        }),
        provider_metadata: None,
    }
}

fn call(id: &str, name: &str, arguments: &str) -> OutputContent {
    OutputContent::ToolCall {
        id: id.into(),
        name: name.into(),
        arguments: arguments.into(),
    }
}

fn calls(contents: Vec<OutputContent>, total: u64) -> GenerateResponse {
    response(ResponseStatus::RequiresAction, contents, total)
}

fn answer(text: &str, total: u64) -> GenerateResponse {
    response(
        ResponseStatus::Completed,
        vec![OutputContent::Text(text.into())],
        total,
    )
}

/// Every tool result in the model's `index`th request, as `(id, output)`.
fn results(model: &ScriptedModel, index: usize) -> Vec<(String, String)> {
    model.requests()[index]
        .messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|content| match content {
            InputContent::ToolResult {
                call_id, output, ..
            } => Some((call_id.clone(), output.clone())),
            _ => None,
        })
        .collect()
}

fn ask_all() -> impl Fn(&str, &str, &Context) -> Decision + Send + Sync + 'static {
    |_, _, _| Decision::Ask
}

/// A model that asks for two calls to `act`, then answers.
fn two_calls() -> Arc<ScriptedModel> {
    Arc::new(
        ScriptedModel::new()
            .respond(calls(
                vec![call("a", "act", "{\"n\":1}"), call("b", "act", "{\"n\":2}")],
                0,
            ))
            .respond(answer("finished", 0)),
    )
}

#[tokio::test]
async fn an_ask_pauses_the_turn_before_any_tool_runs() {
    let model = two_calls();
    let (tool, runs) = Act::new("act");
    let evaluated = Arc::new(AtomicUsize::new(0));
    let seen = evaluated.clone();
    let agent = Agent::new(model.clone()).tool(tool).guard(move |_, _, _| {
        // The first call is allowed and the second is asked about.
        if seen.fetch_add(1, Ordering::SeqCst) == 0 {
            Decision::Allow
        } else {
            Decision::Ask
        }
    });
    let mut chat = agent.conversation(InMemoryStorage::new());

    let run = chat.send("go").await.unwrap();

    assert_eq!(run.stop, StopReason::Paused);
    assert_eq!(run.turns, 1);
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    assert_eq!(evaluated.load(Ordering::SeqCst), 2);
    let pending = chat.pending().await.unwrap();
    let expected: Vec<(&str, &str, &str)> =
        vec![("a", "act", "{\"n\":1}"), ("b", "act", "{\"n\":2}")];
    let got: Vec<(&str, &str, &str)> = pending
        .iter()
        .map(|c| (c.id.as_str(), c.name.as_str(), c.arguments.as_str()))
        .collect();
    assert_eq!(got, expected);
}

#[tokio::test]
async fn resume_allow_runs_the_tools_and_the_model_continues() {
    let model = two_calls();
    let (tool, runs) = Act::new("act");
    let agent = Agent::new(model.clone()).tool(tool).guard(ask_all());
    let mut chat = agent.conversation(InMemoryStorage::new());
    chat.send("go").await.unwrap();

    let run = chat.resume(|_| Decision::Allow).await.unwrap();

    assert_eq!(run.stop, StopReason::Answered);
    assert_eq!(run.answer, "finished");
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    assert_eq!(
        results(&model, 1),
        vec![("a".into(), "done".into()), ("b".into(), "done".into())]
    );
    assert!(chat.pending().await.unwrap().is_empty());
}

#[tokio::test]
async fn resume_does_not_force_a_tool_call_again() {
    let model = Arc::new(
        ScriptedModel::new()
            .respond(calls(vec![call("a", "act", "{}")], 0))
            .respond(calls(vec![call("b", "act", "{}")], 0))
            .respond(answer("finished", 0)),
    );
    let (tool, _) = Act::new("act");
    let agent = Agent::new(model.clone())
        .tool(tool)
        .tool_choice(ToolChoice::Required)
        .guard(ask_all());
    let mut chat = agent.conversation(InMemoryStorage::new());
    chat.send("go").await.unwrap();
    // The first resume pauses again on the second call, and the next one answers.
    let paused = chat.resume(|_| Decision::Allow).await.unwrap();
    assert_eq!(paused.stop, StopReason::Paused);
    let run = chat.resume(|_| Decision::Allow).await.unwrap();
    assert_eq!(run.stop, StopReason::Answered);

    let choices: Vec<_> = model
        .requests()
        .iter()
        .map(|r| r.tool_choice.clone())
        .collect();
    assert_eq!(
        choices,
        vec![
            Some(ToolChoice::Required),
            Some(ToolChoice::Auto),
            Some(ToolChoice::Auto)
        ]
    );
}

#[tokio::test]
async fn resume_deny_tells_the_model_why() {
    let model = two_calls();
    let (tool, runs) = Act::new("act");
    let agent = Agent::new(model.clone()).tool(tool).guard(ask_all());
    let mut chat = agent.conversation(InMemoryStorage::new());
    chat.send("go").await.unwrap();

    chat.resume(|_| Decision::Deny("no".into())).await.unwrap();

    assert_eq!(runs.load(Ordering::SeqCst), 0);
    let outputs: Vec<String> = results(&model, 1).into_iter().map(|(_, o)| o).collect();
    assert_eq!(outputs, vec!["denied: no", "denied: no"]);
}

#[tokio::test]
async fn resume_asks_only_about_calls_the_guard_did_not_deny() {
    let model = two_calls();
    let (tool, runs) = Act::new("act");
    let agent = Agent::new(model.clone())
        .tool(tool)
        .guard(|_, arguments, _| {
            if arguments.contains('1') {
                Decision::Deny("guarded".into())
            } else {
                Decision::Ask
            }
        });
    let mut chat = agent.conversation(InMemoryStorage::new());
    assert_eq!(chat.send("go").await.unwrap().stop, StopReason::Paused);

    let mut asked: Vec<PendingCall> = Vec::new();
    chat.resume(|call| {
        asked.push(call.clone());
        Decision::Allow
    })
    .await
    .unwrap();

    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].id, "b");
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(
        results(&model, 1),
        vec![
            ("a".into(), "denied: guarded".into()),
            ("b".into(), "done".into())
        ]
    );
}

#[tokio::test]
async fn resume_that_asks_again_leaves_everything_waiting() {
    let model = two_calls();
    let (tool, runs) = Act::new("act");
    let agent = Agent::new(model.clone()).tool(tool).guard(ask_all());
    let mut chat = agent.conversation(InMemoryStorage::new());
    chat.send("go").await.unwrap();

    let run = chat.resume(|_| Decision::Ask).await.unwrap();

    assert_eq!(run.stop, StopReason::Paused);
    assert_eq!(run.turns, 0);
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    assert_eq!(chat.pending().await.unwrap().len(), 2);
    assert_eq!(model.requests().len(), 1);
}

#[tokio::test]
async fn a_failed_model_call_after_resume_does_not_run_the_tools_twice() {
    let model = Arc::new(ScriptedModel::new().respond(calls(vec![call("a", "act", "{}")], 0)));
    let (tool, runs) = Act::new("act");
    let agent = Agent::new(model).tool(tool).guard(ask_all());
    let mut chat = agent.conversation(InMemoryStorage::new());
    chat.send("go").await.unwrap();

    assert!(chat.resume(|_| Decision::Allow).await.is_err());
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert!(chat.pending().await.unwrap().is_empty());

    assert!(chat.resume(|_| Decision::Allow).await.is_err());
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn resume_with_nothing_waiting_errs() {
    let agent = Agent::new(ScriptedModel::new());
    let mut chat = agent.conversation(InMemoryStorage::new());
    assert!(chat.resume(|_| Decision::Allow).await.is_err());
}

#[tokio::test]
async fn sending_instead_abandons_the_waiting_calls() {
    let model = Arc::new(
        ScriptedModel::new()
            .respond(calls(vec![call("a", "act", "{}")], 0))
            .respond(answer("ok", 0)),
    );
    let (tool, runs) = Act::new("act");
    let agent = Agent::new(model.clone()).tool(tool).guard(ask_all());
    let mut chat = agent.conversation(InMemoryStorage::new());
    chat.send("go").await.unwrap();

    let run = chat.send("never mind").await.unwrap();

    assert_eq!(run.stop, StopReason::Answered);
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    let has_call = model.requests()[1]
        .messages
        .iter()
        .flat_map(|message| message.content.iter())
        .any(|content| matches!(content, InputContent::ToolCall { .. }));
    assert!(!has_call);
}

#[tokio::test]
async fn a_paused_conversation_resumes_from_a_reopened_file() {
    let path = std::env::temp_dir().join(format!("freyja-approval-{}.jsonl", std::process::id()));
    let _ = std::fs::remove_file(&path);

    let (tool, runs) = Act::new("act");
    let first = Agent::new(Arc::new(
        ScriptedModel::new().respond(calls(vec![call("a", "act", "{}")], 0)),
    ))
    .tool(tool)
    .guard(ask_all());
    let mut chat = first.conversation(JsonlStorage::open(&path).unwrap());
    assert_eq!(chat.send("go").await.unwrap().stop, StopReason::Paused);
    drop(chat);

    let (tool, second_runs) = Act::new("act");
    let second = Agent::new(ScriptedModel::new().text("finished")).tool(tool);
    let mut chat = second.conversation(JsonlStorage::open(&path).unwrap());
    let run = chat.resume(|_| Decision::Allow).await.unwrap();
    let _ = std::fs::remove_file(&path);

    assert_eq!(run.stop, StopReason::Answered);
    assert_eq!(run.answer, "finished");
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    assert_eq!(second_runs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn resume_streaming_reports_the_resumed_results() {
    let model = Arc::new(
        ScriptedModel::new()
            .respond(calls(vec![call("a", "act", "{}")], 0))
            .respond(answer("finished", 0)),
    );
    let (tool, _) = Act::new("act");
    let agent = Agent::new(model).tool(tool).guard(ask_all());
    let mut chat = agent.conversation(InMemoryStorage::new());
    chat.send("go").await.unwrap();

    let mut events = Vec::new();
    chat.resume_streaming(|_| Decision::Allow, |event| events.push(event))
        .await
        .unwrap();

    assert!(events.contains(&AgentEvent::ToolResult {
        id: "a".into(),
        name: "act".into(),
        output: "done".into(),
    }));
}

#[test]
fn resume_is_send() {
    fn assert_send<T: Send>(_: T) {}
    let agent = Agent::new(ScriptedModel::new());
    let mut chat = agent.conversation(InMemoryStorage::new());
    assert_send(chat.resume(|_| Decision::Allow));
}

#[tokio::test]
async fn a_sub_agent_that_asks_reaches_the_outer_model_as_an_error() {
    let inner = Agent::new(ScriptedModel::new().respond(calls(vec![call("x", "act", "{}")], 0)))
        .guard(ask_all());
    let outer = Arc::new(
        ScriptedModel::new()
            .respond(calls(
                vec![call("r", "research", &json!({"task": "go"}).to_string())],
                0,
            ))
            .respond(answer("done", 0)),
    );

    let run = Agent::new(outer.clone())
        .tool(inner.into_tool("research", "researches"))
        .ask("go")
        .await
        .unwrap();

    assert_eq!(run.stop, StopReason::Answered);
    let output = &results(&outer, 1)[0].1;
    assert!(output.starts_with("error:"), "{output}");
}

#[tokio::test]
async fn tool_tokens_on_resume_count_against_the_budget() {
    // Counted in the run's usage.
    let model = Arc::new(
        ScriptedModel::new()
            .respond(calls(vec![call("a", "act", "{}")], 5))
            .respond(answer("finished", 5)),
    );
    let (mut tool, _) = Act::new("act");
    tool.tokens = 50;
    let agent = Agent::new(model)
        .tool(tool)
        .guard(ask_all())
        .token_budget(100);
    let mut chat = agent.conversation(InMemoryStorage::new());
    chat.send("go").await.unwrap();
    let run = chat.resume(|_| Decision::Allow).await.unwrap();
    assert_eq!(run.stop, StopReason::Answered);
    assert_eq!(run.usage.total_tokens, 55);

    // Over budget: the run ends with no further model call.
    let model = Arc::new(
        ScriptedModel::new()
            .respond(calls(vec![call("a", "act", "{}")], 5))
            .respond(answer("never", 5)),
    );
    let (mut tool, runs) = Act::new("act");
    tool.tokens = 50;
    let agent = Agent::new(model.clone())
        .tool(tool)
        .guard(ask_all())
        .token_budget(40);
    let mut chat = agent.conversation(InMemoryStorage::new());
    chat.send("go").await.unwrap();
    let run = chat.resume(|_| Decision::Allow).await.unwrap();
    assert_eq!(run.stop, StopReason::OverBudget);
    assert_eq!(run.usage.total_tokens, 50);
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(model.requests().len(), 1);
}
