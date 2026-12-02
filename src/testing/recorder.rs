//! A model wrapper that records real responses for replay.

use crate::{GenerateRequest, GenerateResponse, Model, ModelFuture};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::Mutex;

/// Wraps a model and keeps a copy of every response it returns, so a run
/// against a real provider can be saved once and replayed in tests with
/// [`super::ScriptedModel::replay`]. [`super::Cassette`] does both for you.
///
/// It answers exactly as the wrapped model does. A call that fails is passed
/// through and not recorded. A streaming caller is answered all at once, after
/// the whole response has arrived, because recording needs the whole
/// response. Of each request it keeps the model and the tool names, so a
/// replay can tell when the code under test has changed.
///
/// ```
/// use freyja::testing::{Recorder, ScriptedModel};
/// use freyja::Agent;
/// use std::sync::Arc;
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let file = std::env::temp_dir().join(format!("freyja-doc-{}.jsonl", std::process::id()));
///
/// let model = Arc::new(Recorder::new(ScriptedModel::new().text("hi")));
/// Agent::new(model.clone()).ask("hi").await?;
/// model.save(&file)?;
///
/// let run = Agent::new(ScriptedModel::replay(&file)?).ask("hi").await?;
/// assert_eq!(run.answer, "hi");
/// # std::fs::remove_file(&file)?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct Recorder<M> {
    model: M,
    lines: Mutex<Vec<Line>>,
}

/// What a recording keeps of a request: enough to notice that the code
/// under test changed, and not the whole conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Shape {
    model: Option<String>,
    tools: Vec<String>,
}

impl Shape {
    pub(super) fn of(request: &GenerateRequest) -> Self {
        let mut tools: Vec<String> = request.tools.iter().map(|tool| tool.name.clone()).collect();
        tools.sort();
        Self {
            model: request.model.clone(),
            tools,
        }
    }
}

impl fmt::Display for Shape {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.model {
            Some(model) => write!(formatter, "the model {model:?}")?,
            None => write!(formatter, "the endpoint's default model")?,
        }
        write!(formatter, " with the tools {:?}", self.tools)
    }
}

/// One line of a version 2 recording.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Line {
    #[serde(flatten)]
    pub(super) shape: Shape,
    pub(super) response: GenerateResponse,
}

impl<M: Model> Recorder<M> {
    /// Wraps `model`, with nothing recorded yet.
    pub fn new(model: M) -> Self {
        Self {
            model,
            lines: Mutex::new(Vec::new()),
        }
    }

    /// Writes every response recorded so far to `path`, replacing the file
    /// and creating its folder.
    ///
    /// The file is JSON Lines: a header line `{"freyja_recording":2}`, then
    /// one line per call holding the model and tool names asked for and the
    /// response.
    pub fn save(&self, path: impl AsRef<std::path::Path>) -> std::io::Result<()> {
        let path = path.as_ref();
        let mut out = String::from("{\"freyja_recording\":2}\n");
        for line in self.lines.lock().expect("not poisoned").iter() {
            out.push_str(&serde_json::to_string(line).map_err(std::io::Error::other)?);
            out.push('\n');
        }
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        std::fs::write(path, out)
    }
}

impl<M: Model> Model for Recorder<M> {
    fn name(&self) -> &str {
        self.model.name()
    }

    fn generate<'a>(&'a self, request: &'a GenerateRequest) -> ModelFuture<'a, GenerateResponse> {
        Box::pin(async move {
            let response = self.model.generate(request).await?;
            self.lines.lock().expect("not poisoned").push(Line {
                shape: Shape::of(request),
                response: response.clone(),
            });
            Ok(response)
        })
    }
}
