use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

/// A single conversation turn.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[non_exhaustive]
pub struct Message {
    /// Who produced this turn.
    pub role: Role,
    /// The parts making up this turn.
    ///
    /// Shared rather than owned, so cloning a message, which loading a
    /// transcript and recalling it through a [`crate::Memory`] both do on
    /// every send, copies a pointer instead of every string in it. Build one
    /// from a `Vec` with `.into()`, and to change the parts, collect new ones.
    pub content: Arc<[InputContent]>,
}

impl Message {
    /// Creates a message from a role and raw parts.
    pub fn new(role: Role, content: impl Into<Arc<[InputContent]>>) -> Self {
        Self {
            role,
            content: content.into(),
        }
    }
    /// Creates a single-part text message.
    pub fn text(role: Role, text: impl Into<String>) -> Self {
        Self {
            role,
            content: Arc::new([InputContent::Text(text.into())]),
        }
    }
    /// Creates the turn that carries a tool result back to the model.
    pub fn tool_result(call_id: impl Into<String>, output: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            content: Arc::new([InputContent::ToolResult {
                call_id: call_id.into(),
                output: output.into(),
            }]),
        }
    }
}

/// A bare string sent into a conversation is a user turn.
///
/// This is what lets [`crate::Conversation::send`] take one method rather than
/// two: `send("hi")` and `send(Message::new(Role::User, blocks))` are the same
/// call, so rich content is never a second API.
impl From<&str> for Message {
    fn from(text: &str) -> Self {
        Message::text(Role::User, text)
    }
}

impl From<String> for Message {
    fn from(text: String) -> Self {
        Message::text(Role::User, text)
    }
}

/// Who produced a conversation turn.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Instructions that frame the whole conversation.
    System,
    /// Application developer instructions.
    Developer,
    /// The end user.
    User,
    /// The model.
    Assistant,
    /// A tool result.
    Tool,
}

/// One part of a conversation turn sent to the model.
///
/// More variants may be added later.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[non_exhaustive]
pub enum InputContent {
    /// Plain text.
    Text(String),
    /// An image URL or data URI. [`InputContent::image`] makes one from
    /// bytes.
    ImageUrl(String),
    /// A file the model reads, such as a PDF: a `data:` URI holding its bytes,
    /// or an `https` link the provider downloads. [`InputContent::file`]
    /// makes one from bytes.
    FileUrl(String),
    /// A recording the model listens to: a `data:` URI holding its bytes, or
    /// a link on the providers that take one. [`InputContent::audio`] makes
    /// one from bytes.
    AudioUrl(String),
    /// A previously made tool call on an assistant turn.
    ToolCall {
        /// Correlation id.
        id: String,
        /// Tool name.
        name: String,
        /// Raw JSON arguments.
        arguments: String,
    },
    /// The result of running a tool on a tool turn.
    ToolResult {
        /// The answered call id.
        call_id: String,
        /// JSON or text output.
        output: String,
    },
    /// Opaque provider state that must be replayed unchanged.
    Reasoning {
        /// Provider representation.
        data: Value,
    },
}

impl InputContent {
    /// A file from its bytes and media type, such as `"application/pdf"` or
    /// `"text/plain"`, for the model to read.
    ///
    /// ```
    /// use freyja::{InputContent, Message, Role};
    ///
    /// # fn run() -> std::io::Result<()> {
    /// let bytes = std::fs::read("contract.pdf")?;
    /// let message = Message::new(
    ///     Role::User,
    ///     vec![
    ///         InputContent::file(bytes, "application/pdf"),
    ///         InputContent::Text("What is the notice period?".into()),
    ///     ],
    /// );
    /// # Ok(())
    /// # }
    /// ```
    pub fn file(bytes: impl AsRef<[u8]>, media_type: &str) -> Self {
        Self::FileUrl(data_uri(bytes.as_ref(), media_type))
    }

    /// A recording from its bytes and media type, such as `"audio/wav"` or
    /// `"audio/mpeg"`.
    pub fn audio(bytes: impl AsRef<[u8]>, media_type: &str) -> Self {
        Self::AudioUrl(data_uri(bytes.as_ref(), media_type))
    }

    /// An image from its bytes and media type, such as `"image/png"`.
    pub fn image(bytes: impl AsRef<[u8]>, media_type: &str) -> Self {
        Self::ImageUrl(data_uri(bytes.as_ref(), media_type))
    }
}

/// `data:<media type>;base64,<bytes>`, the form every provider takes.
fn data_uri(bytes: &[u8], media_type: &str) -> String {
    use base64::Engine;
    format!(
        "data:{media_type};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

/// How much internal reasoning the model should spend before answering.
///
/// More levels may be added later.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum ReasoningEffort {
    /// No internal reasoning.
    None,
    /// Low effort.
    Low,
    /// Medium effort.
    Medium,
    /// High effort.
    High,
    /// Above high effort.
    Xhigh,
    /// The highest effort the provider supports.
    Max,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_become_a_data_uri() {
        assert_eq!(
            InputContent::file(b"%PDF", "application/pdf"),
            InputContent::FileUrl("data:application/pdf;base64,JVBERg==".into())
        );
        assert_eq!(
            InputContent::image([1u8, 2, 3], "image/png"),
            InputContent::ImageUrl("data:image/png;base64,AQID".into())
        );
        assert_eq!(
            InputContent::audio([1u8, 2, 3], "audio/wav"),
            InputContent::AudioUrl("data:audio/wav;base64,AQID".into())
        );
    }

    #[test]
    fn a_file_survives_serde() {
        let part = InputContent::file(b"%PDF", "application/pdf");
        let json = serde_json::to_string(&part).unwrap();
        assert_eq!(serde_json::from_str::<InputContent>(&json).unwrap(), part);
    }
    #[test]
    fn tool_result_builds_a_tool_turn() {
        let message = Message::tool_result("call_1", "3");
        assert_eq!(message.role, Role::Tool);
        assert_eq!(
            message.content[..],
            [InputContent::ToolResult {
                call_id: "call_1".into(),
                output: "3".into()
            }]
        );
    }
}
