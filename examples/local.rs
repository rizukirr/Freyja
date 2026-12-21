//! An agent on a model running on your own machine, with no API key.
//!
//! Start Ollama and pull a model that can call tools, then run the example:
//!
//! ```text
//! ollama pull qwen3
//! cargo run --example local
//! ```
//!
//! Any OpenAI-compatible server works. Set `LOCAL_BASE_URL` and `LOCAL_MODEL`
//! to use another one, such as llama.cpp on `http://localhost:8080/v1`.

use freyja::{Agent, Client, Dialect, tool};

#[tool(description = "Adds two numbers")]
fn add(a: i64, b: i64) -> i64 {
    a + b
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let base_url =
        std::env::var("LOCAL_BASE_URL").unwrap_or_else(|_| "http://localhost:11434/v1".into());
    let model = std::env::var("LOCAL_MODEL").unwrap_or_else(|_| "qwen3".into());

    // A local server started without a key ignores this one.
    let client = Client::custom(Dialect::OpenAiChat, "local", base_url, "none");
    let agent = Agent::new(client)
        .model(model)
        .tool(add)
        .system("Use the add tool for arithmetic. Answer in one short sentence.");

    let run = agent.ask("What is 20 + 22?").await?;
    println!("{}", run.answer);
    Ok(())
}
