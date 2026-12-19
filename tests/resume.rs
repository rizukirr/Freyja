//! A run that saves each step, and continues from the last one.

use freyja::testing::ScriptedModel;
use freyja::{
    Agent, Budget, Context, Error, InputContent, Message, Role, StopReason, Storage, StorageFuture,
    Tool, ToolDefinition, ToolFuture,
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
