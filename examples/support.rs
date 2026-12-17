//! A customer support agent. It answers from help articles, looks up orders,
//! and refunds an order only after a person approves.
//!
//! Needs `OPENAI_API_KEY`. Run with `cargo run --example support` and type
//! messages. The conversation is kept in `support-chat.jsonl`, so a second run
//! carries on where the first stopped.
//!
//! `cargo run --example support -- eval` asks the agent five questions three
//! times each and prints how many answers passed.

use freyja::testing::{Eval, called, contains};
use freyja::{Agent, Client, Decision, EndpointPreset, Index, JsonlStorage, StopReason, tool};
use std::io::{self, BufRead, Write};

#[tool(
    description = "Looks up an order by the id the customer gave, and returns its status and total"
)]
fn lookup_order(order_id: String) -> String {
    match order_id.as_str() {
        "A1001" => "A1001: shipped on 2 December, arriving 5 December, total $42.00".to_string(),
        "A1002" => "A1002: delivered on 1 December, total $18.50".to_string(),
        _ => format!("no order with id {order_id}"),
    }
}

#[tool(description = "Refunds an order in full. A person approves every refund before it runs")]
fn refund_order(order_id: String, reason: String) -> String {
    format!("refund issued for {order_id}: {reason}")
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::from_env(
        EndpointPreset::OpenAi
            .config()
            .default_model("gpt-5.4-mini"),
    )?;

    let help = Index::new(client.clone(), "text-embedding-3-small");
    help.add([
        "Refunds go back to the original payment method within 5 business days.",
        "Orders can be returned within 30 days of delivery.",
        "Standard shipping takes 3 to 5 business days. Express shipping takes 1 to 2.",
        "Error E1042 at checkout means the bank declined the card.",
    ])
    .await?;

    let agent = Agent::new(client)
        .system(
            "You are a support agent for an online shop. Search the help articles before \
             answering a question about policy, and answer only from them. Look up an order \
             before talking about it, and ask for the order id if the customer gave none. When \
             a customer asks for a refund, call refund_order without asking them to confirm, \
             since a person approves it. Keep answers short.",
        )
        .tool(
            help.into_tool("search_help", "Searches the help articles", 3)
                .hybrid(),
        )
        .tool(lookup_order)
        .tool(refund_order)
        .guard(|call, _cx| match call.name.as_str() {
            "refund_order" => Decision::Ask,
            _ => Decision::Allow,
        })
        .max_turns(8);

    if std::env::args().nth(1).as_deref() == Some("eval") {
        let report = Eval::new()
            .case("How long does a refund take?", contains("5 business days"))
            .case("What does error E1042 mean?", contains("declined"))
            .case("Where is order A1001?", called("lookup_order"))
            // With no order id, it should ask for one instead of guessing.
            .case("Where is my order?", |trial| !called("lookup_order")(trial))
            .case("Order A1002 arrived broken, please refund it.", |trial| {
                trial.run.stop == StopReason::Paused
            })
            .repeat(3)
            .run(&agent)
            .await;
        println!("{report}");
        return Ok(());
    }

    let mut chat = agent.conversation(JsonlStorage::open("support-chat.jsonl")?);
    let mut lines = io::stdin().lock().lines();
    loop {
        print!("you> ");
        io::stdout().flush()?;
        let Some(line) = lines.next() else { break };
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }

        let mut run = chat.send(line.trim()).await?;
        while run.stop == StopReason::Paused {
            for call in chat.pending().await? {
                println!("approval needed: {} {}", call.name, call.arguments);
            }
            print!("approve? [y/n] ");
            io::stdout().flush()?;
            let approved = matches!(lines.next(), Some(Ok(answer)) if answer.trim() == "y");
            run = chat
                .resume(|_call| {
                    if approved {
                        Decision::Allow
                    } else {
                        Decision::Deny("a support lead did not approve it".to_string())
                    }
                })
                .await?;
        }
        println!("agent> {}", run.answer);
    }
    Ok(())
}
