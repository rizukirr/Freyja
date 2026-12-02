//! Outbound wire format for the OpenAI Responses API.

use crate::dialect::{file, refusal};
use crate::endpoint::EndpointConfig;
use crate::error::Error;
use crate::model::{
    GenerateRequest, InputContent, ReasoningEffort, ResponseFormat, Role, ToolChoice,
};
use serde::Serialize;
use serde_json::Value;

#[derive(Serialize)]
pub(crate) struct Request<'a> {
    model: String,
    input: Vec<InputItemWire<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    instructions: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_output_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<ReasoningWire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<TextWire>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<ToolWire<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_response_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    metadata: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream: Option<bool>,
}

/// Responses API input items are a flat list: messages, tool calls, and tool
/// results all sit at the top level rather than nesting inside a message.
#[derive(Serialize)]
#[serde(untagged)]
enum InputItemWire<'a> {
    /// An item Freyja models.
    Item(TypedItemWire<'a>),
    /// An item preserved from a previous response and replayed verbatim, such
    /// as a reasoning item that the model requires back unchanged.
    Raw(&'a Value),
}

#[derive(Serialize)]
#[serde(tag = "type")]
enum TypedItemWire<'a> {
    #[serde(rename = "message")]
    Message {
        role: Role,
        content: Vec<InputWire<'a>>,
    },
    #[serde(rename = "function_call")]
    FunctionCall {
        call_id: &'a str,
        name: &'a str,
        arguments: &'a str,
    },
    #[serde(rename = "function_call_output")]
    FunctionCallOutput { call_id: &'a str, output: &'a str },
}

#[derive(Serialize)]
#[serde(tag = "type")]
enum InputWire<'a> {
    #[serde(rename = "input_text")]
    Text { text: &'a str },
    /// Assistant turns replayed as input use `output_text`, not `input_text`.
    #[serde(rename = "output_text")]
    OutputText { text: &'a str },
    #[serde(rename = "input_image")]
    Image { image_url: &'a str },
    /// Bytes as a whole data URI with a name, or a link. Verified live: both
    /// were read on a user turn.
    /// Every request carrying it is answered `Audio input is not
    /// available` today, on audio models too. The field is in the schema, so
    /// it is sent and the endpoint answers.
    #[serde(rename = "input_audio")]
    Audio { input_audio: file::AudioWire<'a> },
    #[serde(rename = "input_file")]
    File {
        #[serde(skip_serializing_if = "Option::is_none")]
        filename: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        file_data: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        file_url: Option<&'a str>,
    },
}

#[derive(Serialize)]
struct ReasoningWire {
    effort: ReasoningEffort,
}

#[derive(Serialize)]
struct TextWire {
    format: Value,
}

#[derive(Serialize)]
struct ToolWire<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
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
        let mut instructions: Vec<&str> = Vec::new();
        let mut input = Vec::with_capacity(value.messages.len());

        for message in &value.messages {
            if matches!(message.role, Role::System | Role::Developer) {
                for content in message.content.iter() {
                    match content {
                        InputContent::Text(text) => instructions.push(text),
                        _ => {
                            return Err(refusal::unsupported(config, refusal::NON_TEXT_SYSTEM));
                        }
                    }
                }
                continue;
            }

            // Text and images accumulate into one message item; tool calls and
            // tool results are separate top-level items, so the pending message
            // is flushed before each of them to keep transcript order intact.
            let mut pending: Vec<InputWire<'a>> = Vec::new();
            for content in message.content.iter() {
                match content {
                    InputContent::Text(text) => pending.push(if message.role == Role::Assistant {
                        InputWire::OutputText { text }
                    } else {
                        InputWire::Text { text }
                    }),
                    InputContent::ImageUrl(image_url) => {
                        if message.role != Role::User {
                            return Err(refusal::unsupported(config, refusal::IMAGES_OUTSIDE_USER));
                        }
                        pending.push(InputWire::Image { image_url });
                    }
                    InputContent::AudioUrl(url) => {
                        if message.role != Role::User {
                            return Err(refusal::unsupported(config, refusal::AUDIO_OUTSIDE_USER));
                        }
                        let file::Source::Data { media_type, data } = file::source(url, config)?
                        else {
                            return Err(refusal::unsupported(config, refusal::AUDIO_LINKS));
                        };
                        pending.push(InputWire::Audio {
                            input_audio: file::AudioWire {
                                data,
                                format: file::audio_format(media_type),
                            },
                        });
                    }
                    InputContent::FileUrl(url) => {
                        if message.role != Role::User {
                            return Err(refusal::unsupported(config, refusal::FILES_OUTSIDE_USER));
                        }
                        pending.push(match file::source(url, config)? {
                            file::Source::Data { media_type, .. } => InputWire::File {
                                filename: Some(file::name(media_type)),
                                file_data: Some(url),
                                file_url: None,
                            },
                            file::Source::Link(link) => InputWire::File {
                                filename: None,
                                file_data: None,
                                file_url: Some(link),
                            },
                        });
                    }
                    InputContent::ToolCall {
                        id,
                        name,
                        arguments,
                    } => {
                        flush(&mut input, message.role, &mut pending);
                        input.push(InputItemWire::Item(TypedItemWire::FunctionCall {
                            call_id: id,
                            name,
                            arguments,
                        }));
                    }
                    InputContent::ToolResult { call_id, output } => {
                        flush(&mut input, message.role, &mut pending);
                        input.push(InputItemWire::Item(TypedItemWire::FunctionCallOutput {
                            call_id,
                            output,
                        }));
                    }
                    InputContent::Reasoning { data } => {
                        flush(&mut input, message.role, &mut pending);
                        input.push(InputItemWire::Raw(data));
                    }
                }
            }

            if message.role == Role::Tool && !pending.is_empty() {
                return Err(Error::InvalidRequest {
                    endpoint: config.name.clone(),
                    message: "tool messages may only contain tool results".into(),
                });
            }
            flush(&mut input, message.role, &mut pending);
        }

        let text = value.response_format.as_ref().map(|format| TextWire {
            format: match format {
                ResponseFormat::Text => serde_json::json!({"type": "text"}),
                ResponseFormat::JsonObject => serde_json::json!({"type": "json_object"}),
                ResponseFormat::JsonSchema {
                    name,
                    schema,
                    strict,
                } => serde_json::json!({
                    "type": "json_schema",
                    "name": name,
                    "schema": schema,
                    "strict": strict,
                }),
            },
        });

        let tool_choice = value.tool_choice.as_ref().map(|choice| match choice {
            ToolChoice::Auto => Value::String("auto".into()),
            ToolChoice::None => Value::String("none".into()),
            ToolChoice::Required => Value::String("required".into()),
            ToolChoice::Named(name) => serde_json::json!({"type": "function", "name": name}),
        });

        Ok(Self {
            model: config.model_for(value)?,
            input,
            instructions: (!instructions.is_empty()).then(|| instructions.join("\n\n")),
            max_output_tokens: value.max_tokens,
            temperature: value.temperature,
            top_p: value.top_p,
            reasoning: value
                .reasoning_effort
                .map(|effort| ReasoningWire { effort }),
            text,
            tools: value
                .tools
                .iter()
                .map(|tool| ToolWire {
                    kind: "function",
                    name: &tool.name,
                    description: tool.description.as_deref(),
                    parameters: tool.schema(),
                    strict: tool.strict,
                })
                .collect(),
            tool_choice,
            previous_response_id: value.previous_response_id.as_deref(),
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

/// Emits the accumulated text/image parts as a message item, if any.
fn flush<'a>(input: &mut Vec<InputItemWire<'a>>, role: Role, pending: &mut Vec<InputWire<'a>>) {
    if pending.is_empty() {
        return;
    }
    input.push(InputItemWire::Item(TypedItemWire::Message {
        role,
        content: std::mem::take(pending),
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EndpointPreset, Message};

    fn config() -> EndpointConfig {
        EndpointPreset::OpenAi.config()
    }

    fn audio(role: Role, part: InputContent) -> GenerateRequest {
        GenerateRequest::new().message(Message::new(role, vec![part]))
    }

    #[test]
    fn audio_goes_as_input_audio_with_a_format() {
        let request = audio(Role::User, InputContent::audio(b"RIFF", "audio/wav"));
        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();
        assert_eq!(
            json["input"][0]["content"][0],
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
    fn a_file_goes_as_input_file_with_a_name_or_a_link() {
        let json =
            serde_json::to_value(Request::build(&files(Role::User), &config()).unwrap()).unwrap();
        let content = &json["input"][0]["content"];
        assert_eq!(content[0]["type"], "input_file");
        assert_eq!(content[0]["filename"], "document.pdf");
        assert_eq!(
            content[0]["file_data"],
            "data:application/pdf;base64,JVBERg=="
        );
        assert_eq!(
            content[1],
            serde_json::json!({"type": "input_file", "file_url": "https://e.test/a.pdf"})
        );
    }

    #[test]
    fn a_file_outside_a_user_turn_is_refused() {
        let error = Request::build(&files(Role::Assistant), &config())
            .err()
            .unwrap();
        assert!(
            matches!(error, Error::UnsupportedCapability { capability, .. } if capability == refusal::FILES_OUTSIDE_USER)
        );
    }

    #[test]
    fn maps_neutral_request_to_openai_wire_format() {
        let request = GenerateRequest::new()
            .message(Message::text(Role::System, "Be concise"))
            .message(Message::text(Role::User, "Hello"))
            .max_tokens(42);

        let wire = Request::build(&request, &config()).unwrap();
        let json = serde_json::to_value(wire).unwrap();

        assert_eq!(json["model"], "gpt-5.6-sol");
        assert_eq!(json["instructions"], "Be concise");
        assert_eq!(json["input"][0]["type"], "message");
        assert_eq!(json["input"][0]["content"][0]["type"], "input_text");
        assert_eq!(json["max_output_tokens"], 42);
    }

    #[test]
    fn omits_capabilities_the_caller_did_not_ask_for() {
        let request = GenerateRequest::new().message(Message::text(Role::User, "Hello"));

        let json = serde_json::to_value(Request::build(&request, &config()).unwrap()).unwrap();

        assert!(json.get("reasoning").is_none());
        assert!(json.get("tool_choice").is_none());
        assert!(json.get("tools").is_none());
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
        let input = json["input"].as_array().unwrap();

        assert_eq!(input.len(), 4);
        assert_eq!(input[0]["type"], "message");
        assert_eq!(input[0]["role"], "user");
        assert_eq!(input[1]["type"], "message");
        assert_eq!(input[1]["role"], "assistant");
        assert_eq!(input[1]["content"][0]["type"], "output_text");
        assert_eq!(input[2]["type"], "function_call");
        assert_eq!(input[2]["call_id"], "call_1");
        assert_eq!(input[2]["name"], "add");
        assert_eq!(input[2]["arguments"], "{\"a\":20,\"b\":22}");
        assert_eq!(input[3]["type"], "function_call_output");
        assert_eq!(input[3]["call_id"], "call_1");
        assert_eq!(input[3]["output"], "42");
    }

    #[test]
    fn rejects_text_in_a_tool_message() {
        let request = GenerateRequest::new().message(Message::text(Role::Tool, "42"));

        assert!(matches!(
            Request::build(&request, &config()),
            Err(Error::InvalidRequest { .. })
        ));
    }
}
