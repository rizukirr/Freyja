//! Provider-neutral request and response types.

mod embed;
mod message;
mod request;
mod response;
mod schema;
mod tools;

pub use embed::{EmbedRequest, Embeddings, cosine_similarity};
pub use message::{InputContent, Message, ReasoningEffort, Role};
pub use request::GenerateRequest;
pub use response::{GenerateResponse, OutputContent, ResponseStatus, Usage};
pub(crate) use schema::grammar_schema;
pub use schema::{ResponseFormat, strict_schema};
pub use tools::{
    Context, FnTool, MeteredFuture, Tool, ToolChoice, ToolDefinition, ToolError, ToolFuture,
};

pub(crate) use request::merge_into;
