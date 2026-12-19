//! Tool output shortened in what the model sees, and whole in storage.

use freyja::testing::ScriptedModel;
use freyja::{
    Agent, AgentEvent, Context, Decision, Error, GenerateRequest, InMemoryStorage, InputContent,
    Message, Tool, ToolDefinition, ToolFuture,
};
use serde_json::json;
use std::sync::Arc;

/// A tool that returns the text it was asked for, repeated.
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

/// What `Read` returns for `text`: 1,000 bytes for one letter.
fn full(text: &str) -> String {
    text.repeat(1_000)
}

fn note(bytes: usize) -> String {
    format!("[... {bytes} bytes of this tool output left out ...]")
}

/// `full(letter)` under a limit of 100 bytes.
fn cut(letter: &str) -> String {
    let end = letter.repeat(50);
    format!("{end}\n{}\n{end}", note(900))
}

/// A script that reads each of `letters` in its own turn.
fn reads(letters: &[&str]) -> ScriptedModel {
    letters.iter().fold(ScriptedModel::new(), |model, letter| {
        model.tool_call("read", json!({ "text": letter }))
    })
}

fn outputs(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|part| match part {
            InputContent::ToolResult { output, .. } => Some(output.clone()),
            _ => None,
        })
        .collect()
}

fn last_sent(requests: &[GenerateRequest]) -> Vec<String> {
    outputs(&requests.last().expect("a request").messages)
}

#[tokio::test]
async fn a_large_output_is_shortened_for_the_model_and_whole_everywhere_else() {
    let model = Arc::new(reads(&["a"]).text("done"));
    let agent = Agent::new(model.clone())
        .system("be brief")
        .tool(Read)
        .tool_output_limit(100);
    let mut chat = agent.conversation(InMemoryStorage::new());
    let mut seen = Vec::new();
    chat.send("go")
        .stream(|event| {
            if let AgentEvent::ToolResult { output, .. } = event {
                seen.push(output);
            }
        })
        .await
        .expect("answers");

    assert_eq!(last_sent(&model.requests()), [cut("a")]);
    assert_eq!(outputs(chat.storage().messages()), [full("a")]);
    assert_eq!(seen, [full("a")]);
}

#[tokio::test]
async fn an_output_within_the_limit_is_sent_unchanged() {
    for agent in [
        |agent: Agent| agent,
        |agent: Agent| agent.tool_output_limit(1_000),
    ] {
        let model = Arc::new(reads(&["a"]).text("done"));
        agent(Agent::new(model.clone()).tool(Read))
            .ask("go")
            .await
            .expect("answers");
        assert_eq!(last_sent(&model.requests()), [full("a")]);
    }
}

#[tokio::test]
async fn old_outputs_are_shortened_as_newer_ones_arrive() {
    // Keeping no turn still keeps the newest, which the model has not read.
    for keep in [0, 1] {
        let model = Arc::new(reads(&["a", "b", "c"]).text("done"));
        let agent = Agent::new(model.clone())
            .tool(Read)
            .old_tool_output_limit(keep, 0);
        let mut chat = agent.conversation(InMemoryStorage::new());
        chat.send("go").await.expect("answers");

        let sent: Vec<_> = model
            .requests()
            .iter()
            .map(|request| outputs(&request.messages))
            .collect();
        let gone = note(1_000);
        assert_eq!(
            sent,
            [
                vec![],
                vec![full("a")],
                vec![gone.clone(), full("b")],
                vec![gone.clone(), gone, full("c")],
            ]
        );
        assert_eq!(
            outputs(chat.storage().messages()),
            [full("a"), full("b"), full("c")]
        );
    }
}

#[tokio::test]
async fn the_smaller_limit_wins_on_an_old_output() {
    for (every, old) in [(100, 400), (400, 100)] {
        let model = Arc::new(reads(&["a", "b"]).text("done"));
        Agent::new(model.clone())
            .tool(Read)
            .tool_output_limit(every)
            .old_tool_output_limit(1, old)
            .ask("go")
            .await
            .expect("answers");
        assert_eq!(last_sent(&model.requests())[0], cut("a"));
    }
}

#[tokio::test]
async fn stored_output_is_shortened_on_the_next_send_and_on_resume() {
    let down = Error::RateLimit {
        endpoint: "scripted".into(),
        retry_after: None,
        body: "slow down".into(),
    };
    let model = Arc::new(reads(&["a"]).error(down).text("done").text("again"));
    let agent = Agent::new(model.clone()).tool(Read).tool_output_limit(100);
    let mut chat = agent.conversation(InMemoryStorage::new());

    chat.send("go").await.expect_err("the second call fails");
    chat.resume(|_| Decision::Allow).await.expect("answers");
    assert_eq!(last_sent(&model.requests()), [cut("a")]);

    chat.send("more").await.expect("answers");
    assert_eq!(last_sent(&model.requests()), [cut("a")]);
    assert_eq!(outputs(chat.storage().messages()), [full("a")]);
}
