//! Outbound wire structures for the Anthropic Messages API.

use crate::dialect::{file, refusal};
use crate::endpoint::EndpointConfig;
use crate::error::Error;
use crate::model::{
    GenerateRequest, InputContent, ReasoningEffort, ResponseFormat, Role, ToolChoice,
    grammar_schema,
};
use serde::Serialize;
use serde_json::Value;

/// Anthropic is the only supported provider that *requires* `max_tokens` on
/// every request, so this is the one place Freyja has to invent a value. It is a
/// cap, not a target: the model stops early on its own. Set
/// [`GenerateRequest::max_tokens`] to override.
const DEFAULT_MAX_TOKENS: u32 = 16_000;

#[derive(Serialize)]
pub struct Request<'a> {
    model: String,
    max_tokens: u32,
    messages: Vec<MessageWire<'a>>,
    /// One text, or one block of it with a cache mark of its own. The mark on
    /// the whole request moves with the last message, so once a window drops
    /// older messages nothing it cached matches. This one still does.
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<Value>,
    /// Asks for the prompt to be cached, up to and including the last
    /// message, so the next turn reads what this one wrote. Verified live:
    /// without it nothing is cached, and with it the second of two identical
    /// requests read the whole prompt from cache.
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<ToolWire<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    metadata: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream: Option<bool>,
}

/// Unlike OpenAI and Gemini, Anthropic nests: tool calls and tool results are
/// content blocks inside a message, not siblings of it. There are only two
/// roles on the wire, and tool results ride on a `user` turn.
#[derive(Serialize)]
struct MessageWire<'a> {
    role: &'static str,
    content: Vec<BlockWire<'a>>,
}

/// Whether every block in a turn is a `tool_result`.
///
/// An empty turn is not, since it carries nothing to merge.
fn only_tool_results(blocks: &[BlockWire<'_>]) -> bool {
    !blocks.is_empty()
        && blocks
            .iter()
            .all(|block| matches!(block, BlockWire::Typed(TypedBlockWire::ToolResult { .. })))
}

#[derive(Serialize)]
#[serde(untagged)]
enum BlockWire<'a> {
    /// A block Freyja models.
    Typed(TypedBlockWire<'a>),
    /// A block preserved from a previous response and replayed verbatim, such
    /// as a signed `thinking` block the model requires back unchanged.
    Raw(&'a Value),
}

#[derive(Serialize)]
#[serde(tag = "type")]
enum TypedBlockWire<'a> {
    #[serde(rename = "text")]
    Text { text: &'a str },
    #[serde(rename = "image")]
    Image { source: ImageSourceWire<'a> },
    #[serde(rename = "document")]
    Document { source: DocumentSourceWire<'a> },
    #[serde(rename = "tool_use")]
    ToolUse {
        id: &'a str,
        name: &'a str,
        /// A structured object, not a JSON string as on OpenAI.
        input: Value,
    },
    #[serde(rename = "tool_result")]
    ToolResult {
        tool_use_id: &'a str,
        content: &'a str,
    },
}

/// Where an image comes from. A data URI is split in place, so its base64
/// payload, usually the largest thing in a request, is never copied.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum ImageSourceWire<'a> {
    Url { url: &'a str },
    Base64 { media_type: &'a str, data: &'a str },
}

/// Where a document comes from. Verified live: a PDF as base64 or a URL, and
/// plain text as text, were all read. A `base64` source takes PDF only and
/// says so by name, so other types are sent and the endpoint answers.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum DocumentSourceWire<'a> {
    Url { url: &'a str },
    Base64 { media_type: &'a str, data: &'a str },
    Text { media_type: &'a str, data: String },
}

#[derive(Serialize)]
struct ToolWire<'a> {
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
    input_schema: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    strict: Option<bool>,
}

impl<'a> Request<'a> {
    /// Converts a neutral request into this dialect's wire format.
    pub(crate) fn build(
        value: &'a GenerateRequest,
        config: &EndpointConfig,
    ) -> Result<Self, Error> {
        // Anthropic keeps no server-side transcript; the full history goes on
        // every request, so there is nothing to continue from.
        if value.previous_response_id.is_some() {
            return Err(refusal::unsupported(
                config,
                refusal::CONVERSATION_CONTINUATION,
            ));
        }

        let mut system: Vec<&str> = Vec::new();
        let mut messages: Vec<MessageWire<'a>> = Vec::with_capacity(value.messages.len());

        for message in &value.messages {
            if matches!(message.role, Role::System | Role::Developer) {
                for content in message.content.iter() {
                    match content {
                        InputContent::Text(text) => system.push(text),
                        _ => {
                            return Err(refusal::unsupported(config, refusal::NON_TEXT_SYSTEM));
                        }
                    }
                }
                continue;
            }

            // Tool results are user-turn blocks here, so Role::Tool collapses
            // into "user". They do not merge themselves: every `tool_result`
            // answering one `tool_use` turn must be in the single message
            // immediately after it, and two consecutive user turns each
            // holding one result are rejected. Measured against an
            // Anthropic-compatible endpoint, which answers a split pair with
            // `tool_use` ids were found without `tool_result` blocks
            // immediately after. The merge happens below, at the push.
            let role = if message.role == Role::Assistant {
                "assistant"
            } else {
                "user"
            };

            let mut content = Vec::new();
            for part in message.content.iter() {
                match part {
                    InputContent::Text(text) => {
                        content.push(BlockWire::Typed(TypedBlockWire::Text { text }));
                    }
                    InputContent::ImageUrl(url) => {
                        if message.role != Role::User {
                            return Err(refusal::unsupported(config, refusal::IMAGES_OUTSIDE_USER));
                        }
                        content.push(BlockWire::Typed(TypedBlockWire::Image {
                            source: image_source(url, config)?,
                        }));
                    }
                    InputContent::AudioUrl(_) => {
                        return Err(refusal::unsupported(config, refusal::AUDIO_INPUT));
                    }
                    // Any role. Verified live: a document on an assistant
                    // turn was accepted, where an image is refused.
                    InputContent::FileUrl(url) => {
                        content.push(BlockWire::Typed(TypedBlockWire::Document {
                            source: document_source(url, config)?,
                        }));
                    }
                    InputContent::ToolCall {
                        id,
                        name,
                        arguments,
                    } => {
                        content.push(BlockWire::Typed(TypedBlockWire::ToolUse {
                            id,
                            name,
                            input: parse_arguments(arguments, config)?,
                        }));
                    }
                    InputContent::ToolResult { call_id, output } => {
                        content.push(BlockWire::Typed(TypedBlockWire::ToolResult {
                            tool_use_id: call_id,
                            content: output,
                        }));
                    }
                    InputContent::Reasoning { data } => {
                        content.push(BlockWire::Raw(data));
                    }
                }
            }

            // A turn with no blocks is rejected by the API, so drop it.
            if content.is_empty() {
                continue;
            }

            // The agent loop emits one message per tool result, which is what
            // the OpenAI Chat dialect requires and what this one forbids, so
            // the two shapes are reconciled here rather than upstream.
            match messages.last_mut() {
                Some(previous)
                    if previous.role == role
                        && only_tool_results(&previous.content)
                        && only_tool_results(&content) =>
                {
                    previous.content.append(&mut content);
                }
                _ => messages.push(MessageWire { role, content }),
            }
        }

        let mut output_config = serde_json::Map::new();
        let mut thinking = None;

        if let Some(effort) = value.reasoning_effort {
            match effort {
                // The closest honest mapping: no reasoning at all.
                ReasoningEffort::None => {
                    thinking = Some(serde_json::json!({"type": "disabled"}));
                }
                other => {
                    output_config.insert("effort".into(), serde_json::to_value(other).unwrap());
                }
            }
        }

        if let Some(format) = &value.response_format {
            match format {
                // The API's own default.
                ResponseFormat::Text => {}
                ResponseFormat::JsonObject => {
                    return Err(refusal::unsupported(config, refusal::SCHEMALESS_JSON));
                }
                ResponseFormat::JsonSchema { schema, .. } => {
                    output_config.insert(
                        "format".into(),
                        serde_json::json!({"type": "json_schema", "schema": grammar_schema(schema)}),
                    );
                }
            }
        }

        let tool_choice = value.tool_choice.as_ref().map(|choice| match choice {
            ToolChoice::Auto => serde_json::json!({"type": "auto"}),
            ToolChoice::None => serde_json::json!({"type": "none"}),
            // "any" is Anthropic's spelling of "some tool, your pick".
            ToolChoice::Required => serde_json::json!({"type": "any"}),
            ToolChoice::Named(name) => serde_json::json!({"type": "tool", "name": name}),
        });

        Ok(Self {
            model: config.model_for(value)?,
            max_tokens: value.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
            messages,
            system: (!system.is_empty()).then(|| {
                let text = system.join("\n\n");
                match config.prompt_cache {
                    true => serde_json::json!([{
                        "type": "text",
                        "text": text,
                        "cache_control": {"type": "ephemeral"}
                    }]),
                    false => Value::String(text),
                }
            }),
            temperature: value.temperature,
            top_p: value.top_p,
            thinking,
            output_config: (!output_config.is_empty()).then_some(Value::Object(output_config)),
            cache_control: config
                .prompt_cache
                .then(|| serde_json::json!({"type": "ephemeral"})),
            tools: value
                .tools
                .iter()
                .map(|tool| ToolWire {
                    name: &tool.name,
                    description: tool.description.as_deref(),
                    // A strict tool goes through the same grammar as an
                    // output schema, and is rejected for the same keywords.
                    input_schema: if tool.strict == Some(true) {
                        grammar_schema(&tool.schema())
                    } else {
                        tool.schema()
                    },
                    strict: tool.strict,
                })
                .collect(),
            tool_choice,
            metadata: value.metadata.as_ref(),
            stream: None,
        })
    }

    /// Marks this body as a streaming request.
    pub(crate) fn streaming(mut self) -> Self {
        self.stream = Some(true);
        self
    }
}

/// Anthropic wants tool arguments as a structured object, so the neutral JSON
/// string is parsed here. An empty string means "no arguments".
fn parse_arguments(raw: &str, config: &EndpointConfig) -> Result<Value, Error> {
    if raw.trim().is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(value @ Value::Object(_)) => Ok(value),
        _ => Err(Error::InvalidRequest {
            endpoint: config.name.clone(),
            message: format!(
                "tool call arguments must be a JSON object; Anthropic rejects anything else, got '{raw}'"
            ),
        }),
    }
}

/// Builds an image source block. Anthropic distinguishes remote URLs from
/// inline base64, so a data URI has to be split into its media type and payload
/// rather than passed through as a URL.
fn image_source<'a>(url: &'a str, config: &EndpointConfig) -> Result<ImageSourceWire<'a>, Error> {
    let Some(rest) = url.strip_prefix("data:") else {
        return Ok(ImageSourceWire::Url { url });
    };

    let invalid = || Error::InvalidRequest {
        endpoint: config.name.clone(),
        message: "image data URIs must be of the form 'data:<media-type>;base64,<data>'".into(),
    };

    let (media_type, data) = rest.split_once(',').ok_or_else(invalid)?;
    let media_type = media_type.strip_suffix(";base64").ok_or_else(invalid)?;

    Ok(ImageSourceWire::Base64 { media_type, data })
}

/// A file part as a document source. Plain text goes as text, the only
/// shape that takes it.
fn document_source<'a>(
    url: &'a str,
    config: &EndpointConfig,
) -> Result<DocumentSourceWire<'a>, Error> {
    Ok(match file::source(url, config)? {
        file::Source::Link(url) => DocumentSourceWire::Url { url },
        file::Source::Data { media_type, data }
            if file::essence(media_type).eq_ignore_ascii_case("text/plain") =>
        {
            use base64::Engine;
            let text = base64::engine::general_purpose::STANDARD
                .decode(data)
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .ok_or_else(|| Error::InvalidRequest {
                    endpoint: config.name.clone(),
                    message: "a text/plain file must be base64 of UTF-8 text".into(),
                })?;
            DocumentSourceWire::Text {
                media_type,
                data: text,
            }
        }
        file::Source::Data { media_type, data } => DocumentSourceWire::Base64 { media_type, data },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialect::anthropic::response::{Response, parse};
    use crate::model::{GenerateResponse, ResponseStatus};
    use crate::{Dialect, Message, Preset};

    /// The shipped endpoint for this dialect, so tests cover the real defaults.
    fn config() -> EndpointConfig {
        Preset::Anthropic.config()
    }

    #[test]
    fn the_prompt_is_cached_unless_turned_off() {
        let request = GenerateRequest::new()
            .message(Message::text(Role::System, "Be concise"))
            .message(Message::text(Role::User, "hi"));
        let on = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();
        assert_eq!(
            on["system"][0]["cache_control"],
            serde_json::json!({"type": "ephemeral"})
        );
        assert_eq!(
            on["cache_control"],
            serde_json::json!({"type": "ephemeral"})
        );

        let off_config = config().prompt_cache(false);
        let off = serde_json::to_value(Request::build(&request, &off_config).unwrap()).unwrap();
        assert!(off.get("cache_control").is_none());
        assert_eq!(off["system"], "Be concise");
    }

    #[test]
    fn audio_is_refused() {
        let request = GenerateRequest::new().message(Message::new(
            Role::User,
            vec![InputContent::audio(b"RIFF", "audio/wav")],
        ));
        let error = Request::build(&request, &config()).err().unwrap();
        assert!(
            matches!(error, Error::UnsupportedCapability { capability, .. } if capability == refusal::AUDIO_INPUT)
        );
    }

    fn files(role: Role) -> GenerateRequest {
        GenerateRequest::new().message(Message::new(
            role,
            vec![
                InputContent::file(b"%PDF", "application/pdf"),
                InputContent::FileUrl("https://e.test/a.pdf".into()),
            ],
        ))
    }

    #[test]
    fn a_file_goes_as_a_document_block() {
        let json =
            serde_json::to_value(Request::build(&files(Role::User), &config()).unwrap()).unwrap();
        let content = &json["messages"][0]["content"];
        assert_eq!(
            content[0],
            serde_json::json!({"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "JVBERg=="}})
        );
        assert_eq!(
            content[1],
            serde_json::json!({"type": "document", "source": {"type": "url", "url": "https://e.test/a.pdf"}})
        );
    }

    #[test]
    fn plain_text_goes_as_a_text_source() {
        let request = GenerateRequest::new().message(Message::new(
            Role::User,
            vec![InputContent::file("hi", "text/plain")],
        ));
        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();
        assert_eq!(
            json["messages"][0]["content"][0]["source"],
            serde_json::json!({"type": "text", "media_type": "text/plain", "data": "hi"})
        );
    }

    #[test]
    fn plain_text_with_a_charset_still_goes_as_text() {
        let request = GenerateRequest::new().message(Message::new(
            Role::User,
            vec![InputContent::file("hi", "text/plain; charset=utf-8")],
        ));
        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();
        assert_eq!(json["messages"][0]["content"][0]["source"]["type"], "text");
    }

    #[test]
    fn a_document_is_sent_on_an_assistant_turn() {
        assert!(Request::build(&files(Role::Assistant), &config()).is_ok());
    }

    #[test]
    fn maps_neutral_request_to_anthropic_wire_format() {
        let request = GenerateRequest::new()
            .message(Message::text(Role::System, "Be concise"))
            .message(Message::text(Role::User, "Hello"))
            .max_tokens(42);

        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();

        assert_eq!(json["model"], "claude-opus-5");
        assert_eq!(json["system"][0]["text"], "Be concise");
        assert_eq!(json["max_tokens"], 42);
        assert_eq!(json["messages"][0]["role"], "user");
        assert_eq!(json["messages"][0]["content"][0]["type"], "text");
        assert_eq!(json["messages"][0]["content"][0]["text"], "Hello");
    }

    #[test]
    fn supplies_the_required_max_tokens_when_the_caller_does_not() {
        let request = GenerateRequest::new().message(Message::text(Role::User, "Hello"));

        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();

        assert_eq!(json["max_tokens"], DEFAULT_MAX_TOKENS);
    }

    #[test]
    fn omits_capabilities_the_caller_did_not_ask_for() {
        let request = GenerateRequest::new().message(Message::text(Role::User, "Hello"));

        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();

        assert!(json.get("thinking").is_none());
        assert!(json.get("output_config").is_none());
        assert!(json.get("tools").is_none());
        assert!(json.get("tool_choice").is_none());
        assert!(json.get("system").is_none());
    }

    #[test]
    fn nests_a_full_tool_round_trip_inside_messages() {
        let request = GenerateRequest::new()
            .message(Message::text(Role::User, "What is 20 + 22?"))
            .message(Message::new(
                Role::Assistant,
                vec![
                    InputContent::Text("Let me add those.".into()),
                    InputContent::ToolCall {
                        id: "toolu_1".into(),
                        name: "add".into(),
                        arguments: "{\"a\":20,\"b\":22}".into(),
                    },
                ],
            ))
            .message(Message::tool_result("toolu_1", "42"));

        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();
        let messages = json["messages"].as_array().unwrap();

        assert_eq!(messages.len(), 3);

        // Text and tool call stay nested in one assistant turn, in order.
        assert_eq!(messages[1]["role"], "assistant");
        assert_eq!(messages[1]["content"][0]["type"], "text");
        assert_eq!(messages[1]["content"][1]["type"], "tool_use");
        assert_eq!(messages[1]["content"][1]["id"], "toolu_1");
        // Arguments become a structured object, not a JSON string.
        assert_eq!(messages[1]["content"][1]["input"]["a"], 20);

        // The tool result rides on a user turn.
        assert_eq!(messages[2]["role"], "user");
        assert_eq!(messages[2]["content"][0]["type"], "tool_result");
        assert_eq!(messages[2]["content"][0]["tool_use_id"], "toolu_1");
        assert_eq!(messages[2]["content"][0]["content"], "42");
    }

    #[test]
    fn merges_parallel_tool_results_into_one_user_turn() {
        let request = GenerateRequest::new()
            .message(Message::text(Role::User, "What is 20 + 22, and 1 + 1?"))
            .message(Message::new(
                Role::Assistant,
                vec![
                    InputContent::ToolCall {
                        id: "call_1".into(),
                        name: "add".into(),
                        arguments: "{\"a\":20,\"b\":22}".into(),
                    },
                    InputContent::ToolCall {
                        id: "call_2".into(),
                        name: "add".into(),
                        arguments: "{\"a\":1,\"b\":1}".into(),
                    },
                ],
            ))
            .message(Message::tool_result("call_1", "42"))
            .message(Message::tool_result("call_2", "2"));

        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();
        let messages = json["messages"].as_array().unwrap();

        // The two tool results, sent by the agent loop as separate messages,
        // land on a single user turn immediately after the assistant turn.
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[2]["role"], "user");
        let results = messages[2]["content"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0]["type"], "tool_result");
        assert_eq!(results[0]["tool_use_id"], "call_1");
        assert_eq!(results[1]["type"], "tool_result");
        assert_eq!(results[1]["tool_use_id"], "call_2");
    }

    #[test]
    fn does_not_merge_consecutive_plain_text_user_turns() {
        let request = GenerateRequest::new()
            .message(Message::text(Role::User, "First"))
            .message(Message::text(Role::User, "Second"));

        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();
        let messages = json["messages"].as_array().unwrap();

        // Merging is confined to tool results; unrelated user turns stay separate.
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["content"][0]["text"], "First");
        assert_eq!(messages[1]["content"][0]["text"], "Second");
    }

    #[test]
    fn preserves_thinking_blocks_in_place() {
        let signed = serde_json::json!({
            "type": "thinking",
            "thinking": "20 plus 22 is 42",
            "signature": "EvACCu0CARFNMg",
        });

        let request = GenerateRequest::new()
            .message(Message::text(Role::User, "What is 20 + 22?"))
            .message(Message::new(
                Role::Assistant,
                vec![
                    InputContent::Reasoning {
                        data: signed.clone(),
                    },
                    InputContent::ToolCall {
                        id: "toolu_1".into(),
                        name: "add".into(),
                        arguments: "{\"a\":20,\"b\":22}".into(),
                    },
                ],
            ));

        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();

        assert_eq!(json["messages"][1]["content"][0], signed);
        assert_eq!(json["messages"][1]["content"][1]["type"], "tool_use");
    }

    #[test]
    fn maps_reasoning_effort_and_tool_choice() {
        let request = GenerateRequest::new()
            .message(Message::text(Role::User, "Hello"))
            .reasoning_effort(ReasoningEffort::Xhigh)
            .tool_choice(ToolChoice::Required);

        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();

        assert_eq!(json["output_config"]["effort"], "xhigh");
        assert_eq!(json["tool_choice"]["type"], "any");
    }

    #[test]
    fn maps_no_reasoning_effort_onto_disabled_thinking() {
        let request = GenerateRequest::new()
            .message(Message::text(Role::User, "Hello"))
            .reasoning_effort(ReasoningEffort::None);

        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();

        assert_eq!(json["thinking"]["type"], "disabled");
        assert!(json.get("output_config").is_none());
    }

    #[test]
    fn refuses_capabilities_it_cannot_express() {
        let unsupported = [
            GenerateRequest::new().previous_response_id("msg_1"),
            GenerateRequest::new().response_format(ResponseFormat::JsonObject),
        ];

        for request in unsupported {
            assert!(matches!(
                Request::build(&request, &config()),
                Err(Error::UnsupportedCapability { .. })
            ));
        }
    }

    #[test]
    fn rejects_tool_arguments_that_are_not_an_object() {
        let request = GenerateRequest::new().message(Message::new(
            Role::Assistant,
            vec![InputContent::ToolCall {
                id: "toolu_1".into(),
                name: "add".into(),
                arguments: "42".into(),
            }],
        ));

        assert!(matches!(
            Request::build(&request, &config()),
            Err(Error::InvalidRequest { .. })
        ));
    }

    #[test]
    fn splits_a_data_uri_into_a_base64_source() {
        let request = GenerateRequest::new().message(Message::new(
            Role::User,
            vec![InputContent::ImageUrl(
                "data:image/png;base64,iVBORw0KGgo=".into(),
            )],
        ));

        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();
        let source = &json["messages"][0]["content"][0]["source"];

        assert_eq!(source["type"], "base64");
        assert_eq!(source["media_type"], "image/png");
        assert_eq!(source["data"], "iVBORw0KGgo=");
    }

    #[test]
    fn normalizes_anthropic_response() {
        let wire: Response = serde_json::from_value(serde_json::json!({
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "model": "claude-test",
            "stop_reason": "end_turn",
            "content": [{"type": "text", "text": "hello"}],
            "usage": {"input_tokens": 2, "output_tokens": 1}
        }))
        .unwrap();

        let response = GenerateResponse::from(wire);

        assert_eq!(response.output_text(), "hello");
        assert_eq!(response.status, ResponseStatus::Completed);
        let usage = response.usage.unwrap();
        assert_eq!(usage.total_tokens, 3);
        // Fields Freyja does not model stay reachable.
        assert_eq!(response.provider_metadata.unwrap()["role"], "assistant");
    }

    /// Streaming must reproduce, part for part, what `parse()` builds from the
    /// non-streaming body describing the same logical turn.
    ///
    /// The expectations below are derived from the parser, which is the
    /// specification: `parse_status` maps `tool_use` onto
    /// [`ResponseStatus::RequiresAction`], `From<Response>` sums
    /// `input_tokens`, `cache_creation_input_tokens` and
    /// `cache_read_input_tokens` into the neutral input total, and
    /// `convert_block` models exactly `text` and `tool_use` while preserving
    /// every other block verbatim as [`OutputContent::Reasoning`]. This dialect
    /// has no shape that yields [`OutputContent::Refusal`]; a refusal is a
    /// `stop_reason`, so it is covered by the status map rather than by content.
    #[test]
    fn streamed_response_matches_generate() {
        // The same logical answer, expressed both ways. The tool call's
        // streamed fragments spell its keys in non-alphabetical order:
        // convert_block re-serializes the parsed input, which sorts them, so
        // the streaming path has to sort too or the two sides disagree.
        let streamed = crate::dialect::stream::drain_for_test(
            "anthropic".into(),
            Box::new(crate::dialect::anthropic::Decoder::default()),
            vec![
                b"event: message_start\ndata: {\"message\":{\"id\":\"msg_1\",\"model\":\"claude-sonnet-4\",\"usage\":{\"input_tokens\":11,\"cache_creation_input_tokens\":100,\"cache_read_input_tokens\":1000,\"output_tokens\":0}}}\n\n".to_vec(),
                b"event: content_block_start\ndata: {\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n".to_vec(),
                b"event: content_block_delta\ndata: {\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\n".to_vec(),
                b"event: content_block_delta\ndata: {\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n\n".to_vec(),
                b"event: content_block_stop\ndata: {\"index\":0}\n\n".to_vec(),
                // A second, adjacent text block. The parser makes one
                // OutputContent::Text per block, so the boundary has to survive
                // the stream rather than merging into the block before it.
                b"event: content_block_start\ndata: {\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n".to_vec(),
                b"event: content_block_delta\ndata: {\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Bye\"}}\n\n".to_vec(),
                b"event: content_block_stop\ndata: {\"index\":1}\n\n".to_vec(),
                b"event: content_block_start\ndata: {\"index\":2,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}\n\n".to_vec(),
                b"event: content_block_delta\ndata: {\"index\":2,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"Considering.\"}}\n\n".to_vec(),
                b"event: content_block_delta\ndata: {\"index\":2,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig-1\"}}\n\n".to_vec(),
                b"event: content_block_stop\ndata: {\"index\":2}\n\n".to_vec(),
                b"event: content_block_start\ndata: {\"index\":3,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"get_weather\",\"input\":{}}}\n\n".to_vec(),
                b"event: content_block_delta\ndata: {\"index\":3,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"unit\\\":\\\"c\\\",\"}}\n\n".to_vec(),
                b"event: content_block_delta\ndata: {\"index\":3,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"location\\\":\\\"NYC\\\"}\"}}\n\n".to_vec(),
                b"event: content_block_stop\ndata: {\"index\":3}\n\n".to_vec(),
                b"event: content_block_start\ndata: {\"index\":4,\"content_block\":{\"type\":\"server_tool_use\",\"id\":\"srvtoolu_1\",\"name\":\"web_search\",\"input\":{}}}\n\n".to_vec(),
                b"event: content_block_delta\ndata: {\"index\":4,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"query\\\":\\\"rust\\\"}\"}}\n\n".to_vec(),
                b"event: content_block_stop\ndata: {\"index\":4}\n\n".to_vec(),
                b"event: message_delta\ndata: {\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":9}}\n\n".to_vec(),
            ],
        )
        .expect("drained");

        let config = EndpointConfig::new(Dialect::Anthropic, "anthropic", "https://x.test/v1");
        let parsed = parse(
            r#"{"id":"msg_1","model":"claude-sonnet-4","stop_reason":"tool_use","content":[{"type":"text","text":"Hello"},{"type":"text","text":"Bye"},{"type":"thinking","thinking":"Considering.","signature":"sig-1"},{"type":"tool_use","id":"toolu_1","name":"get_weather","input":{"unit":"c","location":"NYC"}},{"type":"server_tool_use","id":"srvtoolu_1","name":"web_search","input":{"query":"rust"}}],"usage":{"input_tokens":11,"cache_creation_input_tokens":100,"cache_read_input_tokens":1000,"output_tokens":9}}"#,
            &config,
        )
        .expect("parsed");

        assert_eq!(streamed.id, parsed.id);
        assert_eq!(streamed.model, parsed.model);
        assert_eq!(streamed.status, parsed.status);
        assert_eq!(
            streamed.usage, parsed.usage,
            "the parser sums input_tokens with both cache token fields, so a \
             stream that reads input_tokens alone reports a smaller prompt"
        );
        assert_eq!(
            streamed.content, parsed.content,
            "content must match part for part, including that two text deltas \
             coalesce into the single OutputContent::Text the parser produces \
             for their block, while the next block starts a part of its own"
        );
        assert_eq!(streamed.output_text(), "HelloBye");
        assert!(
            streamed.provider_metadata.is_some(),
            "metadata must be populated, not silently dropped as it was before"
        );
        assert_eq!(
            streamed.content.len(),
            5,
            "both text blocks, thinking, the tool call, and the unmodeled \
             server_tool_use block must all survive the stream"
        );
        assert!(streamed.has_tool_calls());
        assert_eq!(
            streamed.to_message(),
            parsed.to_message(),
            "the assistant turn replayed into the next request must be identical, \
             which is the whole point of into_response"
        );
    }

    #[test]
    fn counts_cached_prompt_tokens_toward_the_input_total() {
        let wire: Response = serde_json::from_value(serde_json::json!({
            "id": "msg_1", "model": "claude-test", "stop_reason": "end_turn", "content": [],
            "usage": {
                "input_tokens": 10,
                "output_tokens": 5,
                "cache_creation_input_tokens": 100,
                "cache_read_input_tokens": 1000
            }
        }))
        .unwrap();

        let usage = GenerateResponse::from(wire).usage.unwrap();

        assert_eq!(usage.input_tokens, 1110);
        assert_eq!(usage.total_tokens, 1115);
        assert_eq!(usage.cached_input_tokens, 1000);
        assert_eq!(usage.cache_write_tokens, 100);
    }

    #[test]
    fn round_trips_a_tool_call_back_into_a_request() {
        let wire: Response = serde_json::from_value(serde_json::json!({
            "id": "msg_1", "model": "claude-test", "stop_reason": "tool_use",
            "content": [
                {"type": "thinking", "thinking": "adding", "signature": "sig"},
                {"type": "tool_use", "id": "toolu_1", "name": "add", "input": {"a": 20, "b": 22}}
            ]
        }))
        .unwrap();

        let response = GenerateResponse::from(wire);
        assert_eq!(response.status, ResponseStatus::RequiresAction);
        assert_eq!(
            response.tool_calls().collect::<Vec<_>>(),
            vec![("toolu_1", "add", "{\"a\":20,\"b\":22}")]
        );

        // The response feeds straight back in as the next turn.
        let follow_up = GenerateRequest::new()
            .message(Message::text(Role::User, "What is 20 + 22?"))
            .message(response.to_message())
            .message(Message::tool_result("toolu_1", "42"));

        let json = serde_json::to_value(Request::build(&follow_up, &config()).unwrap()).unwrap();
        let messages = json["messages"].as_array().unwrap();

        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1]["content"][0]["type"], "thinking");
        assert_eq!(messages[1]["content"][0]["signature"], "sig");
        assert_eq!(messages[1]["content"][1]["type"], "tool_use");
        assert_eq!(messages[2]["content"][0]["tool_use_id"], "toolu_1");
    }

    #[test]
    fn preserves_a_refusal_rather_than_calling_it_a_failure() {
        let wire: Response = serde_json::from_value(serde_json::json!({
            "id": "msg_1", "model": "claude-test", "stop_reason": "refusal", "content": []
        }))
        .unwrap();

        assert_eq!(
            GenerateResponse::from(wire).status,
            ResponseStatus::Other("refusal".into())
        );
    }

    use crate::dialect::sse::SseFrame;
    use crate::dialect::stream::{RawDelta, StreamDecoder};

    fn decode_all(frames: &[(&str, &str)]) -> Vec<RawDelta> {
        let mut decoder = crate::dialect::anthropic::Decoder::default();
        let mut out = Vec::new();
        for (event, data) in frames {
            let frame = SseFrame {
                event: Some((*event).to_string()),
                data: (*data).to_string(),
            };
            decoder
                .decode(&frame, &"test-endpoint".into(), &mut out)
                .expect("decodes");
        }
        out
    }

    #[test]
    fn decodes_streaming_text() {
        let deltas = decode_all(&[
            (
                "message_start",
                r#"{"message":{"id":"msg_1","model":"claude-sonnet-4","usage":{"input_tokens":11,"output_tokens":0}}}"#,
            ),
            (
                "content_block_start",
                r#"{"index":0,"content_block":{"type":"text","text":""}}"#,
            ),
            (
                "content_block_delta",
                r#"{"index":0,"delta":{"type":"text_delta","text":"Hello"}}"#,
            ),
        ]);

        assert!(
            deltas.iter().any(|d| *d == RawDelta::Text("Hello".into())),
            "{deltas:?}"
        );
    }

    #[test]
    fn decodes_streaming_tool_call() {
        let deltas = decode_all(&[
            (
                "content_block_start",
                r#"{"index":0,"content_block":{"type":"text","text":""}}"#,
            ),
            (
                "content_block_delta",
                r#"{"index":0,"delta":{"type":"text_delta","text":"Let me check."}}"#,
            ),
            ("content_block_stop", r#"{"index":0}"#),
            (
                "content_block_start",
                r#"{"index":1,"content_block":{"type":"tool_use","id":"toolu_01","name":"get_weather","input":{}}}"#,
            ),
            (
                "content_block_delta",
                r#"{"index":1,"delta":{"type":"input_json_delta","partial_json":"{\"loc"}}"#,
            ),
            (
                "content_block_delta",
                r#"{"index":1,"delta":{"type":"input_json_delta","partial_json":"ation\":\"NYC\"}"}}"#,
            ),
            ("content_block_stop", r#"{"index":1}"#),
        ]);

        assert_eq!(
            deltas,
            vec![
                RawDelta::Text("Let me check.".into()),
                RawDelta::TextEnd,
                RawDelta::ToolStart {
                    slot: 1,
                    id: "toolu_01".into(),
                    name: "get_weather".into(),
                },
                RawDelta::ToolArgs {
                    slot: 1,
                    fragment: "{\"loc".into(),
                },
                RawDelta::ToolArgs {
                    slot: 1,
                    fragment: "ation\":\"NYC\"}".into(),
                },
                RawDelta::ToolEnd { slot: 1 },
            ],
            "the index counts content blocks, so prose ahead of the call \
             pushes it to 1; stopping a text block closes that block and must \
             emit no ToolEnd"
        );
    }

    #[test]
    fn decodes_streaming_thinking_into_a_replayable_blob() {
        let deltas = decode_all(&[
            (
                "content_block_start",
                r#"{"index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#,
            ),
            (
                "content_block_delta",
                r#"{"index":0,"delta":{"type":"thinking_delta","thinking":"Let me work through it."}}"#,
            ),
            (
                "content_block_delta",
                r#"{"index":0,"delta":{"type":"signature_delta","signature":"abc123"}}"#,
            ),
            ("content_block_stop", r#"{"index":0}"#),
        ]);

        assert_eq!(
            deltas[0],
            RawDelta::ReasoningText("Let me work through it.".into())
        );
        assert_eq!(
            deltas[1],
            RawDelta::ReasoningBlob(serde_json::json!({
                "type": "thinking",
                "thinking": "Let me work through it.",
                "signature": "abc123",
            })),
            "the blob must be the whole reconstructed block, because that is \
             what the non-streaming parser produces and what must be replayed"
        );
    }

    #[test]
    fn preserves_unrecognised_blocks_when_streaming() {
        let deltas = decode_all(&[
            (
                "content_block_start",
                r#"{"index":0,"content_block":{"type":"redacted_thinking","data":"EncryptedPayload=="}}"#,
            ),
            ("content_block_stop", r#"{"index":0}"#),
        ]);

        assert_eq!(
            deltas,
            vec![RawDelta::ReasoningBlob(serde_json::json!({
                "type": "redacted_thinking",
                "data": "EncryptedPayload==",
            }))],
            "the non-streaming parser preserves any unmodeled block verbatim; \
             streaming must not silently drop one, or a replayed transcript \
             is incomplete and the provider rejects the next turn"
        );
    }

    #[test]
    fn opaque_blocks_capture_their_streamed_input() {
        let deltas = decode_all(&[
            (
                "content_block_start",
                r#"{"index":0,"content_block":{"type":"server_tool_use","id":"srvtoolu_1","name":"web_search","input":{}}}"#,
            ),
            (
                "content_block_delta",
                r#"{"index":0,"delta":{"type":"input_json_delta","partial_json":"{\"query\":"}}"#,
            ),
            (
                "content_block_delta",
                r#"{"index":0,"delta":{"type":"input_json_delta","partial_json":"\"rust\"}"}}"#,
            ),
            ("content_block_stop", r#"{"index":0}"#),
        ]);

        assert_eq!(
            deltas,
            vec![RawDelta::ReasoningBlob(serde_json::json!({
                "type": "server_tool_use",
                "id": "srvtoolu_1",
                "name": "web_search",
                "input": {"query": "rust"},
            }))],
            "an unmodeled block whose input arrives as deltas must replay with \
             that input filled in; the start frame's empty object is not what \
             the non-streaming parser would have stored"
        );
    }

    #[test]
    fn decodes_streaming_error_frame() {
        let mut decoder = crate::dialect::anthropic::Decoder::default();
        let mut out = Vec::new();
        let frame = SseFrame {
            event: Some("error".into()),
            data: r#"{"error":{"type":"overloaded_error","message":"Overloaded"}}"#.into(),
        };

        assert!(matches!(
            decoder.decode(&frame, &"test-endpoint".into(), &mut out),
            Err(Error::Stream { .. })
        ));
    }

    #[test]
    fn a_streaming_error_reports_the_endpoint_not_the_dialect() {
        let mut decoder = crate::dialect::anthropic::Decoder::default();
        let mut out = Vec::new();
        let frame = SseFrame {
            event: Some("error".into()),
            data: r#"{"error":{"type":"overloaded_error","message":"Overloaded"}}"#.into(),
        };

        let error = decoder
            .decode(&frame, &"z.ai".into(), &mut out)
            .expect_err("an error frame must fail the stream");

        match error {
            Error::Stream { endpoint, .. } => assert_eq!(
                &*endpoint, "z.ai",
                "a Claude-compatible gateway must report its own name, not \"anthropic\" \
                 -- see the invariant documented on Error in model.rs"
            ),
            other => panic!("expected Error::Stream, got {other:?}"),
        }
    }
}
