//! A model that answers from a script.

use super::recorder::{Line, Shape};
use crate::{
    Error, GenerateRequest, GenerateResponse, Model, ModelFuture, OutputContent, ResponseStatus,
    Usage,
};
use serde_json::json;
use std::collections::VecDeque;
use std::sync::Mutex;

/// A [`Model`] that answers from a script, for testing an agent with no
/// network, key or spend.
///
/// Each call to [`Model::generate`] records the request and returns the next
/// scripted response, oldest first. A call after the script runs out returns
/// [`Error::InvalidResponse`], and so does a call that differs from a
/// [replayed](ScriptedModel::replay) recording. Streaming replays each
/// response through the default [`Model::stream`].
///
/// [`crate::Agent::new`] takes the model by value. Wrap it in an
/// [`std::sync::Arc`] to read [`ScriptedModel::requests`] after a run:
///
/// ```
/// # async fn run() -> Result<(), freyja::Error> {
/// use freyja::{Agent, testing::ScriptedModel};
/// use std::sync::Arc;
///
/// let model = Arc::new(ScriptedModel::new().text("hi"));
/// let agent = Agent::new(model.clone());
/// let run = agent.ask("hi").await?;
/// assert_eq!(run.answer, "hi");
/// assert_eq!(model.requests().len(), 1);
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Default)]
pub struct ScriptedModel {
    steps: Mutex<VecDeque<Step>>,
    requests: Mutex<Vec<GenerateRequest>>,
    calls: usize,
}

/// One scripted answer, and for a replayed recording, the shape of the
/// request that got it.
#[derive(Debug)]
struct Step {
    answer: Result<GenerateResponse, Error>,
    expect: Option<Shape>,
}

impl ScriptedModel {
    /// Starts an empty script.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a completed response holding `text`.
    pub fn text(self, text: impl Into<String>) -> Self {
        self.respond(scripted(
            ResponseStatus::Completed,
            OutputContent::Text(text.into()),
        ))
    }

    /// Adds a response that asks for one call to the tool `name`, with an id
    /// unique within this script.
    pub fn tool_call(mut self, name: impl Into<String>, arguments: serde_json::Value) -> Self {
        self.calls += 1;
        let call = OutputContent::ToolCall {
            id: format!("call_{}", self.calls),
            name: name.into(),
            arguments: arguments.to_string(),
        };
        self.respond(scripted(ResponseStatus::RequiresAction, call))
    }

    /// Adds `response` as given, for any shape the other builders do not
    /// cover, such as parallel tool calls.
    pub fn respond(self, response: GenerateResponse) -> Self {
        self.push(Ok(response), None)
    }

    /// Adds a call that fails with `error`, such as [`Error::RateLimit`], to
    /// test how a caller handles a provider failing.
    pub fn error(self, error: Error) -> Self {
        self.push(Err(error), None)
    }

    /// Gives the response added last this token usage, for testing a
    /// [`crate::Budget`] or a [`crate::Cost`].
    ///
    /// # Panics
    ///
    /// When nothing was added yet, or the last addition is an
    /// [`error`](Self::error).
    pub fn usage(self, input_tokens: u64, output_tokens: u64) -> Self {
        match self.steps.lock().expect("not poisoned").back_mut() {
            Some(Step {
                answer: Ok(response),
                ..
            }) => response.usage = Some(Usage::new(input_tokens, output_tokens)),
            _ => panic!("usage applies to the response added last, and there is none"),
        }
        self
    }

    fn push(self, answer: Result<GenerateResponse, Error>, expect: Option<Shape>) -> Self {
        self.steps
            .lock()
            .expect("not poisoned")
            .push_back(Step { answer, expect });
        self
    }

    /// Loads a script from a file [`super::Recorder::save`] wrote, answering its
    /// responses in the order they were recorded.
    ///
    /// Each call must ask for the model and offer the tools the recorded call
    /// did, or it fails with [`Error::InvalidResponse`] saying what changed,
    /// since the recorded answers no longer fit. Record it again then.
    /// Recordings from freyja 0.6 hold no requests and are not checked.
    ///
    /// Fails with [`std::io::ErrorKind::InvalidData`] when the first line is
    /// not a recording header or a later line is not a recorded response. The
    /// message names the line.
    pub fn replay(path: impl AsRef<std::path::Path>) -> std::io::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let invalid = |line: usize, why: String| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("line {line}: {why}"),
            )
        };
        let mut lines = text.lines();
        let header: serde_json::Value = serde_json::from_str(lines.next().unwrap_or(""))
            .map_err(|error| invalid(1, error.to_string()))?;
        let version = if header == json!({ "freyja_recording": 1 }) {
            1
        } else if header == json!({ "freyja_recording": 2 }) {
            2
        } else {
            return Err(invalid(1, "not a version 1 or 2 freyja recording".into()));
        };
        let mut script = Self::new();
        for (index, line) in lines.enumerate() {
            let parsed = if version == 1 {
                serde_json::from_str(line).map(|response| (response, None))
            } else {
                serde_json::from_str(line).map(|line: Line| (line.response, Some(line.shape)))
            };
            let (response, expect) =
                parsed.map_err(|error| invalid(index + 2, error.to_string()))?;
            script = script.push(Ok(response), expect);
        }
        Ok(script)
    }

    /// A clone of every request received, oldest first.
    pub fn requests(&self) -> Vec<GenerateRequest> {
        self.requests.lock().expect("not poisoned").clone()
    }
}

fn scripted(status: ResponseStatus, content: OutputContent) -> GenerateResponse {
    GenerateResponse {
        id: "scripted".into(),
        model: "scripted".into(),
        status,
        content: vec![content],
        usage: None,
        provider_metadata: None,
    }
}

fn failed(message: String) -> Error {
    Error::InvalidResponse {
        endpoint: "scripted".into(),
        message,
    }
}

impl Model for ScriptedModel {
    fn name(&self) -> &str {
        "scripted"
    }

    fn generate<'a>(&'a self, request: &'a GenerateRequest) -> ModelFuture<'a, GenerateResponse> {
        Box::pin(async move {
            let number = {
                let mut requests = self.requests.lock().expect("not poisoned");
                requests.push(request.clone());
                requests.len()
            };
            let step = self
                .steps
                .lock()
                .expect("not poisoned")
                .pop_front()
                .ok_or_else(|| failed("the script ran out of responses".into()))?;
            if let Some(expect) = step.expect {
                let sent = Shape::of(request);
                if sent != expect {
                    return Err(failed(format!(
                        "call {number} differs from the recording, so record it again: \
                         it recorded {expect}, and this call sent {sent}"
                    )));
                }
            }
            step.answer
        })
    }
}
