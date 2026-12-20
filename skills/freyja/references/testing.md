# Testing

## A scripted model

`ScriptedModel` takes the place of a `Client`. It returns the responses you list, in order, so a test needs no key and no network. `freyja::testing` is always there, with no feature to enable. Use it for tools, guards and everything around the agent.

```rust,test_harness
use freyja::testing::ScriptedModel;
use freyja::{Agent, Decision, InMemoryStorage, StopReason, tool};
use serde_json::json;
use std::sync::Arc;

#[tool(description = "Refunds an order in full")]
fn refund_order(order_id: String) -> String {
    format!("refunded {order_id}")
}

#[tokio::test]
async fn a_refund_waits_for_approval() {
    let model = Arc::new(
        ScriptedModel::new()
            .tool_call("refund_order", json!({"order_id": "A1002"}))
            .text("Your refund is on its way."),
    );
    let agent = Agent::new(model.clone())
        .tool(refund_order)
        .guard(|_call, _cx| Decision::Ask);
    let mut chat = agent.conversation(InMemoryStorage::new());

    let run = chat.send("Refund A1002").await.unwrap();
    assert_eq!(run.stop, StopReason::Paused);
    assert_eq!(chat.pending().await.unwrap()[0].name, "refund_order");

    let run = chat.resume(|_call| Decision::Allow).await.unwrap();
    assert_eq!(run.answer, "Your refund is on its way.");
    assert_eq!(model.requests().len(), 2);
}
```

`.error(error)` scripts a failed call, and `.usage(input, output)` sets the tokens of the last response. Write a function that builds the agent from any model, such as `fn build(model: impl freyja::Model + 'static) -> Agent`, so the app and the tests share it.

## Search without an embedding model

```rust,test_harness
use freyja::Index;
use freyja::testing::HashEmbedder;

#[tokio::test]
async fn finds_the_refund_article() {
    let index = Index::new(HashEmbedder, "hash");
    index.add(["Refunds are paid within five days", "We ship to Europe"]).await.unwrap();
    let hits = index.search("when are refunds paid", 1).await.unwrap();
    assert_eq!(hits[0].text, "Refunds are paid within five days");
}
```

`HashEmbedder` matches words, not meaning.

## A recorded run

`Cassette` calls the real model the first time and saves the answers. Every later run replays the file for free. Commit the file after reading it, because recorded answers can hold private data.

```rust,no_run
use freyja::testing::Cassette;
use freyja::{Agent, Client, EndpointPreset};

async fn replayed() -> Result<(), Box<dyn std::error::Error>> {
    let model = Cassette::new("tests/fixtures/hello.jsonl", || {
        Client::from_env(EndpointPreset::OpenAi)
    })?;
    let run = Agent::new(model).ask("hi").await?;
    assert!(!run.answer.is_empty());
    Ok(())
}
```

## Evals

An eval asks a real model fixed questions and scores the answers. It costs money and its tools really run, so ask the user first, set a `Cost` limit and give it test versions of tools with side effects.

```rust,no_run
use freyja::testing::{Eval, called, contains_ignore_case};
use freyja::{Agent, Context, Cost};

async fn score(agent: &Agent) {
    let mut cx = Context::new();
    cx.insert(Cost::per_million(1.00, 5.00).limit(0.50));

    let report = Eval::new()
        .case("How long does a refund take?", contains_ignore_case("5 business days"))
        .case("Where is order A1001?", called("lookup_order"))
        .repeat(3)
        .context(&cx)
        .run(agent)
        .await;
    println!("{report}");
}
```

More: https://rizukirr.github.io/freyja-web/docs/guides/testing/
