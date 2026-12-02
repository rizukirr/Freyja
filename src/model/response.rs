use super::{InputContent, Message, Role};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A provider-neutral generation response.
///
/// More fields may be added later.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct GenerateResponse {
    /// Provider-assigned response id.
    pub id: String,
    /// Model that served the request.
    pub model: String,
    /// Why the response ended.
    pub status: ResponseStatus,
    /// Parts the model produced.
    pub content: Vec<OutputContent>,
    /// Token accounting when reported.
    pub usage: Option<Usage>,
    /// Unmodelled provider fields, preserved verbatim.
    pub provider_metadata: Option<Value>,
}

impl GenerateResponse {
    /// Concatenates every text part.
    pub fn output_text(&self) -> String {
        self.content
            .iter()
            .filter_map(|item| match item {
                OutputContent::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }
    /// Iterates requested tool calls.
    pub fn tool_calls(&self) -> impl Iterator<Item = (&str, &str, &str)> {
        self.content.iter().filter_map(|item| match item {
            OutputContent::ToolCall {
                id,
                name,
                arguments,
            } => Some((id.as_str(), name.as_str(), arguments.as_str())),
            _ => None,
        })
    }
    /// Reports whether the model requested a tool call.
    pub fn has_tool_calls(&self) -> bool {
        self.tool_calls().next().is_some()
    }
    /// Converts this response into the assistant turn for a follow-up request.
    pub fn to_message(&self) -> Message {
        let content = self
            .content
            .iter()
            .map(|item| match item {
                OutputContent::Text(text) | OutputContent::Refusal(text) => {
                    InputContent::Text(text.clone())
                }
                OutputContent::ToolCall {
                    id,
                    name,
                    arguments,
                } => InputContent::ToolCall {
                    id: id.clone(),
                    name: name.clone(),
                    arguments: arguments.clone(),
                },
                OutputContent::Reasoning { data } => InputContent::Reasoning { data: data.clone() },
            })
            .collect();
        Message {
            role: Role::Assistant,
            content,
        }
    }

    /// A response with `status` and `content`, for tests and models of your
    /// own. `id` and `model` start empty, `usage` and `provider_metadata`
    /// unset. Set the public fields to change them.
    pub fn new(status: ResponseStatus, content: Vec<OutputContent>) -> Self {
        Self {
            id: String::new(),
            model: String::new(),
            status,
            content,
            usage: None,
            provider_metadata: None,
        }
    }
}

/// Why a response ended.
///
/// More variants may be added later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ResponseStatus {
    /// Finished normally.
    Completed,
    /// Cut short.
    Incomplete,
    /// Waiting for tool results.
    RequiresAction,
    /// The provider failed.
    Failed,
    /// An unmodelled status.
    Other(String),
}

/// One part of what the model produced.
///
/// More variants may be added later.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum OutputContent {
    /// Generated text.
    Text(String),
    /// A refusal.
    Refusal(String),
    /// A requested tool call.
    ToolCall {
        /// Correlation id.
        id: String,
        /// Tool name.
        name: String,
        /// Raw JSON arguments.
        arguments: String,
    },
    /// Opaque provider state that must be replayed unchanged.
    Reasoning {
        /// Provider representation.
        data: Value,
    },
}

/// Token accounting for one request.
///
/// More fields may be added later.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Usage {
    /// Prompt tokens.
    pub input_tokens: u64,
    /// Generated tokens.
    pub output_tokens: u64,
    /// Total billed tokens.
    pub total_tokens: u64,
    /// The part of `input_tokens` read from the provider's prompt cache,
    /// which providers bill at a fraction of the input price.
    #[serde(default)]
    pub cached_input_tokens: u64,
    /// The part of `input_tokens` written to the prompt cache for later
    /// requests to read. Anthropic bills it above the input price.
    #[serde(default)]
    pub cache_write_tokens: u64,
}

impl std::ops::AddAssign for Usage {
    fn add_assign(&mut self, other: Self) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.total_tokens += other.total_tokens;
        self.cached_input_tokens += other.cached_input_tokens;
        self.cache_write_tokens += other.cache_write_tokens;
    }
}

impl Usage {
    /// Counts for one request, with `total_tokens` set to their sum.
    /// Overwrite the field when a provider reports another total.
    pub fn new(input_tokens: u64, output_tokens: u64) -> Self {
        Self {
            input_tokens,
            output_tokens,
            total_tokens: input_tokens + output_tokens,
            cached_input_tokens: 0,
            cache_write_tokens: 0,
        }
    }

    /// Sets how much of `input_tokens` was read from and written to the
    /// prompt cache.
    pub fn cached(mut self, read: u64, written: u64) -> Self {
        self.cached_input_tokens = read;
        self.cache_write_tokens = written;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn response_converts_into_an_assistant_turn() {
        let response = GenerateResponse {
            id: "resp_1".into(),
            model: "test".into(),
            status: ResponseStatus::RequiresAction,
            content: vec![
                OutputContent::Text("thinking".into()),
                OutputContent::ToolCall {
                    id: "call_1".into(),
                    name: "add".into(),
                    arguments: "{\"a\":1,\"b\":2}".into(),
                },
            ],
            usage: None,
            provider_metadata: None,
        };
        assert!(response.has_tool_calls());
        assert_eq!(
            response.tool_calls().collect::<Vec<_>>(),
            vec![("call_1", "add", "{\"a\":1,\"b\":2}")]
        );
        assert_eq!(response.to_message().role, Role::Assistant);
    }
}
