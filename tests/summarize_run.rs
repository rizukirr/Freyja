//! Older steps of a run summarized once its requests get close to a limit.

use freyja::testing::ScriptedModel;
use freyja::{
    Agent, Budget, Cancel, Context, Cost, Decision, Error, GenerateRequest, GenerateResponse,
    InMemoryStorage, InputContent, Message, Model, ModelFuture, Role, StopReason, Summarizer, Tool,
    ToolDefinition, ToolFuture, Window,
};
use serde_json::json;
use std::sync::Arc;

/// A tool that returns 400 bytes of the letter it was asked for.
struct Read;

impl Tool for Read {
    fn name(&self) -> &str {
        "read"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new("read", "reads")
    }

    fn call<'a>(&'a self, arguments: &'a str, _cx: &'a Context) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments: serde_json::Value = serde_json::from_str(arguments).expect("JSON");
            Ok(full(arguments["text"].as_str().unwrap_or_default()))
        })
    }
}

fn full(letter: &str) -> String {
    letter.repeat(400)
}

const LIMIT: u64 = 1_000;

/// A script that reads each letter in its own turn, reporting `tokens` each.
fn reads(steps: &[(&str, u64)]) -> ScriptedModel {
    steps
        .iter()
        .fold(ScriptedModel::new(), |model, (letter, tokens)| {
            model
                .tool_call("read", json!({ "text": letter }))
                .usage(*tokens, 0)
        })
}

fn agent(model: &Arc<ScriptedModel>, summaries: &Arc<ScriptedModel>) -> Agent {
    Agent::new(model.clone())
        .system("be brief")
        .tool(Read)
        .summarize_at(LIMIT, Summarizer::new(summaries.clone()))
}

fn summary(text: &str) -> Message {
    Message::text(
        Role::User,
        format!("Summary of the earlier conversation:\n\n{text}"),
    )
}

/// Every tool output in a request, in order.
fn outputs(request: &GenerateRequest) -> Vec<String> {
    request
        .messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|part| match part {
            InputContent::ToolResult { output, .. } => Some(output.clone()),
            _ => None,
        })
        .collect()
}

/// The text a summarizer was given.
fn asked(request: &GenerateRequest) -> String {
    match &request.messages[1].content[0] {
        InputContent::Text(text) => text.clone(),
        other => panic!("not text: {other:?}"),
    }
}

#[tokio::test]
async fn older_steps_become_a_summary_and_storage_keeps_them() {
    let model = Arc::new(reads(&[("a", 100), ("b", 200), ("c", 950)]).text("done"));
    let summaries = Arc::new(ScriptedModel::new().text("read a and b"));
    let mut chat = agent(&model, &summaries).conversation(InMemoryStorage::new());
    let run = chat.send("the task").await.expect("answers");
    assert_eq!((run.answer.as_str(), run.turns), ("done", 4));

    let requests = model.requests();
    assert_eq!(outputs(&requests[2]), [full("a"), full("b")]);
    let last = &requests[3];
    assert_eq!(
        last.messages[..3],
        [
            Message::text(Role::System, "be brief"),
            Message::text(Role::User, "the task"),
            summary("read a and b"),
        ]
    );
    assert_eq!(last.messages.len(), 5);
    assert_eq!(outputs(last), [full("c")]);

    assert_eq!(summaries.requests().len(), 1);
    let given = asked(&summaries.requests()[0]);
    assert!(given.contains(&full("a")) && given.contains(&full("b")));
    assert!(!given.contains(&full("c")));

    let stored = chat.storage().messages();
    assert_eq!(stored.len(), 8);
    assert!(!stored.contains(&summary("read a and b")));
    let kept = GenerateRequest::new().messages(stored.to_vec());
    assert_eq!(outputs(&kept), [full("a"), full("b"), full("c")]);
}

#[tokio::test]
async fn below_the_limit_nothing_is_summarized() {
    // The last result adds about 100 tokens to the 850 reported.
    let model = Arc::new(reads(&[("a", 100), ("b", 850)]).text("done"));
    let summaries = Arc::new(ScriptedModel::new());
    agent(&model, &summaries).ask("go").await.expect("answers");
    assert!(summaries.requests().is_empty());
}

#[tokio::test]
async fn without_reported_usage_the_size_is_estimated() {
    let letters = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"];
    let script = letters.iter().fold(ScriptedModel::new(), |model, letter| {
        model.tool_call("read", json!({ "text": letter }))
    });
    let model = Arc::new(script.text("done"));
    let summaries = Arc::new(ScriptedModel::new().text("read a few"));
    let run = agent(&model, &summaries).max_turns(20).ask("go").await;
    assert_eq!(run.expect("answers").answer, "done");
    assert_eq!(summaries.requests().len(), 1);
}

#[tokio::test]
async fn a_second_summary_builds_on_the_first() {
    let steps = [("a", 100), ("b", 950), ("c", 300), ("d", 950)];
    let model = Arc::new(reads(&steps).text("done"));
    let summaries = Arc::new(ScriptedModel::new().text("first").text("second"));
    agent(&model, &summaries).ask("go").await.expect("answers");

    let given = asked(&summaries.requests()[1]);
    assert!(given.contains("Summary of the earlier conversation:\n\nfirst"));
    assert!(given.contains(&full("c")));
    assert!(!given.contains(&full("a")) && !given.contains(&full("d")));
    let requests = model.requests();
    let last = requests.last().expect("a request");
    assert!(last.messages.contains(&summary("second")));
    assert!(!last.messages.contains(&summary("first")));
}

#[tokio::test]
async fn the_next_send_and_a_resume_reuse_the_summary() {
    let model = Arc::new(
        reads(&[("a", 100), ("b", 950)])
            .error(Error::InvalidResponse {
                endpoint: "scripted".into(),
                message: "down".into(),
            })
            .text("done")
            .text("again"),
    );
    let summaries = Arc::new(ScriptedModel::new().text("read a"));
    let agent = agent(&model, &summaries);
    let mut storage = InMemoryStorage::new();
    let failed = agent.conversation(&mut storage).send("the task").await;
    assert!(failed.is_err());

    // A new conversation, so only what storage holds is left.
    let mut chat = agent.conversation(&mut storage);
    chat.resume(|_| Decision::Allow).await.expect("resumes");
    chat.send("more").await.expect("answers");

    let requests = model.requests();
    assert_eq!(requests[3].messages, requests[2].messages);
    let next = &requests[4].messages;
    assert_eq!(next[1], summary("read a"));
    assert_eq!(next.last(), Some(&Message::text(Role::User, "more")));
    assert_eq!(outputs(&requests[4]), [full("b")]);
    assert_eq!(summaries.requests().len(), 1);
}

#[tokio::test]
async fn a_storage_without_state_keeps_the_summary_in_the_conversation() {
    let model = Arc::new(reads(&[("a", 100), ("b", 950)]).text("done").text("again"));
    let summaries = Arc::new(ScriptedModel::new().text("read a"));
    let mut chat = agent(&model, &summaries).conversation(Vec::new());
    chat.send("the task").await.expect("answers");
    chat.send("more").await.expect("answers");
    assert!(model.requests()[3].messages.contains(&summary("read a")));
    assert_eq!(summaries.requests().len(), 1);

    chat.clear().await.expect("clears");
    assert!(chat.storage().is_empty());
}

#[tokio::test]
async fn with_a_memory_the_summary_lasts_for_the_run() {
    let model = Arc::new(reads(&[("a", 100), ("b", 950)]).text("done").text("again"));
    let summaries = Arc::new(ScriptedModel::new().text("read a"));
    let agent = agent(&model, &summaries).memory(Window::last(50));
    let mut chat = agent.conversation(InMemoryStorage::new());
    chat.send("the task").await.expect("answers");
    chat.send("more").await.expect("answers");
    let requests = model.requests();
    assert!(requests[2].messages.contains(&summary("read a")));
    assert_eq!(outputs(&requests[3]), [full("a"), full("b")]);
}

#[tokio::test]
async fn the_summary_is_charged_to_the_run() {
    let model = Arc::new(reads(&[("a", 100), ("b", 950)]).text("done"));
    let summaries = Arc::new(ScriptedModel::new().text("read a").usage(70, 7));
    let budget = Budget::tokens(1_000_000);
    let cost = Cost::per_million(0.0, 1.0);
    let mut cx = Context::new();
    cx.insert(budget.clone());
    cx.insert(cost.clone());
    let run = agent(&model, &summaries).ask("go").context(&cx).await;
    assert_eq!(run.expect("answers").usage.total_tokens, 1_127);
    assert_eq!(budget.spent(), 1_127);
    assert!((cost.spent() - 7e-6).abs() < 1e-12);
}

#[tokio::test]
async fn a_summary_that_spends_the_budget_ends_the_run() {
    let model = Arc::new(reads(&[("a", 100), ("b", 950)]).text("done"));
    let summaries = Arc::new(ScriptedModel::new().text("read a").usage(70, 7));
    let agent = agent(&model, &summaries).token_budget(1_100);
    let run = agent.ask("go").await.expect("stops");
    assert_eq!((run.stop, run.turns), (StopReason::OverBudget, 2));
    assert_eq!(model.requests().len(), 2);
}

/// A model that trips `0` and then never answers.
struct Stuck(Cancel);

impl Model for Stuck {
    fn name(&self) -> &str {
        "stuck"
    }

    fn generate<'a>(&'a self, _request: &'a GenerateRequest) -> ModelFuture<'a, GenerateResponse> {
        self.0.cancel("enough");
        Box::pin(std::future::pending())
    }
}

#[tokio::test]
async fn a_cancel_during_the_summary_stops_the_run() {
    let model = Arc::new(reads(&[("a", 100), ("b", 950)]).text("done"));
    let cancel = Cancel::new();
    let mut cx = Context::new();
    cx.insert(cancel.clone());
    let run = Agent::new(model.clone())
        .tool(Read)
        .summarize_at(LIMIT, Summarizer::new(Stuck(cancel)))
        .ask("go")
        .context(&cx)
        .await
        .expect("stops");
    assert_eq!(run.stop, StopReason::Stopped("enough".into()));
    assert_eq!(model.requests().len(), 2);
}

#[tokio::test]
async fn a_failed_summary_is_tried_again_and_the_run_goes_on() {
    let model = Arc::new(reads(&[("a", 100), ("b", 950), ("c", 960)]).text("done"));
    // An empty summary is refused, and its usage still counts.
    let summaries = Arc::new(ScriptedModel::new().text("").usage(5, 0).text("read both"));
    let run = agent(&model, &summaries).ask("go").await.expect("answers");
    assert_eq!(run.answer, "done");
    assert_eq!(run.usage.total_tokens, 100 + 950 + 960 + 5);

    let requests = model.requests();
    assert_eq!(outputs(&requests[2]), [full("a"), full("b")]);
    assert_eq!(outputs(&requests[3]), [full("c")]);
    assert!(requests[3].messages.contains(&summary("read both")));
}
