//! A run that saves each step, and continues from the last one.

use freyja::testing::ScriptedModel;
use freyja::{
    Agent, Budget, Context, Decision, Error, Flow, GenerateResponse, HeuristicCounter, Hook,
    InMemoryStorage, InputContent, JsonlStorage, Message, Role, StopReason, Storage, StorageFuture,
    Team, Tool, ToolChoice, ToolDefinition, ToolFuture, Window,
};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// A backend a tool or a test can read while a run is going on.
#[derive(Clone, Default)]
struct Shared {
    messages: Arc<Mutex<Vec<Message>>>,
    appends: Arc<AtomicUsize>,
}

impl Shared {
    fn held(&self) -> Vec<Message> {
        self.messages.lock().expect("not poisoned").clone()
    }

    fn roles(&self) -> Vec<Role> {
        self.held().iter().map(|message| message.role).collect()
    }
}

impl Storage for Shared {
    fn load(&mut self) -> StorageFuture<'_, Vec<Message>> {
        Box::pin(async move { Ok(self.held()) })
    }

    fn append(&mut self, messages: Vec<Message>) -> StorageFuture<'_, ()> {
        Box::pin(async move {
            self.appends.fetch_add(1, Ordering::SeqCst);
            self.messages.lock().expect("not poisoned").extend(messages);
            Ok(())
        })
    }

    fn clear(&mut self) -> StorageFuture<'_, ()> {
        Box::pin(async move {
            self.messages.lock().expect("not poisoned").clear();
            Ok(())
        })
    }
}

/// A tool that counts its runs and notes what storage held when it ran. Its
/// first run never finishes when `hangs` is set.
#[derive(Clone, Default)]
struct Act {
    runs: Arc<AtomicUsize>,
    seen: Arc<Mutex<Vec<Message>>>,
    storage: Shared,
    hangs: bool,
}

impl Tool for Act {
    fn name(&self) -> &str {
        "act"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new("act", "acts")
    }

    fn call<'a>(&'a self, _arguments: &'a str, _cx: &'a Context) -> ToolFuture<'a> {
        Box::pin(async move {
            *self.seen.lock().expect("not poisoned") = self.storage.held();
            if self.runs.fetch_add(1, Ordering::SeqCst) == 0 && self.hangs {
                std::future::pending::<()>().await;
            }
            Ok("done".to_string())
        })
    }
}

fn down() -> Error {
    Error::RateLimit {
        endpoint: "scripted".into(),
        retry_after: None,
        body: "slow down".into(),
    }
}

#[tokio::test]
async fn a_reply_is_saved_before_its_tools_run() {
    let storage = Shared::default();
    let tool = Act {
        storage: storage.clone(),
        ..Act::default()
    };
    let model = ScriptedModel::new().tool_call("act", json!({})).text("ok");
    let agent = Agent::new(model).tool(tool.clone());

    agent.conversation(storage).send("go").await.unwrap();

    let seen = tool.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0], Message::text(Role::User, "go"));
    assert!(matches!(
        &seen[1].content[0],
        InputContent::ToolCall { name, .. } if name == "act"
    ));
}

#[tokio::test]
async fn a_run_that_fails_later_keeps_its_finished_steps() {
    let storage = Shared::default();
    let model = ScriptedModel::new()
        .tool_call("act", json!({}))
        .error(down());
    let agent = Agent::new(model).tool(Act::default());

    let result = agent.conversation(storage.clone()).send("go").await;

    assert!(result.is_err());
    assert_eq!(
        storage.roles(),
        vec![Role::User, Role::Assistant, Role::Tool]
    );
}

#[tokio::test]
async fn a_finished_run_stores_each_message_once() {
    let storage = Shared::default();
    let model = ScriptedModel::new().tool_call("act", json!({})).text("ok");
    let agent = Agent::new(model).tool(Act::default());

    agent
        .conversation(storage.clone())
        .send("go")
        .await
        .unwrap();

    assert_eq!(
        storage.roles(),
        vec![Role::User, Role::Assistant, Role::Tool, Role::Assistant]
    );
    assert_eq!(storage.appends.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_run_stopped_before_its_first_call_keeps_the_message() {
    let storage = Shared::default();
    let agent = Agent::new(ScriptedModel::new());
    let mut cx = Context::new();
    cx.insert(Budget::tokens(0));

    let run = agent
        .conversation(storage.clone())
        .send("go")
        .context(&cx)
        .await
        .unwrap();

    assert_eq!(run.stop, StopReason::OverBudget);
    assert_eq!(storage.held(), vec![Message::text(Role::User, "go")]);
}

#[tokio::test]
async fn a_dropped_send_leaves_its_call_waiting() {
    let storage = Shared::default();
    let tool = Act {
        hangs: true,
        ..Act::default()
    };
    let model = ScriptedModel::new().tool_call("act", json!({}));
    let agent = Agent::new(model).tool(tool.clone());
    let mut chat = agent.conversation(storage);

    let sent = tokio::time::timeout(std::time::Duration::from_millis(50), chat.send("go")).await;

    assert!(sent.is_err(), "the tool never finishes");
    assert_eq!(tool.runs.load(Ordering::SeqCst), 1);
    assert_eq!(chat.pending().await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_failed_run_resumes_after_its_last_results() {
    let model = Arc::new(
        ScriptedModel::new()
            .tool_call("act", json!({}))
            .error(down())
            .text("finished"),
    );
    let tool = Act::default();
    let agent = Agent::new(model.clone())
        .tool(tool.clone())
        .tool_choice(ToolChoice::Required);
    let mut chat = agent.conversation(InMemoryStorage::new());
    assert!(chat.send("go").await.is_err());
    assert!(chat.unfinished().await.unwrap());

    let run = chat.resume(|_| panic!("no call is waiting")).await.unwrap();

    assert_eq!(run.stop, StopReason::Answered);
    assert_eq!(run.answer, "finished");
    assert_eq!(run.turns, 1);
    assert_eq!(tool.runs.load(Ordering::SeqCst), 1);
    let requests = model.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2].messages, requests[1].messages);
    assert_eq!(requests[2].messages.last().unwrap().role, Role::Tool);
    assert_eq!(requests[2].tool_choice, Some(ToolChoice::Auto));
    assert!(!chat.unfinished().await.unwrap());
}

#[tokio::test]
async fn a_failed_run_resumes_from_a_reopened_file() {
    let path = std::env::temp_dir().join(format!("freyja-resume-{}.jsonl", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let tool = Act::default();
    let first = Agent::new(
        ScriptedModel::new()
            .tool_call("act", json!({}))
            .error(down()),
    )
    .tool(tool.clone());
    let mut chat = first.conversation(JsonlStorage::open(&path).unwrap());
    assert!(chat.send("go").await.is_err());
    drop(chat);

    let second = Agent::new(ScriptedModel::new().text("finished")).tool(tool.clone());
    let mut chat = second.conversation(JsonlStorage::open(&path).unwrap());
    let unfinished = chat.unfinished().await.unwrap();
    let run = chat.resume(|_| Decision::Allow).await.unwrap();
    let _ = std::fs::remove_file(&path);

    assert!(unfinished);
    assert_eq!(run.answer, "finished");
    assert_eq!(tool.runs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_dropped_send_resumes_by_running_its_call() {
    let tool = Act {
        hangs: true,
        ..Act::default()
    };
    let model = ScriptedModel::new()
        .tool_call("act", json!({}))
        .text("finished");
    let agent = Agent::new(model).tool(tool.clone());
    let mut chat = agent.conversation(InMemoryStorage::new());
    let sent = tokio::time::timeout(std::time::Duration::from_millis(50), chat.send("go")).await;
    assert!(sent.is_err(), "the tool never finishes");
    assert!(chat.unfinished().await.unwrap());

    let run = chat.resume(|_| Decision::Allow).await.unwrap();

    assert_eq!(run.answer, "finished");
    assert_eq!(tool.runs.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_message_stopped_before_its_first_call_resumes() {
    let model = Arc::new(ScriptedModel::new().text("finished"));
    let agent = Agent::new(model.clone()).tool_choice(ToolChoice::Required);
    let mut chat = agent.conversation(InMemoryStorage::new());
    let mut cx = Context::new();
    cx.insert(Budget::tokens(0));
    chat.send("go").context(&cx).await.unwrap();
    assert!(chat.unfinished().await.unwrap());

    let run = chat.resume(|_| Decision::Allow).await.unwrap();

    assert_eq!(run.answer, "finished");
    assert_eq!(
        model.requests()[0].tool_choice,
        Some(ToolChoice::Required),
        "no call was forced yet"
    );
}

#[tokio::test]
async fn a_finished_or_empty_conversation_has_nothing_to_resume() {
    let agent = Agent::new(ScriptedModel::new().text("ok"));
    let mut chat = agent.conversation(InMemoryStorage::new());
    assert!(!chat.unfinished().await.unwrap());
    assert!(chat.resume(|_| Decision::Allow).await.is_err());

    chat.send("go").await.unwrap();

    assert!(!chat.unfinished().await.unwrap());
    let error = chat.resume(|_| Decision::Allow).await.unwrap_err();
    assert!(error.to_string().contains("nothing to resume"), "{error}");
}

#[tokio::test]
async fn a_team_resumes_with_the_member_it_handed_to() {
    let desk = Arc::new(ScriptedModel::new().tool_call("transfer_to_billing", json!({})));
    let billing = Arc::new(ScriptedModel::new().error(down()).text("refunded"));
    let team = Team::new()
        .agent("desk", "Routes users", Agent::new(desk.clone()))
        .agent(
            "billing",
            "Answers invoice questions",
            Agent::new(billing.clone()).tool_choice(ToolChoice::Required),
        );
    let mut chat = team.conversation("desk", InMemoryStorage::new());
    assert!(chat.send("charged twice").await.is_err());

    let run = chat.resume(|_| Decision::Allow).await.unwrap();

    assert_eq!(run.answer, "refunded");
    assert_eq!(run.agent.as_deref(), Some("billing"));
    assert_eq!(desk.requests().len(), 1);
    assert_eq!(
        billing.requests()[1].tool_choice,
        Some(ToolChoice::Required)
    );
}

/// A backend whose writes take a while.
struct Slow(Vec<Message>);

impl Storage for Slow {
    fn load(&mut self) -> StorageFuture<'_, Vec<Message>> {
        Storage::load(&mut self.0)
    }

    fn append(&mut self, messages: Vec<Message>) -> StorageFuture<'_, ()> {
        Box::pin(async move {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            Storage::append(&mut self.0, messages).await
        })
    }

    fn clear(&mut self) -> StorageFuture<'_, ()> {
        Storage::clear(&mut self.0)
    }
}

/// Keeps how long the last model call was said to take.
struct Timer(Arc<Mutex<std::time::Duration>>);

impl Hook for Timer {
    fn after_model(
        &self,
        _response: &GenerateResponse,
        elapsed: std::time::Duration,
        _cx: &Context,
    ) -> Flow {
        *self.0.lock().expect("not poisoned") = elapsed;
        Flow::Continue
    }
}

#[tokio::test]
async fn a_slow_save_is_not_counted_as_model_time() {
    let took = Arc::new(Mutex::new(std::time::Duration::MAX));
    let agent = Agent::new(ScriptedModel::new().text("ok")).hook(Timer(took.clone()));

    agent
        .conversation(Slow(Vec::new()))
        .send("go")
        .await
        .unwrap();

    assert!(*took.lock().unwrap() < std::time::Duration::from_millis(200));
}

/// Runs three tool turns, fails, resumes, and returns the roles of the
/// request the resume made.
async fn resumed_roles(memory: Window) -> Vec<Role> {
    let model = Arc::new(
        ScriptedModel::new()
            .tool_call("act", json!({}))
            .tool_call("act", json!({}))
            .tool_call("act", json!({}))
            .error(down())
            .text("finished"),
    );
    let agent = Agent::new(model.clone())
        .tool(Act::default())
        .memory(memory);
    let mut chat = agent.conversation(InMemoryStorage::new());
    assert!(chat.send("the task").await.is_err());

    chat.resume(|_| Decision::Allow).await.unwrap();

    let sent = model.requests().pop().expect("a request").messages;
    let task = Message::text(Role::User, "the task");
    assert_eq!(sent.iter().filter(|message| **message == task).count(), 1);
    sent.iter().map(|message| message.role).collect()
}

#[tokio::test]
async fn a_window_cannot_drop_the_message_a_resumed_run_began_with() {
    let one_step = [Role::User, Role::Assistant, Role::Tool];
    assert_eq!(resumed_roles(Window::last(1)).await, one_step);
    assert_eq!(
        resumed_roles(Window::tokens(0, HeuristicCounter)).await,
        one_step
    );
    assert_eq!(resumed_roles(Window::last(20)).await.len(), 7);
}
