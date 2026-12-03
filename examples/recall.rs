//! A fact remembered in an index and recalled into a question to Anthropic.
//!
//! Needs `OPENAI_API_KEY` for the embeddings and `ANTHROPIC_API_KEY`.

use freyja::{Agent, Client, EndpointPreset, Index, Recall};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let embedder = Client::from_env(EndpointPreset::OpenAi)?;
    let facts = Index::new(embedder, "text-embedding-3-small");
    facts.add(["The user's name is Hi."]).await?;

    let model = Recall::new(Client::from_env(EndpointPreset::Anthropic)?, facts);
    let agent = Agent::new(model).system("Reply with only the user's name.");
    let run = agent.ask("What is my name?").await?;
    println!("{}", run.answer);
    Ok(())
}
