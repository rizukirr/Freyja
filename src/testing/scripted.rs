//! A model that answers from a script.

use crate::{
    Error, GenerateRequest, GenerateResponse, Model, ModelFuture, OutputContent, ResponseStatus,
};
use serde_json::json;
use std::collections::VecDeque;
use std::sync::Mutex;

/// A [`Model`] that answers from a script, for testing an agent with no
/// network, key or spend.
///
/// Each call to [`Model::generate`] records the request and returns the next
/// scripted response, oldest first. A call after the script runs out returns
/// [`Error::InvalidResponse`]. Streaming replays each response through the
/// default [`Model::stream`].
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
    responses: Mutex<VecDeque<GenerateResponse>>,
    requests: Mutex<Vec<GenerateRequest>>,
    calls: usize,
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
    /// cover, such as parallel tool calls or token usage.
    pub fn respond(self, response: GenerateResponse) -> Self {
        self.responses
            .lock()
            .expect("not poisoned")
            .push_back(response);
        self
    }

    /// Loads a script from a file [`super::Recorder::save`] wrote, answering its
    /// responses in the order they were recorded.
    ///
    /// Fails with [`std::io::ErrorKind::InvalidData`] when the first line is
    /// not a version 1 recording header or a later line is not a response. The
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
        if header != json!({ "freyja_recording": 1 }) {
            return Err(invalid(1, "not a version 1 freyja recording".into()));
        }
        let mut script = Self::new();
        for (index, line) in lines.enumerate() {
            let response = serde_json::from_str(line)
                .map_err(|error| invalid(index + 2, error.to_string()))?;
            script = script.respond(response);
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

impl Model for ScriptedModel {
    fn name(&self) -> &str {
        "scripted"
    }

    fn generate<'a>(&'a self, request: &'a GenerateRequest) -> ModelFuture<'a, GenerateResponse> {
        Box::pin(async move {
            self.requests
                .lock()
                .expect("not poisoned")
                .push(request.clone());
            self.responses
                .lock()
                .expect("not poisoned")
                .pop_front()
                .ok_or_else(|| Error::InvalidResponse {
                    endpoint: "scripted".into(),
                    message: "the script ran out of responses".into(),
                })
        })
    }
}
