//! Teams of agents that hand one conversation to each other.

use freyja::testing::ScriptedModel;
use freyja::{
    Agent, AgentEvent, Decision, GenerateResponse, InMemoryStorage, JsonlStorage, OutputContent,
    ResponseStatus, StopReason, Team, Usage,
};
use std::sync::Arc;

fn reply(content: OutputContent, status: ResponseStatus, tokens: u64) -> GenerateResponse {
    let mut response = GenerateResponse::new(status, vec![content]);
    response.usage = (tokens > 0).then_some(Usage::new(tokens, 0));
    response
}

fn text(text: &str, tokens: u64) -> GenerateResponse {
    reply(
        OutputContent::Text(text.into()),
        ResponseStatus::Completed,
        tokens,
    )
}

/// A call to `transfer_to_<to>`, with an id no other call in a test shares.
fn transfer(id: &str, to: &str, tokens: u64) -> GenerateResponse {
    reply(
        OutputContent::ToolCall {
            id: id.into(),
            name: format!("transfer_to_{to}"),
            arguments: "{}".into(),
        },
        ResponseStatus::RequiresAction,
        tokens,
    )
}

fn agent(model: &Arc<ScriptedModel>, system: &str) -> Agent {
    Agent::new(model.clone()).system(system)
}

fn team(desk: Agent, billing: Agent) -> Team {
    Team::new()
        .agent("desk", "Greets users and routes them", desk)
        .agent("billing", "Answers invoice questions", billing)
}

fn scripted(responses: Vec<GenerateResponse>) -> Arc<ScriptedModel> {
    Arc::new(
        responses
            .into_iter()
            .fold(ScriptedModel::new(), |m, r| m.respond(r)),
    )
}

fn system_of(model: &ScriptedModel, request: usize) -> String {
    format!("{:?}", model.requests()[request].messages[0])
}

#[tokio::test]
async fn the_first_message_goes_to_the_start_member() {
    let desk = scripted(vec![text("hello", 0)]);
    let billing = scripted(vec![]);
    let mut chat = team(agent(&desk, "desk"), agent(&billing, "billing"))
        .conversation("desk", InMemoryStorage::new());

    let run = chat.send("hi").await.unwrap();

    assert_eq!(run.answer, "hello");
    assert_eq!(run.agent.as_deref(), Some("desk"));
    assert!(billing.requests().is_empty());
}

#[tokio::test]
async fn each_member_gets_one_transfer_tool_per_other_member() {
    let desk = scripted(vec![text("hello", 0)]);
    let billing = scripted(vec![]);
    let mut chat = team(agent(&desk, "desk"), agent(&billing, "billing"))
        .conversation("desk", InMemoryStorage::new());
    chat.send("hi").await.unwrap();

    let tools = &desk.requests()[0].tools;

    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "transfer_to_billing");
    assert_eq!(
        tools[0].description.as_deref(),
        Some("Hand the conversation to billing: Answers invoice questions")
    );
}

#[tokio::test]
async fn an_allowed_transfer_continues_the_send_with_the_named_agent() {
    let desk = scripted(vec![transfer("t1", "billing", 0)]);
    let billing = scripted(vec![text("refunded", 0)]);
    let mut chat = team(
        agent(&desk, "desk prompt"),
        agent(&billing, "billing prompt"),
    )
    .conversation("desk", InMemoryStorage::new());

    let run = chat.send("charged twice").await.unwrap();

    assert_eq!(run.answer, "refunded");
    assert_eq!(run.stop, StopReason::Answered);
    assert_eq!(run.agent.as_deref(), Some("billing"));
    assert_eq!(desk.requests().len(), 1);
    let request = &billing.requests()[0];
    assert!(system_of(&billing, 0).contains("billing prompt"));
    let history = format!("{:?}", request.messages);
    assert!(history.contains("charged twice"));
    assert!(history.contains("transferred to billing"));
    assert!(!history.contains("desk prompt"));
}

#[tokio::test]
async fn later_sends_go_to_the_agent_last_handed_to() {
    let desk = scripted(vec![transfer("t1", "billing", 0)]);
    let billing = scripted(vec![text("refunded", 0), text("anything else?", 0)]);
    let mut chat = team(agent(&desk, "desk"), agent(&billing, "billing"))
        .conversation("desk", InMemoryStorage::new());
    chat.send("charged twice").await.unwrap();

    let run = chat.send("thanks").await.unwrap();

    assert_eq!(run.answer, "anything else?");
    assert_eq!(run.agent.as_deref(), Some("billing"));
    assert_eq!(desk.requests().len(), 1);
}

#[tokio::test]
async fn a_reopened_file_keeps_the_active_agent() {
    let path = std::env::temp_dir().join(format!("freyja-team-{}.jsonl", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let desk = scripted(vec![transfer("t1", "billing", 0)]);
    let billing = scripted(vec![text("refunded", 0)]);
    let mut chat = team(agent(&desk, "desk"), agent(&billing, "billing"))
        .conversation("desk", JsonlStorage::open(&path).unwrap());
    chat.send("charged twice").await.unwrap();
    drop(chat);

    let desk = scripted(vec![]);
    let billing = scripted(vec![text("still here", 0)]);
    let mut chat = team(agent(&desk, "desk"), agent(&billing, "billing"))
        .conversation("desk", JsonlStorage::open(&path).unwrap());
    let run = chat.send("hello again").await.unwrap();
    let _ = std::fs::remove_file(&path);

    assert_eq!(run.answer, "still here");
    assert_eq!(run.agent.as_deref(), Some("billing"));
    assert!(desk.requests().is_empty());
}

#[tokio::test]
async fn a_denied_transfer_keeps_the_current_agent() {
    let desk = scripted(vec![transfer("t1", "billing", 0), text("I will help", 0)]);
    let billing = scripted(vec![]);
    let desk_agent = agent(&desk, "desk").guard(|call, _| {
        if call.name == "transfer_to_billing" {
            Decision::Deny("not now".into())
        } else {
            Decision::Allow
        }
    });
    let mut chat =
        team(desk_agent, agent(&billing, "billing")).conversation("desk", InMemoryStorage::new());

    let run = chat.send("charged twice").await.unwrap();

    assert_eq!(run.answer, "I will help");
    assert_eq!(run.agent.as_deref(), Some("desk"));
    assert!(billing.requests().is_empty());
    assert!(format!("{:?}", desk.requests()[1].messages).contains("denied: not now"));
}

#[tokio::test]
async fn an_asked_transfer_pauses_and_resume_continues_with_the_handoff() {
    let desk = scripted(vec![transfer("t1", "billing", 0)]);
    let billing = scripted(vec![text("refunded", 0)]);
    let desk_agent = agent(&desk, "desk").guard(|_, _| Decision::Ask);
    let mut chat =
        team(desk_agent, agent(&billing, "billing")).conversation("desk", InMemoryStorage::new());

    let paused = chat.send("charged twice").await.unwrap();
    assert_eq!(paused.stop, StopReason::Paused);
    assert_eq!(paused.agent.as_deref(), Some("desk"));

    let run = chat.resume(|_| Decision::Allow).await.unwrap();

    assert_eq!(run.answer, "refunded");
    assert_eq!(run.agent.as_deref(), Some("billing"));
    assert_eq!(desk.requests().len(), 1);
}

#[tokio::test]
async fn more_than_three_handoffs_stop_and_the_next_send_goes_to_that_agent() {
    let desk = scripted(vec![
        transfer("d1", "billing", 0),
        transfer("d2", "billing", 0),
        text("back at the desk", 0),
    ]);
    let billing = scripted(vec![transfer("b1", "desk", 0), transfer("b2", "desk", 0)]);
    let mut chat = team(agent(&desk, "desk"), agent(&billing, "billing"))
        .conversation("desk", InMemoryStorage::new());

    let run = chat.send("ping").await.unwrap();

    assert_eq!(run.stop, StopReason::HandedOff("desk".into()));
    assert_eq!(run.agent.as_deref(), Some("billing"));
    assert_eq!(run.turns, 4);

    let next = chat.send("again").await.unwrap();

    assert_eq!(next.answer, "back at the desk");
    assert_eq!(next.agent.as_deref(), Some("desk"));
}

#[tokio::test]
async fn usage_and_turns_cover_every_agent_of_the_send() {
    let desk = scripted(vec![transfer("t1", "billing", 10)]);
    let billing = scripted(vec![text("refunded", 5)]);
    let mut chat = team(agent(&desk, "desk"), agent(&billing, "billing"))
        .conversation("desk", InMemoryStorage::new());

    let run = chat.send("charged twice").await.unwrap();

    assert_eq!(run.usage.total_tokens, 15);
    assert_eq!(run.turns, 2);
}

#[tokio::test]
async fn each_agent_budget_applies_to_its_own_part() {
    let desk = scripted(vec![transfer("t1", "billing", 10)]);
    let billing = scripted(vec![text("refunded", 5)]);
    let mut chat = team(
        agent(&desk, "desk"),
        agent(&billing, "billing").token_budget(6),
    )
    .conversation("desk", InMemoryStorage::new());

    let run = chat.send("charged twice").await.unwrap();

    assert_eq!(run.stop, StopReason::Answered);

    let desk = scripted(vec![transfer("t1", "billing", 10)]);
    let billing = scripted(vec![]);
    let mut chat = team(
        agent(&desk, "desk").token_budget(10),
        agent(&billing, "billing"),
    )
    .conversation("desk", InMemoryStorage::new());

    let run = chat.send("charged twice").await.unwrap();

    assert_eq!(run.stop, StopReason::OverBudget);
    assert!(billing.requests().is_empty());
}

#[tokio::test]
async fn streaming_emits_a_handoff_event() {
    let desk = scripted(vec![transfer("t1", "billing", 0)]);
    let billing = scripted(vec![text("refunded", 0)]);
    let mut chat = team(agent(&desk, "desk"), agent(&billing, "billing"))
        .conversation("desk", InMemoryStorage::new());
    let mut handoffs = Vec::new();

    chat.send("charged twice")
        .stream(|event| {
            if let AgentEvent::Handoff { from, to } = event {
                handoffs.push((from, to));
            }
        })
        .await
        .unwrap();

    assert_eq!(handoffs, vec![("desk".to_string(), "billing".to_string())]);
}

#[tokio::test]
async fn a_plain_agent_reports_no_team_member() {
    let model = scripted(vec![text("hi", 0), text("hi", 0)]);
    let agent = Agent::new(model);

    assert_eq!(agent.ask("hi").await.unwrap().agent, None);
    let run = agent
        .conversation(InMemoryStorage::new())
        .send("hi")
        .await
        .unwrap();
    assert_eq!(run.agent, None);
}

fn member() -> Agent {
    Agent::new(ScriptedModel::new())
}

#[test]
#[should_panic(expected = "needs a name")]
fn an_empty_name_panics() {
    Team::new().agent("", "d", member());
}

#[test]
#[should_panic(expected = "bad name")]
fn an_invalid_name_panics() {
    Team::new().agent("bad name", "d", member());
}

#[test]
#[should_panic(expected = "already in the team")]
fn a_duplicate_name_panics() {
    Team::new()
        .agent("a", "d", member())
        .agent("a", "d", member());
}

#[test]
#[should_panic(expected = "'nobody' is not a member")]
fn a_start_outside_the_team_panics() {
    Team::new()
        .agent("a", "d", member())
        .conversation("nobody", InMemoryStorage::new());
}
