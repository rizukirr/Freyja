//! A stop signal shared by every run in a request.

use freyja::testing::ScriptedModel;
use freyja::{
    Agent, Cancel, Context, Decision, GenerateRequest, GenerateResponse, InMemoryStorage, Message,
    Model, ModelFuture, OutputContent, ResponseStatus, StopReason, Tool, ToolDefinition,
    ToolFuture,
};
use std::sync::Arc;
use std::time::Duration;

fn text(text: &str) -> GenerateResponse {
    GenerateResponse::new(
        ResponseStatus::Completed,
        vec![OutputContent::Text(text.into())],
    )
}

fn call(id: &str, name: &str, arguments: &str) -> GenerateResponse {
    GenerateResponse::new(
        ResponseStatus::RequiresAction,
        vec![OutputContent::ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: arguments.into(),
        }],
    )
}

fn scripted(responses: Vec<GenerateResponse>) -> Arc<ScriptedModel> {
    Arc::new(
        responses
            .into_iter()
            .fold(ScriptedModel::new(), |m, r| m.respond(r)),
    )
}

fn context(cancel: &Cancel) -> Context {
    let mut cx = Context::new();
    cx.insert(cancel.clone());
    cx
}

/// A model whose calls never finish.
struct Hanging;

impl Model for Hanging {
    fn name(&self) -> &str {
        "hanging"
    }

    fn generate<'a>(&'a self, _request: &'a GenerateRequest) -> ModelFuture<'a, GenerateResponse> {
        Box::pin(std::future::pending())
    }
}

/// A tool that trips the signal in its context and still finishes.
struct Stopper;

impl Tool for Stopper {
    fn name(&self) -> &str {
        "stopper"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new("stopper", "stops the request")
    }

    fn call<'a>(&'a self, _arguments: &'a str, cx: &'a Context) -> ToolFuture<'a> {
        Box::pin(async move {
            if let Some(cancel) = cx.get::<Cancel>() {
                cancel.cancel("stop now");
            }
            Ok("finished".to_string())
        })
    }
}

#[test]
fn clones_share_the_signal_and_keep_the_first_reason() {
    let cancel = Cancel::new();
    let other = cancel.clone();
    assert!(!cancel.is_cancelled());
    other.cancel("first");
    cancel.cancel("second");
    assert!(cancel.is_cancelled());
    assert_eq!(cancel.reason().as_deref(), Some("first"));
}

#[tokio::test]
async fn cancelled_waits_for_the_signal() {
    let cancel = Cancel::new();
    let waiting = tokio::spawn(cancel.cancelled());
    tokio::time::sleep(Duration::from_millis(10)).await;
    cancel.cancel("done");
    assert_eq!(waiting.await.unwrap(), "done");
}

#[tokio::test]
async fn a_cancelled_request_makes_no_call() {
    let model = scripted(vec![text("never")]);
    let cancel = Cancel::new();
    cancel.cancel("too late");
    let run = Agent::new(model.clone())
        .conversation(InMemoryStorage::new())
        .send("hi")
        .context(&context(&cancel))
        .await
        .unwrap();

    assert_eq!(run.stop, StopReason::Stopped("too late".into()));
    assert!(model.requests().is_empty());
}

#[tokio::test]
async fn a_model_call_in_progress_is_dropped() {
    let cancel = Cancel::new();
    let cx = context(&cancel);
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        trigger.cancel("user pressed stop");
    });
    let mut conversation = Agent::new(Arc::new(Hanging)).conversation(InMemoryStorage::new());
    let run = conversation.send("hi").context(&cx).await.unwrap();

    assert_eq!(run.stop, StopReason::Stopped("user pressed stop".into()));
    assert_eq!(run.turns, 0);
}

#[tokio::test]
async fn a_streaming_call_in_progress_is_dropped() {
    let cancel = Cancel::new();
    let cx = context(&cancel);
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        trigger.cancel("timeout");
    });
    let run = Agent::new(Arc::new(Hanging))
        .conversation(InMemoryStorage::new())
        .send("hi")
        .context(&cx)
        .stream(|_| {})
        .await
        .unwrap();

    assert_eq!(run.stop, StopReason::Stopped("timeout".into()));
}

#[tokio::test]
async fn a_running_tool_finishes_and_the_run_stops_after_it() {
    let model = scripted(vec![call("1", "stopper", "{}"), text("never")]);
    let cancel = Cancel::new();
    let mut conversation = Agent::new(model.clone())
        .tool(Stopper)
        .conversation(InMemoryStorage::new());
    let run = conversation
        .send("go")
        .context(&context(&cancel))
        .await
        .unwrap();

    assert_eq!(run.stop, StopReason::Stopped("stop now".into()));
    assert_eq!(model.requests().len(), 1);
    let last = conversation.storage().messages().last().unwrap();
    assert_eq!(last, &Message::tool_result("1", "finished"));
}

#[tokio::test]
async fn a_tool_not_yet_started_does_not_run() {
    let model = scripted(vec![call("1", "stopper", "{}"), text("never")]);
    let cancel = Cancel::new();
    let cx = context(&cancel);
    let mut conversation = Agent::new(model.clone())
        .tool(Stopper)
        .guard(|_, _| Decision::Ask)
        .conversation(InMemoryStorage::new());
    let run = conversation.send("go").context(&cx).await.unwrap();
    assert_eq!(run.stop, StopReason::Paused);

    cancel.cancel("halt");
    let run = conversation
        .resume(|_| Decision::Allow)
        .context(&cx)
        .await
        .unwrap();

    assert_eq!(run.stop, StopReason::Stopped("halt".into()));
    assert_eq!(model.requests().len(), 1);
    let last = conversation.storage().messages().last().unwrap();
    assert_eq!(last, &Message::tool_result("1", "stopped: halt"));
}

#[tokio::test]
async fn a_helper_that_cancels_stops_the_main_agent() {
    let helper_model = scripted(vec![call("1", "stopper", "{}"), text("never")]);
    let helper = Agent::new(helper_model.clone())
        .tool(Stopper)
        .into_tool("research", "Researches");
    let main_model = scripted(vec![
        call("1", "research", r#"{"task":"find"}"#),
        text("never"),
    ]);
    let cancel = Cancel::new();
    let run = Agent::new(main_model.clone())
        .tool(helper)
        .conversation(InMemoryStorage::new())
        .send("go")
        .context(&context(&cancel))
        .await
        .unwrap();

    assert_eq!(run.stop, StopReason::Stopped("stop now".into()));
    assert_eq!(main_model.requests().len(), 1);
    assert_eq!(helper_model.requests().len(), 1);
}

#[tokio::test]
async fn an_ask_with_a_context_hands_it_to_the_run() {
    let model = scripted(vec![text("never")]);
    let cancel = Cancel::new();
    cancel.cancel("before start");
    let run = Agent::new(model.clone())
        .ask("hi")
        .context(&context(&cancel))
        .await
        .unwrap();

    assert_eq!(run.stop, StopReason::Stopped("before start".into()));
    assert!(model.requests().is_empty());
}
