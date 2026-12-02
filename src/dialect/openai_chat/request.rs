//! Outbound wire format for the OpenAI Chat Completions API.
//!
//! This is the format the compatible ecosystem actually speaks. Groq, Together,
//! Fireworks, DeepSeek, OpenRouter, Ollama, vLLM, and others implement it, so
//! this one mapping reaches all of them through [`EndpointConfig`].

use crate::dialect::{file, refusal};
use crate::endpoint::{EndpointConfig, TokenLimitField};
use crate::error::Error;
use crate::model::{
    GenerateRequest, InputContent, ReasoningEffort, ResponseFormat, Role, ToolChoice,
};
use serde::Serialize;
use serde_json::Value;
use std::borrow::Cow;

#[derive(Serialize)]
pub struct Request<'a> {
    model: String,
    messages: Vec<MessageWire<'a>>,
    // Exactly one of these carries the cap, chosen by
    // `EndpointConfig::token_limit_field`. Newer OpenAI models reject the
    // presence of `max_tokens`, not just its value, so sending both to cover
    // the two spellings fails on the endpoint that needs the new one.
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_completion_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<ReasoningEffort>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<ToolWire<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    metadata: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<serde_json::Value>,
}

/// Unlike every other dialect Freyja speaks, `system` is a real message role
/// here rather than a separate top-level field, so system turns stay in the
/// array instead of being hoisted out of it.
#[derive(Serialize)]
struct MessageWire<'a> {
    role: &'static str,
    /// Serialized as `null` rather than omitted when an assistant turn carries
    /// only tool calls, which is the shape the API documents.
    content: Option<ContentWire<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<ToolCallWire<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<&'a str>,
}

/// Content is a bare string or an array of parts. Freyja sends the string form
/// whenever it can, because the simpler compatible endpoints accept only that.
#[derive(Serialize)]
#[serde(untagged)]
enum ContentWire<'a> {
    Text(Cow<'a, str>),
    Parts(Vec<PartWire<'a>>),
}

#[derive(Serialize)]
#[serde(tag = "type")]
enum PartWire<'a> {
    #[serde(rename = "text")]
    Text { text: &'a str },
    #[serde(rename = "image_url")]
    Image { image_url: ImageUrlWire<'a> },
    #[serde(rename = "file")]
    File { file: FileWire<'a> },
    /// Verified live: `gpt-audio-mini` and `gpt-audio-1.5` both transcribed
    /// it. Models without audio reject the part type by name.
    #[serde(rename = "input_audio")]
    Audio { input_audio: file::AudioWire<'a> },
}

/// A file's bytes as a whole data URI, with a name. Verified live against
/// OpenAI: read on a user turn.
#[derive(Serialize)]
struct FileWire<'a> {
    filename: String,
    file_data: &'a str,
}

#[derive(Serialize)]
struct ImageUrlWire<'a> {
    url: &'a str,
}

#[derive(Serialize)]
struct ToolCallWire<'a> {
    id: &'a str,
    #[serde(rename = "type")]
    kind: &'static str,
    function: FunctionCallWire<'a>,
}

#[derive(Serialize)]
struct FunctionCallWire<'a> {
    name: &'a str,
    /// A JSON string, as in the Responses API and unlike Gemini or Anthropic.
    arguments: &'a str,
}

#[derive(Serialize)]
struct ToolWire<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    function: FunctionWire<'a>,
}

#[derive(Serialize)]
struct FunctionWire<'a> {
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
    parameters: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    strict: Option<bool>,
}

impl<'a> Request<'a> {
    /// Converts a neutral request into this dialect's wire format.
    pub(crate) fn build(
        value: &'a GenerateRequest,
        config: &EndpointConfig,
    ) -> Result<Self, Error> {
        // Chat Completions is stateless; the whole transcript goes every time.
        if value.previous_response_id.is_some() {
            return Err(refusal::unsupported(
                config,
                refusal::CONVERSATION_CONTINUATION,
            ));
        }

        let mut messages = Vec::with_capacity(value.messages.len());

        for message in &value.messages {
            let role = match message.role {
                // "developer" exists on recent OpenAI models but not on most
                // compatible endpoints, so both map to the portable spelling.
                Role::System | Role::Developer => "system",
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Tool => "tool",
            };

            // Which of the two renderings this turn gets is decided by whether
            // an image is in it, and that is knowable up front. Building both
            // and discarding one cloned every text part twice, on every
            // message, on every turn of an agent loop.
            let has_image = message.content.iter().any(|part| {
                matches!(
                    part,
                    InputContent::ImageUrl(_)
                        | InputContent::FileUrl(_)
                        | InputContent::AudioUrl(_)
                )
            });

            let mut text: Vec<&str> = Vec::new();
            let mut parts = Vec::new();
            let mut tool_calls = Vec::new();
            let mut tool_call_id = None;

            for part in message.content.iter() {
                match part {
                    InputContent::Text(value) => {
                        if has_image {
                            parts.push(PartWire::Text { text: value });
                        } else {
                            text.push(value);
                        }
                    }
                    // Every role takes one. Verified live: an image part on an
                    // assistant turn and on a tool turn both returned
                    // completions, as did one in a system turn. Freyja refused
                    // all three until they were tried.
                    InputContent::ImageUrl(url) => {
                        parts.push(PartWire::Image {
                            image_url: ImageUrlWire { url },
                        });
                    }
                    // Sent on any role, as an image is. OpenAI answers a file
                    // on an assistant turn with an error naming the part, and
                    // another endpoint speaking this format may take it.
                    InputContent::AudioUrl(url) => {
                        if message.role != Role::User {
                            return Err(refusal::unsupported(config, refusal::AUDIO_OUTSIDE_USER));
                        }
                        let file::Source::Data { media_type, data } = file::source(url, config)?
                        else {
                            return Err(refusal::unsupported(config, refusal::AUDIO_LINKS));
                        };
                        parts.push(PartWire::Audio {
                            input_audio: file::AudioWire {
                                data,
                                format: file::audio_format(media_type),
                            },
                        });
                    }
                    InputContent::FileUrl(url) => match file::source(url, config)? {
                        file::Source::Data { media_type, .. } => parts.push(PartWire::File {
                            file: FileWire {
                                filename: file::name(media_type),
                                file_data: url,
                            },
                        }),
                        file::Source::Link(_) => {
                            return Err(refusal::unsupported(config, refusal::FILE_LINKS));
                        }
                    },
                    InputContent::ToolCall {
                        id,
                        name,
                        arguments,
                    } => tool_calls.push(ToolCallWire {
                        id,
                        kind: "function",
                        function: FunctionCallWire { name, arguments },
                    }),
                    InputContent::ToolResult { call_id, output } => {
                        // A tool turn answers exactly one call here, unlike
                        // Anthropic where several results share a user turn.
                        if tool_call_id.is_some() {
                            return Err(Error::InvalidRequest {
                                endpoint: config.name.clone(),
                                message: "each tool message may answer only one tool call; \
                                          send one message per result"
                                    .into(),
                            });
                        }
                        tool_call_id = Some(call_id.as_str());
                        // Into whichever rendering this turn is getting. An
                        // image elsewhere in it decides that, and putting the
                        // output in only `text` would drop it whenever the
                        // parts form won.
                        if has_image {
                            parts.push(PartWire::Text { text: output });
                        } else {
                            text.push(output);
                        }
                    }
                    // No standard place for opaque reasoning state in this
                    // format, and no replay requirement either, so it is left
                    // behind rather than rejected. See the provider docs.
                    InputContent::Reasoning { .. } => {}
                }
            }

            let content = if has_image {
                Some(ContentWire::Parts(parts))
            } else if !text.is_empty() {
                // One part, the usual case, is sent as it stands.
                Some(ContentWire::Text(match text.as_slice() {
                    [only] => Cow::Borrowed(*only),
                    _ => Cow::Owned(text.join("\n")),
                }))
            } else {
                None
            };

            if content.is_none() && tool_calls.is_empty() {
                continue;
            }

            messages.push(MessageWire {
                role,
                content,
                tool_calls: (!tool_calls.is_empty()).then_some(tool_calls),
                tool_call_id,
            });
        }

        let response_format = value.response_format.as_ref().map(|format| match format {
            ResponseFormat::Text => serde_json::json!({"type": "text"}),
            ResponseFormat::JsonObject => serde_json::json!({"type": "json_object"}),
            ResponseFormat::JsonSchema {
                name,
                schema,
                strict,
            } => serde_json::json!({
                "type": "json_schema",
                "json_schema": {"name": name, "schema": schema, "strict": strict},
            }),
        });

        let tool_choice = value.tool_choice.as_ref().map(|choice| match choice {
            ToolChoice::Auto => Value::String("auto".into()),
            ToolChoice::None => Value::String("none".into()),
            ToolChoice::Required => Value::String("required".into()),
            ToolChoice::Named(name) => {
                serde_json::json!({"type": "function", "function": {"name": name}})
            }
        });

        Ok(Self {
            model: config.model_for(value)?,
            messages,
            max_tokens: match config.token_limit_field {
                TokenLimitField::MaxTokens => value.max_tokens,
                _ => None,
            },
            max_completion_tokens: match config.token_limit_field {
                TokenLimitField::MaxCompletionTokens => value.max_tokens,
                _ => None,
            },
            temperature: value.temperature,
            top_p: value.top_p,
            reasoning_effort: value.reasoning_effort,
            response_format,
            tools: value
                .tools
                .iter()
                .map(|tool| ToolWire {
                    kind: "function",
                    function: FunctionWire {
                        name: &tool.name,
                        description: tool.description.as_deref(),
                        parameters: tool.schema(),
                        strict: tool.strict,
                    },
                })
                .collect(),
            tool_choice,
            metadata: value.metadata.as_ref(),
            stream: None,
            stream_options: None,
        })
    }

    /// Marks this body as a streaming request.
    ///
    /// `include_usage` is required or the dialect reports no token counts at
    /// all when streaming, which would leave `Done.usage` empty on the most
    /// widely-spoken dialect.
    pub(crate) fn streaming(mut self) -> Self {
        self.stream = Some(true);
        self.stream_options = Some(serde_json::json!({"include_usage": true}));
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Dialect, Message};
    /// A stand-in endpoint. This dialect ships no preset, because the vendors
    /// speaking it are third party, so the test builds the config the same way
    /// a caller would.
    fn config() -> EndpointConfig {
        EndpointConfig::new(Dialect::OpenAiChat, "test-endpoint", "https://api.test/v1")
            .default_model("test-model")
    }

    fn audio(role: Role, part: InputContent) -> GenerateRequest {
        GenerateRequest::new().message(Message::new(role, vec![part]))
    }

    #[test]
    fn audio_goes_as_input_audio_with_a_format() {
        let request = audio(Role::User, InputContent::audio(b"RIFF", "audio/wav"));
        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();
        assert_eq!(
            json["messages"][0]["content"][0],
            serde_json::json!({"type": "input_audio", "input_audio": {"data": "UklGRg==", "format": "wav"}})
        );
    }

    #[test]
    fn audio_off_a_user_turn_or_as_a_link_is_refused() {
        for (role, part, wanted) in [
            (
                Role::Assistant,
                InputContent::audio(b"RIFF", "audio/wav"),
                refusal::AUDIO_OUTSIDE_USER,
            ),
            (
                Role::User,
                InputContent::AudioUrl("https://e.test/a.wav".into()),
                refusal::AUDIO_LINKS,
            ),
        ] {
            let error = Request::build(&audio(role, part), &config()).err().unwrap();
            assert!(
                matches!(error, Error::UnsupportedCapability { capability, .. } if capability == wanted)
            );
        }
    }

    #[test]
    fn a_file_goes_as_a_file_part_and_a_link_is_refused() {
        let request = GenerateRequest::new().message(Message::new(
            Role::User,
            vec![
                InputContent::file(b"%PDF", "application/pdf"),
                InputContent::Text("Read it".into()),
            ],
        ));
        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();
        let content = &json["messages"][0]["content"];
        assert_eq!(
            content[0],
            serde_json::json!({"type": "file", "file": {"filename": "document.pdf", "file_data": "data:application/pdf;base64,JVBERg=="}})
        );
        assert_eq!(content[1]["text"], "Read it");

        let link = GenerateRequest::new().message(Message::new(
            Role::User,
            vec![InputContent::FileUrl("https://e.test/a.pdf".into())],
        ));
        let error = Request::build(&link, &config()).err().unwrap();
        assert!(
            matches!(error, Error::UnsupportedCapability { capability, .. } if capability == refusal::FILE_LINKS)
        );
    }

    #[test]
    fn keeps_system_turns_in_the_message_array() {
        let request = GenerateRequest::new()
            .message(Message::text(Role::System, "Be concise"))
            .message(Message::text(Role::User, "Hello"));

        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();

        // Every other dialect hoists these out. This one must not.
        assert!(json.get("system").is_none());
        assert!(json.get("instructions").is_none());
        assert_eq!(json["messages"][0]["role"], "system");
        assert_eq!(json["messages"][0]["content"], "Be concise");
        assert_eq!(json["messages"][1]["role"], "user");
    }

    #[test]
    fn the_token_cap_defaults_to_the_field_the_ecosystem_implements() {
        // This dialect is reached only through an explicit EndpointConfig --
        // EndpointPreset::OpenAi is the Responses dialect -- so the default
        // serves the compatible vendors it exists for.
        let request = GenerateRequest::new()
            .message(Message::text(Role::User, "Hi"))
            .max_tokens(16);

        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();

        assert_eq!(json["max_tokens"], 16);
        assert!(
            json.get("max_completion_tokens").is_none(),
            "only one spelling may be sent"
        );
    }

    #[test]
    fn the_token_cap_moves_to_the_field_openai_now_requires() {
        // Newer OpenAI models reject the presence of `max_tokens`, so a
        // request carrying both fails on exactly the endpoint that needs the
        // new one. Sending one or the other is the whole point.
        let config = config().token_limit_field(TokenLimitField::MaxCompletionTokens);
        let request = GenerateRequest::new()
            .message(Message::text(Role::User, "Hi"))
            .max_tokens(16);

        let json = serde_json::to_value(Request::build(&request, &config).unwrap()).unwrap();

        assert_eq!(json["max_completion_tokens"], 16);
        assert!(
            json.get("max_tokens").is_none(),
            "the old spelling must not ride along"
        );
    }

    #[test]
    fn an_unset_cap_sends_neither_field() {
        let request = GenerateRequest::new().message(Message::text(Role::User, "Hi"));

        for field in [
            TokenLimitField::MaxTokens,
            TokenLimitField::MaxCompletionTokens,
        ] {
            let config = config().token_limit_field(field);
            let json = serde_json::to_value(Request::build(&request, &config).unwrap()).unwrap();

            assert!(json.get("max_tokens").is_none(), "{field:?}");
            assert!(json.get("max_completion_tokens").is_none(), "{field:?}");
        }
    }

    #[test]
    fn maps_developer_onto_system_for_portability() {
        let request = GenerateRequest::new().message(Message::text(Role::Developer, "Rules"));

        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();

        assert_eq!(json["messages"][0]["role"], "system");
    }

    #[test]
    fn omits_capabilities_the_caller_did_not_ask_for() {
        let request = GenerateRequest::new().message(Message::text(Role::User, "Hello"));

        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();

        assert!(json.get("tools").is_none());
        assert!(json.get("tool_choice").is_none());
        assert!(json.get("reasoning_effort").is_none());
        assert!(json.get("response_format").is_none());
        assert!(json.get("max_tokens").is_none());
    }

    #[test]
    fn maps_a_full_tool_round_trip() {
        let request = GenerateRequest::new()
            .message(Message::text(Role::User, "What is 20 + 22?"))
            .message(Message::new(
                Role::Assistant,
                vec![
                    InputContent::Text("Let me add those.".into()),
                    InputContent::ToolCall {
                        id: "call_1".into(),
                        name: "add".into(),
                        arguments: "{\"a\":20,\"b\":22}".into(),
                    },
                ],
            ))
            .message(Message::tool_result("call_1", "42"));

        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();
        let messages = json["messages"].as_array().unwrap();

        assert_eq!(messages.len(), 3);

        // Tool calls nest on the assistant message, beside its text.
        assert_eq!(messages[1]["role"], "assistant");
        assert_eq!(messages[1]["content"], "Let me add those.");
        assert_eq!(messages[1]["tool_calls"][0]["id"], "call_1");
        assert_eq!(messages[1]["tool_calls"][0]["type"], "function");
        assert_eq!(messages[1]["tool_calls"][0]["function"]["name"], "add");
        // Arguments stay a JSON string here, unlike Gemini and Anthropic.
        assert_eq!(
            messages[1]["tool_calls"][0]["function"]["arguments"],
            "{\"a\":20,\"b\":22}"
        );

        // The result gets its own `tool` role message, a role no other dialect uses.
        assert_eq!(messages[2]["role"], "tool");
        assert_eq!(messages[2]["tool_call_id"], "call_1");
        assert_eq!(messages[2]["content"], "42");
    }

    #[test]
    fn sends_null_content_for_a_tool_only_assistant_turn() {
        let request = GenerateRequest::new().message(Message::new(
            Role::Assistant,
            vec![InputContent::ToolCall {
                id: "call_1".into(),
                name: "add".into(),
                arguments: "{}".into(),
            }],
        ));

        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();

        // Present and null, not omitted.
        assert!(json["messages"][0].get("content").is_some());
        assert!(json["messages"][0]["content"].is_null());
    }

    #[test]
    fn uses_the_parts_array_only_when_an_image_is_present() {
        let text_only = GenerateRequest::new().message(Message::text(Role::User, "Hello"));
        let json = serde_json::to_value(Request::build(&text_only, &config()).unwrap()).unwrap();
        assert!(json["messages"][0]["content"].is_string());

        let with_image = GenerateRequest::new().message(Message::new(
            Role::User,
            vec![
                InputContent::Text("What is this?".into()),
                InputContent::ImageUrl("https://example.com/cat.png".into()),
            ],
        ));
        let json = serde_json::to_value(Request::build(&with_image, &config()).unwrap()).unwrap();
        let content = &json["messages"][0]["content"];
        assert!(content.is_array());
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[1]["type"], "image_url");
        assert_eq!(
            content[1]["image_url"]["url"],
            "https://example.com/cat.png"
        );
    }

    #[test]
    fn every_role_carries_an_image() {
        // Refused here until the endpoint was asked. An image part on an
        // assistant turn and on a tool turn both came back with completions,
        // as did one in a system turn.
        for role in [Role::System, Role::Assistant, Role::Tool, Role::User] {
            let request = GenerateRequest::new().message(Message::new(
                role,
                vec![InputContent::ImageUrl("https://e.test/a.png".into())],
            ));

            let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();

            assert_eq!(
                json["messages"][0]["content"][0]["type"], "image_url",
                "{role:?} should carry an image"
            );
        }
    }

    #[test]
    fn a_tool_result_survives_an_image_in_the_same_turn() {
        // The turn has two renderings and an image decides which one is sent,
        // so the result has to be in both. Reaching only the string form would
        // drop the tool's answer the moment an image joined it.
        let request = GenerateRequest::new().message(Message::new(
            Role::Tool,
            vec![
                InputContent::ToolResult {
                    call_id: "call_1".into(),
                    output: "42".into(),
                },
                InputContent::ImageUrl("https://e.test/a.png".into()),
            ],
        ));

        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();
        let content = &json["messages"][0]["content"];

        assert_eq!(json["messages"][0]["tool_call_id"], "call_1");
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[0]["text"], "42");
        assert_eq!(content[1]["type"], "image_url");
    }

    #[test]
    fn drops_reasoning_blocks_carried_from_another_dialect() {
        let request = GenerateRequest::new().message(Message::new(
            Role::Assistant,
            vec![
                InputContent::Reasoning {
                    data: serde_json::json!({"type": "thinking", "signature": "sig"}),
                },
                InputContent::Text("Hello".into()),
            ],
        ));

        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();

        // No replay requirement here, so a transcript from Anthropic or Gemini
        // still sends rather than failing.
        assert_eq!(json["messages"][0]["content"], "Hello");
    }

    #[test]
    fn refuses_capabilities_it_cannot_express() {
        let request = GenerateRequest::new().previous_response_id("chatcmpl-1");

        assert!(matches!(
            Request::build(&request, &config()),
            Err(Error::UnsupportedCapability { .. })
        ));
    }

    #[test]
    fn rejects_a_tool_message_answering_two_calls() {
        let request = GenerateRequest::new().message(Message::new(
            Role::Tool,
            vec![
                InputContent::ToolResult {
                    call_id: "call_1".into(),
                    output: "1".into(),
                },
                InputContent::ToolResult {
                    call_id: "call_2".into(),
                    output: "2".into(),
                },
            ],
        ));

        assert!(matches!(
            Request::build(&request, &config()),
            Err(Error::InvalidRequest { .. })
        ));
    }
}
