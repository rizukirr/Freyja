//! A token budget shared by every run in a request.

use freyja::testing::ScriptedModel;
use freyja::{
    Agent, Budget, Context, Decision, GenerateResponse, InMemoryStorage, OutputContent,
    ResponseStatus, StopReason, Team, Tool, ToolDefinition, ToolFuture, Usage,
};
use std::sync::Arc;

fn reply(content: OutputContent, status: ResponseStatus, tokens: u64) -> GenerateResponse {
    let mut response = GenerateResponse::new(status, vec![content]);
    response.usage = Some(Usage::new(tokens, 0));
    response
}

fn text(text: &str, tokens: u64) -> GenerateResponse {
    reply(
        OutputContent::Text(text.into()),
        ResponseStatus::Completed,
        tokens,
    )
}

fn call(id: &str, name: &str, arguments: &str, tokens: u64) -> GenerateResponse {
    reply(
        OutputContent::ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: arguments.into(),
        },
        ResponseStatus::RequiresAction,
        tokens,
    )
}

fn scripted(responses: Vec<GenerateResponse>) -> Arc<ScriptedModel> {
    Arc::new(
        responses
            .into_iter()
            .fold(ScriptedModel::new(), |m, r| m.respond(r)),
    )
}

fn context(budget: &Budget) -> Context {
    let mut cx = Context::new();
    cx.insert(budget.clone());
    cx
}

struct Noop;

impl Tool for Noop {
    fn name(&self) -> &str {
        "noop"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new("noop", "does nothing")
    }

    fn call<'a>(&'a self, _arguments: &'a str, _cx: &'a Context) -> ToolFuture<'a> {
        Box::pin(async { Ok("ok".to_string()) })
    }
}

/// A tool that calls a model itself and charges what it spent.
struct Spender(u64);

impl Tool for Spender {
    fn name(&self) -> &str {
        "spend"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new("spend", "spends tokens")
    }

    fn call<'a>(&'a self, _arguments: &'a str, cx: &'a Context) -> ToolFuture<'a> {
        Box::pin(async move {
            if let Some(budget) = cx.get::<Budget>() {
                budget.charge(&Usage::new(self.0, 0));
            }
            Ok("spent".to_string())
        })
    }
}

#[test]
fn clones_share_one_count() {
    let budget = Budget::tokens(10);
    let other = budget.clone();
    other.charge(&Usage::new(10, 0));
    assert_eq!(budget.spent(), 10);
    assert_eq!(budget.remaining(), 0);
    assert!(budget.is_spent());
}

#[tokio::test]
async fn a_run_charges_each_call_and_stops_when_spent() {
    let model = scripted(vec![call("1", "noop", "{}", 100), text("never", 1)]);
    let budget = Budget::tokens(100);
    let run = Agent::new(model.clone())
        .tool(Noop)
        .conversation(InMemoryStorage::new())
        .send("go")
        .context(&context(&budget))
        .await
        .unwrap();

    assert_eq!(run.stop, StopReason::OverBudget);
    assert_eq!(budget.spent(), 100);
    assert_eq!(model.requests().len(), 1);
}

#[tokio::test]
async fn a_spent_budget_stops_before_any_call() {
    let model = scripted(vec![text("never", 1)]);
    let budget = Budget::tokens(5);
    budget.charge(&Usage::new(5, 0));
    let run = Agent::new(model.clone())
        .conversation(InMemoryStorage::new())
        .send("go")
        .context(&context(&budget))
        .await
        .unwrap();

    assert_eq!(run.stop, StopReason::OverBudget);
    assert_eq!(run.turns, 0);
    assert!(model.requests().is_empty());
}

#[tokio::test]
async fn a_helper_charges_the_same_budget_and_stops_the_main_agent() {
    let helper_model = scripted(vec![text("found it", 50)]);
    let helper = Agent::new(helper_model.clone()).into_tool("research", "Researches");
    let main_model = scripted(vec![
        call("1", "research", r#"{"task":"find"}"#, 10),
        text("never", 1),
    ]);
    let budget = Budget::tokens(60);
    let run = Agent::new(main_model.clone())
        .tool(helper)
        .conversation(InMemoryStorage::new())
        .send("go")
        .context(&context(&budget))
        .await
        .unwrap();

    assert_eq!(budget.spent(), 60);
    assert_eq!(run.stop, StopReason::OverBudget);
    assert_eq!(main_model.requests().len(), 1);
    assert_eq!(helper_model.requests().len(), 1);
}

#[tokio::test]
async fn team_members_charge_the_same_budget() {
    let desk = scripted(vec![call("1", "transfer_to_billing", "{}", 60)]);
    let billing = scripted(vec![text("done", 60)]);
    let team = Team::new()
        .agent("desk", "Routes", Agent::new(desk.clone()))
        .agent("billing", "Invoices", Agent::new(billing.clone()));
    let budget = Budget::tokens(100);
    let run = team
        .conversation("desk", InMemoryStorage::new())
        .send("hi")
        .context(&context(&budget))
        .await
        .unwrap();

    assert_eq!(budget.spent(), 120);
    assert_eq!(run.stop, StopReason::OverBudget);
    assert_eq!(billing.requests().len(), 1);
}

#[tokio::test]
async fn a_resumed_run_charges_the_same_budget() {
    let model = scripted(vec![call("1", "noop", "{}", 10), text("done", 100)]);
    let budget = Budget::tokens(100);
    let cx = context(&budget);
    let mut chat = Agent::new(model.clone())
        .tool(Noop)
        .guard(|_, _| Decision::Ask)
        .conversation(InMemoryStorage::new());

    let paused = chat.send("go").context(&cx).await.unwrap();
    assert_eq!(paused.stop, StopReason::Paused);
    assert_eq!(budget.spent(), 10);

    let run = chat.resume(|_| Decision::Allow).context(&cx).await.unwrap();
    assert_eq!(run.stop, StopReason::OverBudget);
    assert_eq!(budget.spent(), 110);
}

#[tokio::test]
async fn the_same_budget_accumulates_across_sends() {
    let model = scripted(vec![text("one", 60), text("two", 60), text("never", 1)]);
    let budget = Budget::tokens(100);
    let cx = context(&budget);
    let mut chat = Agent::new(model.clone()).conversation(InMemoryStorage::new());

    assert_eq!(
        chat.send("a").context(&cx).await.unwrap().stop,
        StopReason::Answered
    );
    assert_eq!(
        chat.send("b").context(&cx).await.unwrap().stop,
        StopReason::OverBudget
    );
    let third = chat.send("c").context(&cx).await.unwrap();
    assert_eq!(third.stop, StopReason::OverBudget);
    assert_eq!(third.turns, 0);
    assert_eq!(model.requests().len(), 2);
}

#[tokio::test]
async fn the_smaller_of_the_agent_and_shared_budgets_stops_the_run() {
    let script = || vec![call("1", "noop", "{}", 60), text("never", 1)];

    let model = scripted(script());
    let shared = Budget::tokens(1_000);
    let run = Agent::new(model.clone())
        .tool(Noop)
        .token_budget(50)
        .conversation(InMemoryStorage::new())
        .send("go")
        .context(&context(&shared))
        .await
        .unwrap();
    assert_eq!(run.stop, StopReason::OverBudget);
    assert_eq!(model.requests().len(), 1);
    assert!(!shared.is_spent());

    let model = scripted(script());
    let shared = Budget::tokens(50);
    let run = Agent::new(model.clone())
        .tool(Noop)
        .token_budget(1_000)
        .conversation(InMemoryStorage::new())
        .send("go")
        .context(&context(&shared))
        .await
        .unwrap();
    assert_eq!(run.stop, StopReason::OverBudget);
    assert_eq!(model.requests().len(), 1);
}

#[tokio::test]
async fn a_tool_can_charge_its_own_usage() {
    let model = scripted(vec![call("1", "spend", "{}", 10), text("never", 1)]);
    let budget = Budget::tokens(100);
    let run = Agent::new(model.clone())
        .tool(Spender(90))
        .conversation(InMemoryStorage::new())
        .send("go")
        .context(&context(&budget))
        .await
        .unwrap();

    assert_eq!(budget.spent(), 100);
    assert_eq!(run.stop, StopReason::OverBudget);
    assert_eq!(model.requests().len(), 1);
}

#[tokio::test]
async fn without_a_budget_runs_behave_as_before() {
    let model = scripted(vec![call("1", "noop", "{}", 1_000_000), text("done", 1)]);
    let run = Agent::new(model.clone())
        .tool(Noop)
        .conversation(InMemoryStorage::new())
        .send("go")
        .context(&Context::new())
        .await
        .unwrap();

    assert_eq!(run.stop, StopReason::Answered);
    assert_eq!(run.answer, "done");
}
