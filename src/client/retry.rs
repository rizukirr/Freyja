//! Retrying one model call, not the run around it.

use crate::client::provider::{Model, ModelFuture};
use crate::model::GenerateRequest;
use crate::{EventStream, GenerateResponse};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

type Sleep = Arc<dyn Fn(Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// A [`Model`] that tries a failed call again when the error says another
/// try could succeed.
///
/// Retrying the call rather than the run matters once tools are involved. An
/// agent that fails on its fifth model call and is asked again starts over
/// and runs every tool again, side effects included. Behind `Retry` only the
/// failed call is repeated, and the run goes on.
///
/// A call is retried when [`crate::Error::is_retryable`] is true: a rate
/// limit, a server error such as a `503` or Anthropic's `529`, or a dropped
/// connection. It waits what the endpoint asked for in `Retry-After`, or
/// else one second, then two, then four. A wait longer than
/// [`Retry::max_wait`] is not waited out: the error is returned.
///
/// Freyja picks no async runtime, so the caller hands over its sleep:
///
/// ```no_run
/// use freyja::{Agent, Client, EndpointPreset, Retry};
///
/// # fn run() -> Result<(), freyja::Error> {
/// let client = Client::from_env(EndpointPreset::Gemini)?;
/// let model = Retry::new(client, |wait| tokio::time::sleep(wait));
/// let agent = Agent::new(model);
/// # Ok(())
/// # }
/// ```
///
/// A stream is retried only until it starts. A failure after events have
/// arrived is returned, since a retry would repeat what was already shown.
pub struct Retry<M> {
    model: M,
    sleep: Sleep,
    attempts: u32,
    backoff: Duration,
    max_wait: Duration,
}

impl<M: Model> Retry<M> {
    /// Wraps `model`, waiting between tries with `sleep`, such as
    /// `tokio::time::sleep`. Three tries in all, by default.
    pub fn new<F, S>(model: M, sleep: F) -> Self
    where
        F: Fn(Duration) -> S + Send + Sync + 'static,
        S: Future<Output = ()> + Send + 'static,
    {
        Self {
            model,
            sleep: Arc::new(move |wait| Box::pin(sleep(wait))),
            attempts: 3,
            backoff: Duration::from_secs(1),
            max_wait: Duration::from_secs(60),
        }
    }

    /// How many tries in all, the first included. `1` never retries.
    pub fn attempts(mut self, attempts: u32) -> Self {
        self.attempts = attempts.max(1);
        self
    }

    /// The first wait when the endpoint names none, doubled after each try.
    pub fn backoff(mut self, first: Duration) -> Self {
        self.backoff = first;
        self
    }

    /// The longest wait worth taking. An endpoint asking for more gets its
    /// error returned instead. One minute by default.
    pub fn max_wait(mut self, wait: Duration) -> Self {
        self.max_wait = wait;
        self
    }

    /// Runs `call` until it succeeds, fails for good, or runs out of tries.
    async fn retrying<'a, T>(
        &'a self,
        call: impl Fn() -> ModelFuture<'a, T>,
    ) -> Result<T, crate::Error> {
        let mut tried = 1;
        loop {
            let error = match call().await {
                Ok(value) => return Ok(value),
                Err(error) => error,
            };
            if !error.is_retryable() || tried >= self.attempts {
                return Err(error);
            }
            let doubled = self.backoff.saturating_mul(1 << (tried - 1).min(16));
            let wait = error.retry_after().unwrap_or(doubled);
            if wait > self.max_wait {
                return Err(error);
            }
            (self.sleep)(wait).await;
            tried += 1;
        }
    }
}

impl<M: Model> Model for Retry<M> {
    fn name(&self) -> &str {
        self.model.name()
    }

    fn generate<'a>(&'a self, request: &'a GenerateRequest) -> ModelFuture<'a, GenerateResponse> {
        Box::pin(self.retrying(move || self.model.generate(request)))
    }

    fn stream<'a>(&'a self, request: &'a GenerateRequest) -> ModelFuture<'a, EventStream> {
        Box::pin(self.retrying(move || self.model.stream(request)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::ScriptedModel;
    use crate::{Agent, Error, Tool, ToolDefinition, ToolError, ToolFuture};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn unavailable() -> Error {
        Error::ServerError {
            endpoint: "scripted".into(),
            status: 503,
            body: "high demand".into(),
        }
    }

    /// A sleep that records each wait and returns at once.
    fn recorded() -> (
        Arc<Mutex<Vec<Duration>>>,
        impl Fn(Duration) -> std::future::Ready<()>,
    ) {
        let waits = Arc::new(Mutex::new(Vec::new()));
        let log = waits.clone();
        (waits, move |wait| {
            log.lock().unwrap().push(wait);
            std::future::ready(())
        })
    }

    fn request() -> GenerateRequest {
        GenerateRequest::new().message(crate::Message::text(crate::Role::User, "hi"))
    }

    #[tokio::test]
    async fn a_server_error_is_tried_again_with_growing_waits() {
        let (waits, sleep) = recorded();
        let model = ScriptedModel::new()
            .error(unavailable())
            .error(unavailable())
            .text("hi");
        let response = Retry::new(model, sleep).generate(&request()).await.unwrap();

        assert_eq!(response.output_text(), "hi");
        assert_eq!(
            *waits.lock().unwrap(),
            [Duration::from_secs(1), Duration::from_secs(2)]
        );
    }

    #[tokio::test]
    async fn the_endpoints_own_wait_wins_and_a_long_one_is_not_waited() {
        let (waits, sleep) = recorded();
        let limited = |seconds| Error::RateLimit {
            endpoint: "scripted".into(),
            retry_after: Some(Duration::from_secs(seconds)),
            body: String::new(),
        };
        let model = ScriptedModel::new()
            .error(limited(7))
            .error(limited(3_600))
            .text("hi");
        let error = Retry::new(model, sleep)
            .generate(&request())
            .await
            .unwrap_err();

        assert!(matches!(error, Error::RateLimit { .. }));
        assert_eq!(*waits.lock().unwrap(), [Duration::from_secs(7)]);
    }

    #[tokio::test]
    async fn a_bad_request_and_the_last_try_are_returned_as_they_are() {
        let (waits, sleep) = recorded();
        let bad = Error::InvalidRequest {
            endpoint: "scripted".into(),
            message: "no".into(),
        };
        let model = Arc::new(ScriptedModel::new().error(bad));
        let error = Retry::new(model.clone(), sleep)
            .generate(&request())
            .await
            .unwrap_err();
        assert!(matches!(error, Error::InvalidRequest { .. }));
        assert_eq!(model.requests().len(), 1);

        let (waits_two, sleep) = recorded();
        let model = Arc::new(
            ScriptedModel::new()
                .error(unavailable())
                .error(unavailable())
                .text("late"),
        );
        let error = Retry::new(model.clone(), sleep)
            .attempts(2)
            .generate(&request())
            .await
            .unwrap_err();
        assert!(matches!(error, Error::ServerError { .. }));
        assert_eq!(model.requests().len(), 2);
        assert!(waits.lock().unwrap().is_empty());
        assert_eq!(waits_two.lock().unwrap().len(), 1);
    }

    /// Counts its own runs, so a test can tell a retried call from a retried
    /// run.
    struct Counted(Arc<AtomicUsize>);

    impl Tool for Counted {
        fn name(&self) -> &str {
            "send_email"
        }
        fn definition(&self) -> ToolDefinition {
            ToolDefinition::new("send_email", "sends an email")
        }
        fn call<'a>(&'a self, _: &'a str, _: &'a crate::Context) -> ToolFuture<'a> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok::<_, ToolError>("sent".to_string()) })
        }
    }

    #[tokio::test]
    async fn a_failure_after_a_tool_ran_does_not_run_the_tool_again() {
        let (_, sleep) = recorded();
        let model = ScriptedModel::new()
            .tool_call("send_email", serde_json::json!({}))
            .error(unavailable())
            .text("done");
        let sent = Arc::new(AtomicUsize::new(0));
        let run = Agent::new(Retry::new(model, sleep))
            .tool(Counted(sent.clone()))
            .ask("email the team")
            .await
            .unwrap();

        assert_eq!(run.answer, "done");
        assert_eq!(sent.load(Ordering::SeqCst), 1);
    }
}
