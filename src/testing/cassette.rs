//! Record a real run once, then replay it in every run after.

use super::{Recorder, ScriptedModel};
use crate::{Error, GenerateRequest, GenerateResponse, Model, ModelFuture};
use std::path::{Path, PathBuf};

/// A model that replays a recording when the file exists and records one
/// when it does not, so only the first run of a test talks to the provider.
///
/// `record` makes the real model, and it runs only when there is nothing to
/// replay, so a replaying test needs no key. A recording is saved after
/// every response. Commit the file with the test, and delete it to record
/// again after the code under test changes. A replay that no longer fits
/// says so, as [`ScriptedModel::replay`] describes.
///
/// When the `CI` environment variable is set and the file is missing,
/// [`Cassette::new`] fails instead of recording, so a forgotten recording
/// never spends money in CI.
///
/// ```no_run
/// use freyja::testing::Cassette;
/// use freyja::{Agent, Client, EndpointPreset};
///
/// # async fn test() -> Result<(), Box<dyn std::error::Error>> {
/// let model = Cassette::new("tests/fixtures/greeting.jsonl", || {
///     Client::from_env(EndpointPreset::OpenAi)
/// })?;
/// let run = Agent::new(model).ask("hi").await?;
/// # Ok(())
/// # }
/// ```
pub struct Cassette {
    mode: Mode,
}

enum Mode {
    Replay(ScriptedModel),
    Record {
        recorder: Recorder<Box<dyn Model>>,
        path: PathBuf,
    },
}

impl Cassette {
    /// Replays `path` if it exists, or records into it from the model
    /// `record` makes.
    ///
    /// Fails with [`Error::InvalidRequest`] when the file is not a recording,
    /// or is missing while `CI` is set, and with `record`'s error when making
    /// the model fails.
    pub fn new<M: Model + 'static>(
        path: impl AsRef<Path>,
        record: impl FnOnce() -> Result<M, Error>,
    ) -> Result<Self, Error> {
        let path = path.as_ref();
        if path.exists() {
            let model = ScriptedModel::replay(path)
                .map_err(|error| failed(format!("could not replay {}: {error}", path.display())))?;
            return Ok(Self {
                mode: Mode::Replay(model),
            });
        }
        if std::env::var_os("CI").is_some() {
            return Err(failed(format!(
                "there is no recording at {}, and CI is set, so none is made. \
                 Run the test once outside CI to record it",
                path.display()
            )));
        }
        Ok(Self {
            mode: Mode::Record {
                recorder: Recorder::new(Box::new(record()?)),
                path: path.to_path_buf(),
            },
        })
    }

    /// Whether this cassette is recording, and so calling the real model.
    pub fn is_recording(&self) -> bool {
        matches!(self.mode, Mode::Record { .. })
    }
}

impl std::fmt::Debug for Cassette {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut out = formatter.debug_struct("Cassette");
        match &self.mode {
            Mode::Replay(_) => out.field("mode", &"replay"),
            Mode::Record { path, .. } => out.field("mode", &"record").field("path", path),
        };
        out.finish()
    }
}

impl Model for Cassette {
    fn name(&self) -> &str {
        match &self.mode {
            Mode::Replay(model) => model.name(),
            Mode::Record { recorder, .. } => recorder.name(),
        }
    }

    fn generate<'a>(&'a self, request: &'a GenerateRequest) -> ModelFuture<'a, GenerateResponse> {
        match &self.mode {
            Mode::Replay(model) => model.generate(request),
            Mode::Record { recorder, path } => Box::pin(async move {
                let response = recorder.generate(request).await?;
                recorder.save(path).map_err(|error| {
                    failed(format!("could not save {}: {error}", path.display()))
                })?;
                Ok(response)
            }),
        }
    }
}

fn failed(message: String) -> Error {
    Error::InvalidRequest {
        endpoint: "recording".into(),
        message,
    }
}
