//! A conversation about one PDF, without text extraction or an index.
//!
//! Needs `ANTHROPIC_API_KEY`. Pass the PDF's path:
//!
//! ```text
//! cargo run --example ask_pdf -- contract.pdf
//! ```
//!
//! The "Chat with a PDF" recipe on the docs site explains each part.

use freyja::{Agent, Client, EndpointPreset, InputContent, Message, Retry, Role};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .ok_or("usage: cargo run --example ask_pdf -- <file.pdf>")?;

    let client = Client::from_env(EndpointPreset::Anthropic)?;
    let agent = Agent::new(Retry::new(client, |wait| tokio::time::sleep(wait))).system(
        "Answer only from the attached document. When it does not say, answer: not stated.",
    );
    let mut chat = agent.conversation(Vec::new());

    let pdf = std::fs::read(&path)?;
    let first = chat
        .send(Message::new(
            Role::User,
            [
                InputContent::file(pdf, "application/pdf"),
                InputContent::Text("What is this document about, in one sentence?".into()),
            ],
        ))
        .await?;
    println!("{}", first.answer);

    let second = chat.send("Who wrote it?").await?;
    println!("{}", second.answer);
    println!(
        "{} of {} input tokens read from cache",
        second.usage.cached_input_tokens, second.usage.input_tokens
    );
    Ok(())
}
