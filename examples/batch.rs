//! One "hi" sent as a batch to OpenAI and to Anthropic, waited for, and read.
//!
//! Needs `OPENAI_API_KEY` and `ANTHROPIC_API_KEY`. Batches usually end in
//! minutes, and this gives up after an hour.

use freyja::{
    BatchOutcome, BatchRequest, BatchStatus, Client, EndpointPreset, GenerateRequest, Message, Role,
};
use std::time::Duration;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let clients = [
        Client::from_env(
            EndpointPreset::OpenAi
                .config()
                .default_model("gpt-5.4-mini"),
        )?,
        Client::from_env(EndpointPreset::Anthropic)?,
    ];
    let request = GenerateRequest::new()
        .message(Message::text(Role::System, "Reply with exactly: hi"))
        .message(Message::text(Role::User, "hi"));

    for client in &clients {
        let batch = client
            .submit_batch(&[BatchRequest::new("hi", request.clone())])
            .await?;
        let name = &client.config().name;
        println!("{name}: submitted {}", batch.id);
        let mut waited = Duration::ZERO;
        loop {
            let status = client.batch(&batch.id).await?.status;
            if status == BatchStatus::Ended {
                break;
            }
            if status == BatchStatus::Failed || waited >= Duration::from_secs(3_600) {
                return Err(format!("{name}: batch {} is {status:?}", batch.id).into());
            }
            tokio::time::sleep(Duration::from_secs(30)).await;
            waited += Duration::from_secs(30);
        }
        for result in client.batch_results(&batch.id).await? {
            match result.outcome {
                BatchOutcome::Succeeded(response) => {
                    println!("{name}: {} = {:?}", result.id, response.output_text())
                }
                other => println!("{name}: {} = {other:?}", result.id),
            }
        }
    }
    Ok(())
}
