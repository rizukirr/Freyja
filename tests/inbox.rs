//! Messages sent to a conversation while it runs.

use freyja::testing::ScriptedModel;
use freyja::{
    Agent, Budget, Cancel, Context, Decision, Error, Flow, GenerateRequest, Hook, InMemoryStorage,
    Inbox, InputContent, Message, Role, StopReason, Summarizer, Team, Tool, ToolDefinition,
    ToolFuture, Window,
};
use serde_json::json;
use std::sync::Arc;

/// Sends the text it is called with to the inbox in its context.
struct Tell;

impl Tool for Tell {
    fn name(&self) -> &str {
        "tell"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new("tell", "tells")
    }

    fn call<'a>(&'a self, arguments: &'a str, cx: &'a Context) -> ToolFuture<'a> {
        Box::pin(async move {
            let text: String = serde_json::from_str(arguments).expect("a string");
            if let (Some(inbox), false) = (cx.get::<Inbox>(), text.is_empty()) {
                inbox.send(text);
            }
            Ok("told".to_string())
        })
    }
}

/// Sends a message during the first model call.
struct Interrupt;

impl Hook for Interrupt {
    fn before_model(&self, request: &GenerateRequest, cx: &Context) -> Flow {
        if request.messages.len() == 1 {
            cx.get::<Inbox>().expect("an inbox").send("wait");
        }
        Flow::Continue
    }
}

fn down() -> Error {
    Error::RateLimit {
        endpoint: "scripted".into(),
        retry_after: None,
        body: "slow down".into(),
    }
}

fn context(inbox: &Inbox) -> Context {
    let mut cx = Context::new();
    cx.insert(inbox.clone());
    cx
}

/// Each message as its text, its tool's output, or `call`.
fn texts(messages: &[Message]) -> Vec<&str> {
    messages
        .iter()
        .map(|message| match &message.content[0] {
            InputContent::Text(text) => text.as_str(),
            InputContent::ToolResult { output, .. } => output.as_str(),
            _ => "call",
        })
        .collect()
}

#[tokio::test]
async fn a_message_sent_during_a_tool_is_in_the_next_request() {
    let model = Arc::new(
        ScriptedModel::new()
            .tool_call("tell", json!("use the parser"))
            .text("ok"),
    );
    let agent = Agent::new(model.clone()).system("be brief").tool(Tell);
    let mut chat = agent.conversation(InMemoryStorage::new());
    let cx = context(&chat.inbox());

    let run = chat.send("go").context(&cx).await.unwrap();

    assert_eq!(run.answer, "ok");
    assert_eq!(
        texts(&model.requests()[1].messages),
        ["be brief", "go", "call", "told", "use the parser"]
    );
    assert_eq!(
        texts(chat.storage().messages()),
        ["go", "call", "told", "use the parser", "ok"]
    );
}

#[tokio::test]
async fn a_message_sent_while_the_model_answers_keeps_the_run_going() {
    let model = Arc::new(ScriptedModel::new().text("first").text("second"));
    let agent = Agent::new(model.clone()).hook(Interrupt);
    let mut chat = agent.conversation(InMemoryStorage::new());
    let cx = context(&chat.inbox());

    let run = chat.send("go").context(&cx).await.unwrap();

    assert_eq!((run.answer.as_str(), run.turns), ("second", 2));
    assert_eq!(
        texts(&model.requests()[1].messages),
        ["go", "first", "wait"]
    );
}

#[tokio::test]
async fn follow_ups_wait_for_an_answer_and_go_one_at_a_time() {
    let model = Arc::new(
        ScriptedModel::new()
            .tool_call("tell", json!("now"))
            .text("a")
            .text("b")
            .text("c"),
    );
    let agent = Agent::new(model.clone()).tool(Tell);
    let mut chat = agent.conversation(InMemoryStorage::new());
    let inbox = chat.inbox();
    inbox.follow_up("one");
    inbox.follow_up("two");
    let cx = context(&inbox);

    let run = chat.send("go").context(&cx).await.unwrap();

    assert_eq!(run.stop, StopReason::Answered);
    assert_eq!((run.answer.as_str(), run.turns), ("c", 4));
    let requests = model.requests();
    assert_eq!(
        texts(&requests[1].messages),
        ["go", "call", "told", "now"],
        "a sent message goes before a follow-up"
    );
    assert_eq!(texts(&requests[2].messages)[4..], ["a", "one"]);
    assert_eq!(texts(&requests[3].messages)[6..], ["b", "two"]);
}

#[tokio::test]
async fn a_delivered_message_survives_the_request_that_carried_it() {
    let model = Arc::new(
        ScriptedModel::new()
            .tool_call("tell", json!("careful"))
            .error(down())
            .text("ok"),
    );
    let agent = Agent::new(model.clone()).tool(Tell);
    let mut chat = agent.conversation(InMemoryStorage::new());
    let cx = context(&chat.inbox());

    assert!(chat.send("go").context(&cx).await.is_err());

    assert_eq!(
        texts(chat.storage().messages()),
        ["go", "call", "told", "careful"]
    );
    assert!(chat.unfinished().await.unwrap());
    chat.resume(|_| Decision::Allow).await.unwrap();
    assert_eq!(
        texts(&model.requests()[2].messages),
        ["go", "call", "told", "careful"]
    );
}

#[tokio::test]
async fn an_answer_on_the_last_turn_leaves_the_follow_up_queued() {
    let agent = Agent::new(ScriptedModel::new().text("done")).max_turns(1);
    let mut chat = agent.conversation(InMemoryStorage::new());
    let inbox = chat.inbox();
    inbox.follow_up("next");

    let run = chat.send("go").await.unwrap();

    assert_eq!(run.stop, StopReason::Answered);
    assert_eq!(run.answer, "done");
    assert_eq!(texts(&inbox.take()), ["next"]);
    assert!(inbox.take().is_empty());
}

#[tokio::test]
async fn a_run_that_stops_early_delivers_nothing() {
    let cancel = Cancel::new();
    cancel.cancel("stop");
    let mut cancelled = Context::new();
    cancelled.insert(cancel);
    let mut broke = Context::new();
    broke.insert(Budget::tokens(0));

    for cx in [cancelled, broke] {
        let model = Arc::new(ScriptedModel::new());
        let mut chat = Agent::new(model.clone()).conversation(InMemoryStorage::new());
        let inbox = chat.inbox();
        chat.send("go").context(&cx).await.unwrap();
        inbox.follow_up("later");
        inbox.send("sooner");

        chat.resume(|_| Decision::Allow).context(&cx).await.unwrap();

        assert!(model.requests().is_empty());
        assert_eq!(texts(&inbox.take()), ["sooner", "later"]);
    }
}

#[tokio::test]
async fn a_cancel_during_the_answer_still_returns_it() {
    struct CancelAfter;
    impl Hook for CancelAfter {
        fn after_model(
            &self,
            _response: &freyja::GenerateResponse,
            _elapsed: std::time::Duration,
            cx: &Context,
        ) -> Flow {
            cx.get::<Cancel>().expect("a cancel").cancel("enough");
            Flow::Continue
        }
    }
    let agent = Agent::new(ScriptedModel::new().text("done")).hook(CancelAfter);
    let mut chat = agent.conversation(InMemoryStorage::new());
    let inbox = chat.inbox();
    inbox.follow_up("next");
    let mut cx = Context::new();
    cx.insert(Cancel::new());

    let run = chat.send("go").context(&cx).await.unwrap();

    assert_eq!(run.answer, "done");
    assert_eq!(texts(&inbox.take()), ["next"]);
}

#[tokio::test]
async fn messages_left_over_go_ahead_of_the_next_send() {
    let model = Arc::new(
        ScriptedModel::new()
            .text("hello")
            .error(down())
            .text("both"),
    );
    // A window this small must not drop them either.
    let agent = Agent::new(model.clone()).memory(Window::last(1));
    let mut chat = agent.conversation(InMemoryStorage::new());
    let inbox = chat.inbox();
    chat.send("hi").await.unwrap();
    inbox.send("one");
    inbox.send("two");

    assert!(chat.send("three").await.is_err());

    assert_eq!(
        texts(&model.requests()[1].messages),
        ["hello", "one", "two", "three"]
    );
    assert_eq!(
        texts(chat.storage().messages()),
        ["hi", "hello", "one", "two"],
        "the failed message is not stored, so it can be sent again"
    );
    assert!(inbox.take().is_empty());
}

#[tokio::test]
async fn a_message_does_not_come_between_a_call_and_its_result() {
    let model = Arc::new(
        ScriptedModel::new()
            .tool_call("tell", json!(""))
            .text("ok")
            .text("noted"),
    );
    let agent = Agent::new(model.clone())
        .tool(Tell)
        .guard(|_, _| Decision::Ask);
    let mut chat = agent.conversation(InMemoryStorage::new());
    let paused = chat.send("go").await.unwrap();
    assert_eq!(paused.stop, StopReason::Paused);
    let id = chat.pending().await.unwrap()[0].id.clone();
    chat.inbox().send("hurry");

    let run = chat
        .send(Message::tool_result(id, "by hand"))
        .await
        .unwrap();

    assert_eq!(run.answer, "noted");
    let requests = model.requests();
    assert_eq!(texts(&requests[1].messages), ["go", "call", "by hand"]);
    assert_eq!(texts(&requests[2].messages)[3..], ["ok", "hurry"]);
}

#[tokio::test]
async fn a_resumed_run_keeps_every_message_sent_to_it() {
    // The run is the groups `the task`, call, `careful`, call, call. `kept`
    // is how many of them the window leaves, newest first.
    for kept in 1..=5 {
        let model = Arc::new(
            ScriptedModel::new()
                .text("hello")
                .tool_call("tell", json!("careful"))
                .tool_call("tell", json!(""))
                .tool_call("tell", json!(""))
                .error(down())
                .text("ok"),
        );
        let agent = Agent::new(model.clone())
            .tool(Tell)
            .memory(Window::last(kept));
        let mut chat = agent.conversation(InMemoryStorage::new());
        let cx = context(&chat.inbox());
        chat.send("hi").await.unwrap();
        assert!(chat.send("the task").context(&cx).await.is_err());

        chat.resume(|_| Decision::Allow).await.unwrap();

        let sent = model.requests().pop().expect("a request").messages;
        let asked: Vec<&str> = sent
            .iter()
            .filter(|message| message.role == Role::User)
            .flat_map(|message| texts(std::slice::from_ref(message)))
            .collect();
        assert_eq!(asked, ["the task", "careful"], "with {kept} kept");
        assert_eq!(texts(&sent)[0], "the task", "with {kept} kept");
    }
}

#[tokio::test]
async fn a_message_sent_during_a_handoff_reaches_the_next_member() {
    let desk = ScriptedModel::new().tool_call("transfer_to_billing", json!({}));
    let billing = Arc::new(ScriptedModel::new().text("refunded"));
    let team = Team::new()
        .agent("desk", "Routes users", Agent::new(desk).hook(Interrupt))
        .agent("billing", "Answers", Agent::new(billing.clone()));
    let mut chat = team.conversation("desk", InMemoryStorage::new());
    let cx = context(&chat.inbox());

    let run = chat.send("charged twice").context(&cx).await.unwrap();

    assert_eq!(run.answer, "refunded");
    let requests = billing.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(texts(&requests[0].messages).last(), Some(&"wait"));
}

#[tokio::test]
async fn clear_empties_the_inbox() {
    let mut chat = Agent::new(ScriptedModel::new()).conversation(InMemoryStorage::new());
    let inbox = chat.inbox();
    inbox.send("one");
    inbox.follow_up("two");

    chat.clear().await.unwrap();

    assert!(inbox.take().is_empty());
}

#[tokio::test]
async fn a_sent_message_counts_toward_the_summary_limit_and_is_sent_whole() {
    let long = "x".repeat(2_000);
    let model = Arc::new(
        ScriptedModel::new()
            .tool_call("tell", json!(""))
            .tool_call("tell", json!(long))
            .text("ok"),
    );
    let summaries = Arc::new(ScriptedModel::new().text("so far"));
    // Above what the two steps hold, below that and the message.
    let agent = Agent::new(model.clone())
        .tool(Tell)
        .summarize_at(800, Summarizer::new(summaries.clone()));
    let mut chat = agent.conversation(InMemoryStorage::new());
    let cx = context(&chat.inbox());

    chat.send("start").context(&cx).await.unwrap();

    assert_eq!(summaries.requests().len(), 1);
    let requests = model.requests();
    let sent = texts(&requests[2].messages);
    assert!(sent[0].ends_with("so far"));
    assert_eq!(sent[1..], ["call", "told", long.as_str()]);
}
