//! Build AI agents in Rust, on any model provider: one request model, four
//! wire dialects, any compatible endpoint.
//!
//! Freyja's core is a provider-neutral request/response model. You describe what
//! you want once, and an [`Agent`] runs it against any backend:
//!
//! ```no_run
//! # async fn run() -> Result<(), freyja::Error> {
//! use freyja::{Agent, Client, EndpointPreset};
//!
//! let client = Client::from_env(EndpointPreset::OpenAi)?;
//! let run = Agent::new(client).ask("Hello").await?;
//!
//! println!("{}", run.answer);
//! # Ok(())
//! # }
//! ```
//!
//! [`Client::generate`] and [`Client::stream`] are the low-level layer under `Agent`, for when you want one request and one response with no loop. See <https://rizukirr.github.io/freyja-web/docs/calling-the-model-directly>.
//!
//! # Design rules
//!
//! - **The neutral model never bends to a vendor.** Each provider owns its wire
//!   format and converts in both directions.
//! - **No silent degradation.** A capability a provider cannot express becomes
//!   [`Error::UnsupportedCapability`], not a quietly dropped field.
//! - **No invented defaults.** A `None` field means "the provider decides", so a
//!   request built for one backend stays portable to another.
//!
//! # Tool calling
//!
//! [`tool`] turns a typed function into a type implementing [`Tool`]. Its
//! parameters generate the JSON Schema sent to the model, and [`Tool::call`]
//! deserializes a requested call and serializes the result:
//!
//! ```
//! use freyja::{Context, Tool, tool};
//!
//! #[tool(description = "adds two numbers together", strict = true)]
//! fn add(a: i64, b: i64) -> i64 {
//!     a + b
//! }
//!
//! # tokio::runtime::Runtime::new().unwrap().block_on(async {
//! assert_eq!(add.definition().name, "add");
//! assert_eq!(add.call(r#"{"a":20,"b":22}"#, &Context::new()).await.unwrap(), "42");
//! # });
//! ```
//!
//! An [`Agent`] runs the tool round trip for you. When the model asks for a
//! tool, Freyja calls it, sends the result back, and repeats until the model
//! answers:
//!
//! ```no_run
//! # async fn run(client: freyja::Client) -> Result<(), freyja::Error> {
//! use freyja::{Agent, tool};
//!
//! #[tool(description = "adds two numbers together")]
//! fn add(a: i64, b: i64) -> i64 {
//!     a + b
//! }
//!
//! let agent = Agent::new(client).tool(add);
//! let run = agent.ask("What is 20 + 22?").await?;
//! println!("{}", run.answer);
//! # Ok(())
//! # }
//! ```
//!
//! # Streaming
//!
//! [`Sending::stream`] delivers the same answer as it arrives.
//! Fragments are not exposed: tool-call arguments and reasoning blobs are
//! assembled internally and surface only once complete, so no caller ever
//! stitches partial JSON.
//!
//! ```no_run
//! # async fn run(client: freyja::Client) -> Result<(), freyja::Error> {
//! use freyja::{Agent, AgentEvent, InMemoryStorage, StreamEvent};
//!
//! let agent = Agent::new(client);
//! let mut chat = agent.conversation(InMemoryStorage::new());
//! let run = chat
//!     .send("Hello").stream(|event| {
//!         if let AgentEvent::Model(StreamEvent::TextDelta(text)) = event {
//!             print!("{text}");
//!         }
//!     })
//!     .await?;
//! println!("\n{} turns", run.turns);
//! # Ok(())
//! # }
//! ```

#![deny(missing_docs)]

mod agent;
mod client;
pub mod dialect;
pub mod endpoint;
mod memory;
pub mod model;
mod retrieval;
mod storage;
/// Types and utilities for consuming streaming provider responses.
pub mod stream;
pub mod testing;
mod transport;

#[cfg(feature = "tracing")]
pub use agent::Tracing;
pub use agent::{
    Agent, AgentEvent, AgentTool, Asking, Budget, Cancel, Compact, Conversation, Cost, Decision,
    Flow, Hook, Inbox, Resuming, Run, Sending, StopReason, Team, ToolCall,
};
pub use client::batch::{Batch, BatchCounts, BatchOutcome, BatchRequest, BatchResult, BatchStatus};
pub use client::error;
pub use client::fallback::Fallback;
pub use client::provider::{Model, ModelFuture};
pub use client::recall::Recall;
pub use client::retry::Retry;
pub use client::{Client, Optional};
pub use dialect::Dialect;
pub use endpoint::{Auth, EndpointConfig, EndpointPreset, TokenLimitField};
pub use error::{Error, TransportError};
pub use freyja_macros::tool;
pub use memory::{
    HeuristicCounter, Memory, MemoryError, MemoryFuture, State, Summarize, Summarizer,
    TokenCounter, Window, window_by_groups, window_by_tokens,
};
pub use model::{
    Context, EmbedRequest, Embeddings, GenerateRequest, GenerateResponse, InputContent, Message,
    MeteredFuture, OutputContent, ReasoningEffort, ResponseFormat, ResponseStatus, Role, Tool,
    ToolChoice, ToolDefinition, ToolError, ToolFuture, Usage, cosine_similarity, strict_schema,
};
pub use retrieval::{
    Document, EmbedFuture, Embedder, Hit, InMemoryVectors, Index, IndexTool, VectorStore, keywords,
};
pub use storage::{InMemoryStorage, JsonlStorage, Storage, StorageError, StorageFuture};
pub use stream::{EventStream, StreamEvent};

/// Private dependencies used by generated code.
#[doc(hidden)]
pub mod __private {
    pub use schemars;
    pub use serde;
    pub use serde_json;

    /// What a `#[tool]` sends the model for a returned value: the text itself
    /// when the value serializes to a JSON string, the JSON otherwise.
    pub fn tool_output<T: serde::Serialize + ?Sized>(
        value: &T,
    ) -> Result<String, serde_json::Error> {
        let json = serde_json::to_string(value)?;
        if json.starts_with('"') {
            serde_json::from_str(&json)
        } else {
            Ok(json)
        }
    }
}
