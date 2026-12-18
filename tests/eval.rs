//! `Eval` scores an agent's answers, counting errors as failures.

use freyja::testing::{Eval, EvalReport, ScriptedModel, called, contains, contains_ignore_case};
use freyja::{Agent, Budget, Context, Decision, Error, StopReason, tool};
use serde_json::json;
use std::sync::Arc;

#[tool(description = "looks up an order")]
fn lookup_order(id: String) -> String {
    format!("{id} shipped")
}

#[tool(description = "refunds an order")]
fn refund_order(_id: String) -> String {
    panic!("the guard should have paused this")
}

#[tokio::test]
async fn scores_each_case_and_keeps_failed_answers() {
    let agent = Agent::new(
        ScriptedModel::new()
            .text("5 days")
            .usage(10, 2)
            .text("no idea")
            .usage(10, 3),
    );
    let report = Eval::new()
        .case("refund time?", contains("5 days"))
        .case("gift card?", contains("not stated"))
        .concurrency(1)
        .run(&agent)
        .await;

    assert_eq!((report.passed(), report.total()), (1, 2));
    assert_eq!(report.pass_rate(), 0.5);
    assert_eq!(report.usage.total_tokens, 25);
    assert_eq!(report.cases[0].passed, 1);
    let failed = report.cases[1].failures[0].as_ref().unwrap();
    assert_eq!(failed.run.answer, "no idea");
    assert_eq!(
        report.to_string(),
        "1 of 2 passed, 25 tokens\n1/1 refund time?\n0/1 gift card?\n    Answered: \"no idea\""
    );
}

#[tokio::test]
async fn repeats_belong_to_their_own_case() {
    let agent = Agent::new(ScriptedModel::new().text("a").text("b").text("b").text("b"));
    let report = Eval::new()
        .case("first", contains("a"))
        .case("second", contains("b"))
        .repeat(2)
        .concurrency(1)
        .run(&agent)
        .await;

    assert_eq!((report.cases[0].passed, report.cases[0].total()), (1, 2));
    assert_eq!((report.cases[1].passed, report.cases[1].total()), (2, 2));
}

#[tokio::test]
async fn an_error_fails_its_trial_and_the_rest_carry_on() {
    let agent = Agent::new(
        ScriptedModel::new()
            .error(Error::RateLimit {
                endpoint: "scripted".into(),
                retry_after: None,
                body: "slow down".into(),
            })
            .text("ok"),
    );
    let report = Eval::new()
        .case("one", |_| true)
        .case("two", contains("ok"))
        .concurrency(1)
        .run(&agent)
        .await;

    assert!(matches!(
        report.cases[0].failures[0],
        Err(Error::RateLimit { .. })
    ));
    assert_eq!(report.cases[1].passed, 1);
    assert!(report.to_string().contains("\n    error: "));
}

#[tokio::test]
async fn checks_see_the_calls_that_ran_and_the_ones_that_paused() {
    let agent = Agent::new(
        ScriptedModel::new()
            .tool_call("lookup_order", json!({"id": "A1"}))
            .text("shipped")
            .tool_call("refund_order", json!({"id": "A2"})),
    )
    .tool(lookup_order)
    .tool(refund_order)
    .guard(|call, _| match call.name.as_str() {
        "refund_order" => Decision::Ask,
        _ => Decision::Allow,
    });
    let report = Eval::new()
        .case("where is A1?", called("lookup_order"))
        .case("refund A2", |trial| {
            trial.run.stop == StopReason::Paused
                && trial.calls.len() == 1
                && called("refund_order")(trial)
                && !called("lookup_order")(trial)
        })
        .concurrency(1)
        .run(&agent)
        .await;

    assert_eq!(report.passed(), 2, "{report}");
}

#[tokio::test]
async fn cases_do_not_share_a_conversation() {
    let model = Arc::new(ScriptedModel::new().text("1").text("2"));
    Eval::new()
        .case("one", |_| true)
        .case("two", |_| true)
        .concurrency(1)
        .run(&Agent::new(model.clone()))
        .await;

    assert!(model.requests().iter().all(|r| r.messages.len() == 1));
}

#[tokio::test]
async fn a_budget_in_the_context_covers_the_whole_eval() {
    let model = Arc::new(ScriptedModel::new().text("1").usage(90, 20).text("2"));
    let mut cx = Context::new();
    cx.insert(Budget::tokens(100));
    let report = Eval::new()
        .case("one", contains("1"))
        .case("two", contains("2"))
        .concurrency(1)
        .context(&cx)
        .run(&Agent::new(model.clone()))
        .await;

    assert_eq!(model.requests().len(), 1);
    let stopped = report.cases[1].failures[0].as_ref().unwrap();
    assert_eq!(stopped.run.stop, StopReason::OverBudget);
}

#[tokio::test]
async fn zero_settings_count_as_one_and_no_cases_score_zero() {
    let agent = Agent::new(ScriptedModel::new().text("ok"));
    let report = Eval::new()
        .case("one", contains("ok"))
        .repeat(0)
        .concurrency(0)
        .run(&agent)
        .await;
    assert_eq!((report.passed(), report.total()), (1, 1));

    assert_eq!(Eval::new().run(&agent).await.pass_rate(), 0.0);
}

#[tokio::test]
async fn an_eval_can_be_spawned_and_runs_trials_at_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static RUNNING: AtomicUsize = AtomicUsize::new(0);
    static PEAK: AtomicUsize = AtomicUsize::new(0);

    #[tool(description = "waits")]
    async fn wait() -> String {
        let now = RUNNING.fetch_add(1, Ordering::SeqCst) + 1;
        PEAK.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        RUNNING.fetch_sub(1, Ordering::SeqCst);
        "done".into()
    }

    let mut model = ScriptedModel::new();
    for _ in 0..4 {
        model = model.tool_call("wait", json!({}));
    }
    for _ in 0..4 {
        model = model.text("ok");
    }
    let agent = Agent::new(model).tool(wait);
    let report: EvalReport = tokio::spawn(async move {
        Eval::new()
            .case("go", contains("ok"))
            .repeat(4)
            .concurrency(2)
            .run(&agent)
            .await
    })
    .await
    .unwrap();

    assert_eq!(report.total(), 4);
    assert_eq!(PEAK.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn contains_ignore_case_passes_whatever_the_case() {
    let agent = Agent::new(
        ScriptedModel::new()
            .text("Declined by the bank")
            .text("Declined by the bank"),
    );
    let report = Eval::new()
        .case("matching case", contains("declined"))
        .case("ignoring case", contains_ignore_case("DECLINED"))
        .concurrency(1)
        .run(&agent)
        .await;

    assert_eq!(report.cases[0].passed, 0);
    assert_eq!(report.cases[1].passed, 1);
}
