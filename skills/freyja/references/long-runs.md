# Long chats and long runs

## Save a chat to a file

`JsonlStorage::open` creates the file or continues the one that is there. It does not create the folder, so do that first. One file is one conversation. Check an id from a client before putting it in the path.

Every step is saved as it finishes. After a crash or an `Err`, `unfinished` says whether there is work to continue, and `resume` continues it without running finished tools again.

```rust,no_run
use freyja::{Agent, Decision, JsonlStorage};

async fn work(agent: Agent) -> Result<(), Box<dyn std::error::Error>> {
    let mut chat = agent.conversation(JsonlStorage::open("task.jsonl")?);

    let run = if chat.unfinished().await? {
        chat.resume(|_call| Decision::Deny("cut off by a restart, check before repeating it".into()))
            .await?
    } else {
        chat.send("Update the changelog").await?
    };
    println!("{}", run.answer);
    Ok(())
}
```

`resume` asks the closure about each call that has no result. Such a call may already have done its work before the crash, so return `Decision::Allow` only for tools that are safe to run twice. Never tell the model or the user that it "was not run", because nobody knows. The closure is also asked about calls the guard paused, so show those to a person. A chat that waits for approval counts as unfinished too.

In a chat app, print an `Err` from `send` or `resume` and keep the loop going. Do not let `?` end the program, and continue with `resume` when `unfinished` is true.

## Retries, a backup model and limits

```rust,no_run
use freyja::{Agent, Client, EndpointPreset, Error, Fallback, Retry, Summarizer};

fn build() -> Result<Agent, Error> {
    let main = Client::from_env(EndpointPreset::Anthropic)?;
    let backup = Client::from_env(EndpointPreset::OpenAi)?;
    let summarizer = Summarizer::new(main.clone());

    let model = Fallback::new(
        Retry::new(main, |wait| tokio::time::sleep(wait)),
        Retry::new(backup, |wait| tokio::time::sleep(wait)),
    );

    Ok(Agent::new(model)
        .max_turns(50)
        .token_budget(500_000)
        // Bytes of each tool output the model sees. Storage keeps it whole.
        .tool_output_limit(40_000)
        // Tool output older than the newest 5 turns is cut to 2,000 bytes.
        .old_tool_output_limit(5, 2_000)
        // Summarizes older steps before a request reaches this many tokens.
        .summarize_at(100_000, summarizer))
}
```

Wrap the model in `Retry`, and never retry the whole run, because that can run a tool such as "send email" twice. Use `summarize_at` when one run is long. For a long chat made of short runs, use a memory instead:

```rust,no_run
use freyja::{Agent, Client, Summarizer, Window};

fn chatbot(client: Client) -> Agent {
    // The newest 20 turn groups, plus a summary of everything older.
    let memory = Window::last(20).summarize(Summarizer::new(client.clone()));
    Agent::new(client).memory(memory)
}
```

## Cap the spending of a request, and stop it

`token_budget` covers one agent's run. `Budget`, `Cost` and `Cancel` go in a `Context`, and every helper agent and team member in the request shares them.

```rust,no_run
use freyja::{Agent, Budget, Cancel, Context, Cost, Error, Run};
use std::time::Duration;

async fn bounded(agent: &Agent) -> Result<Run, Error> {
    let cancel = Cancel::new();
    let mut cx = Context::new();
    cx.insert(Budget::tokens(50_000));
    // Dollars per million input and output tokens. Use the provider's own prices.
    cx.insert(Cost::per_million(2.00, 8.00).limit(0.50));
    cx.insert(cancel.clone());

    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        cancel.cancel("took too long");
    });

    agent.ask("Summarise the repo").context(&cx).await
}
```

A limit ends the run with `StopReason::OverBudget`, and a cancel ends it with `StopReason::Stopped(reason)`. Both are `Ok`. A tool that is already running finishes.

## Talk to a running agent

```rust,no_run
use freyja::{Agent, JsonlStorage};

async fn steer(agent: Agent) -> Result<(), Box<dyn std::error::Error>> {
    let mut chat = agent.conversation(JsonlStorage::open("task.jsonl")?);
    let inbox = chat.inbox();
    let running = tokio::spawn(async move { chat.send("Fix the failing test").await });

    // Read with the next model call.
    inbox.send("The bug is in the parser");
    // Read when the agent would otherwise stop.
    inbox.follow_up("Now write the changelog entry");

    println!("{}", running.await??.answer);
    Ok(())
}
```

More: https://rizukirr.github.io/freyja-web/docs/guides/long-running-agents/ and https://rizukirr.github.io/freyja-web/docs/guides/cost/
