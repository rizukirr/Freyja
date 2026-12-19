//! What a streaming caller hears about each tool call, and when.

use freyja::testing::ScriptedModel;
use freyja::{
    Agent, AgentEvent, Cancel, Context, Conversation, Decision, Flow, GenerateResponse, Hook,
    InMemoryStorage, InputContent, OutputContent, ResponseStatus, StopReason, Tool, ToolCall,
    ToolDefinition, ToolFuture,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What happened, in order, written by the callback and by the tools.
type Log = Arc<Mutex<Vec<String>>>;

/// Logs that it runs, then answers with its name, once `gate` opens if it has
/// one.
struct Step {
    name: &'static str,
    log: Log,
    gate: Option<Cancel>,
}

impl Tool for Step {
    fn name(&self) -> &str {
        self.name
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new(self.name, "a step")
    }

    fn call<'a>(&'a self, _arguments: &'a str, _cx: &'a Context) -> ToolFuture<'a> {
        Box::pin(async move {
            self.log.lock().unwrap().push(format!("run {}", self.name));
            if let Some(gate) = &self.gate {
                gate.cancelled().await;
            }
            Ok(format!("{} output", self.name))
        })
    }
}

fn step(name: &'static str, log: &Log) -> Step {
    Step {
        name,
        log: log.clone(),
        gate: None,
    }
}

/// A model that asks for `names` in one turn, then answers.
fn asks_for(names: &[&str]) -> ScriptedModel {
    let calls = names
        .iter()
        .map(|name| OutputContent::ToolCall {
            id: format!("id-{name}"),
            name: name.to_string(),
            arguments: format!("{{\"for\":\"{name}\"}}"),
        })
        .collect();
    ScriptedModel::new()
        .respond(GenerateResponse::new(ResponseStatus::RequiresAction, calls))
        .text("done")
}

/// The line the log keeps for a tool event.
fn line(event: &AgentEvent) -> Option<String> {
    match event {
        AgentEvent::ToolStart {
            id,
            name,
            arguments,
        } => Some(format!("start {id} {name} {arguments}")),
        AgentEvent::ToolResult { id, name, output } => Some(format!("finish {id} {name} {output}")),
        _ => None,
    }
}

/// Sends "go" and returns the log, with the callback's lines in it.
async fn heard(
    chat: &mut Conversation<InMemoryStorage>,
    log: &Log,
    cx: &Context,
) -> (StopReason, Vec<String>) {
    let run = chat
        .send("go")
        .context(cx)
        .stream(|event| log.lock().unwrap().extend(line(&event)))
        .await
        .expect("run");
    (run.stop, log.lock().unwrap().clone())
}

#[tokio::test]
async fn a_start_comes_before_the_tool_runs_and_a_finish_after() {
    let log = Log::default();
    let agent = Agent::new(asks_for(&["a"])).tool(step("a", &log));
    let mut chat = agent.conversation(InMemoryStorage::new());

    let (_, log) = heard(&mut chat, &log, &Context::new()).await;

    assert_eq!(
        log,
        [
            r#"start id-a a {"for":"a"}"#,
            "run a",
            "finish id-a a a output"
        ]
    );
}

#[tokio::test]
async fn a_finish_does_not_wait_for_a_slower_tool() {
    let log = Log::default();
    let gate = Cancel::new();
    let slow = Step {
        gate: Some(gate.clone()),
        ..step("slow", &log)
    };
    let agent = Agent::new(asks_for(&["slow", "fast"]))
        .tool(slow)
        .tool(step("fast", &log));
    let mut chat = agent.conversation(InMemoryStorage::new());

    let mut finished = Vec::new();
    // The slow tool ends only once the fast one was reported, so a late event
    // would hang here.
    let run = chat.send("go").stream(|event| {
        if let AgentEvent::ToolResult { name, .. } = event {
            if name == "fast" {
                gate.cancel("the fast tool was reported");
            }
            finished.push(name);
        }
    });
    tokio::time::timeout(Duration::from_secs(10), run)
        .await
        .expect("the fast result arrives while the slow tool runs")
        .expect("run");

    assert_eq!(finished, ["fast", "slow"]);
    let stored: Vec<&str> = chat
        .storage()
        .messages()
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|content| match content {
            InputContent::ToolResult { output, .. } => Some(output.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(stored, ["slow output", "fast output"]);
}

#[tokio::test]
async fn a_call_that_runs_no_tool_only_finishes() {
    /// Stops the run at every tool call.
    struct Halt;
    impl Hook for Halt {
        fn before_tool(&self, _call: &ToolCall, _cx: &Context) -> Flow {
            Flow::Stop("halt".into())
        }
    }
    /// Trips the cancel in the context once the model has answered.
    struct Trip;
    impl Hook for Trip {
        fn after_model(&self, _: &GenerateResponse, _: Duration, cx: &Context) -> Flow {
            if let Some(cancel) = cx.get::<Cancel>() {
                cancel.cancel("enough");
            }
            Flow::Continue
        }
    }

    let log = Log::default();
    let agent = || Agent::new(asks_for(&["a"])).tool(step("a", &log));
    let cases = [
        (
            agent().guard(|_, _| Decision::Deny("no".into())),
            "finish id-a a denied: no",
        ),
        (agent().hook(Halt), "finish id-a a stopped: halt"),
        (agent().hook(Trip), "finish id-a a stopped: enough"),
        (
            Agent::new(asks_for(&["b"])).tool(step("a", &log)),
            "finish id-b b error: unknown tool 'b'",
        ),
    ];

    for (agent, expected) in cases {
        log.lock().unwrap().clear();
        let mut cx = Context::new();
        cx.insert(Cancel::new());
        let mut chat = agent.conversation(InMemoryStorage::new());
        let (_, log) = heard(&mut chat, &log, &cx).await;
        assert_eq!(log, [expected]);
    }
}

#[tokio::test]
async fn a_resumed_call_is_reported_the_same_way() {
    let log = Log::default();
    let agent = Agent::new(asks_for(&["a"]))
        .tool(step("a", &log))
        .guard(|_, _| Decision::Ask);
    let mut chat = agent.conversation(InMemoryStorage::new());
    let (stop, before) = heard(&mut chat, &log, &Context::new()).await;
    assert_eq!(stop, StopReason::Paused);
    assert!(before.is_empty(), "{before:?}");

    chat.resume(|_| Decision::Allow)
        .stream(|event| log.lock().unwrap().extend(line(&event)))
        .await
        .expect("resume");

    assert_eq!(
        *log.lock().unwrap(),
        [
            r#"start id-a a {"for":"a"}"#,
            "run a",
            "finish id-a a a output"
        ]
    );
}
