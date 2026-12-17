//! Sending a call to a second model when the first is down.

use crate::client::provider::{Model, ModelFuture};
use crate::model::GenerateRequest;
use crate::{Error, EventStream, GenerateResponse};

/// A [`Model`] that sends a call to `backup` when `primary` fails in a way
/// another model could get past.
///
/// That is a failure [`Error::is_retryable`] names, such as a rate limit, a
/// `503` or a dropped connection, and two that waiting does not cure but
/// another endpoint does: [`Error::QuotaExceeded`], and an
/// [`Error::Http`] whose endpoint could not be reached. Any other error, such as
/// a bad request, is the caller's to fix and is returned from `primary` as
/// it is. When `backup` fails too, its error is returned.
///
/// The same request goes to both, so leave the model name off the agent and
/// give each client its own:
///
/// ```no_run
/// use freyja::{Agent, Client, EndpointPreset, Fallback, Retry};
///
/// # fn run() -> Result<(), freyja::Error> {
/// let primary = Client::from_env(EndpointPreset::Anthropic.config().default_model("claude-sonnet-5-5"))?;
/// let backup = Client::from_env(EndpointPreset::OpenAi.config().default_model("gpt-5.4-mini"))?;
/// let model = Fallback::new(
///     Retry::new(primary, |wait| tokio::time::sleep(wait)),
///     Retry::new(backup, |wait| tokio::time::sleep(wait)),
/// );
/// let agent = Agent::new(model);
/// # Ok(())
/// # }
/// ```
///
/// Behind [`crate::Retry`], the primary gets its tries before the backup is
/// asked. A chain of three is a `Fallback` inside a `Fallback`.
///
/// A stream falls over only until it starts. A failure after events have
/// arrived is returned, since the backup would repeat what was already shown.
pub struct Fallback<A, B> {
    primary: A,
    backup: B,
}

impl<A: Model, B: Model> Fallback<A, B> {
    /// Calls `primary`, and `backup` when `primary` is unavailable.
    pub fn new(primary: A, backup: B) -> Self {
        Self { primary, backup }
    }
}

/// Whether another model could succeed where this error's model failed.
fn falls_over(error: &Error) -> bool {
    error.is_retryable()
        || matches!(
            error,
            Error::QuotaExceeded { .. }
                | Error::Http {
                    kind: crate::client::error::TransportError::Connect,
                    ..
                }
        )
}

impl<A: Model, B: Model> Model for Fallback<A, B> {
    /// The primary's name: errors and logs name the model the call was meant
    /// for. [`GenerateResponse::model`] names the one that answered.
    fn name(&self) -> &str {
        self.primary.name()
    }

    fn generate<'a>(&'a self, request: &'a GenerateRequest) -> ModelFuture<'a, GenerateResponse> {
        Box::pin(async move {
            match self.primary.generate(request).await {
                Err(error) if falls_over(&error) => self.backup.generate(request).await,
                result => result,
            }
        })
    }

    fn stream<'a>(&'a self, request: &'a GenerateRequest) -> ModelFuture<'a, EventStream> {
        Box::pin(async move {
            match self.primary.stream(request).await {
                Err(error) if falls_over(&error) => self.backup.stream(request).await,
                result => result,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::ScriptedModel;
    use crate::{Message, Role};

    fn request() -> GenerateRequest {
        GenerateRequest::new().message(Message::text(Role::User, "hi"))
    }

    fn unavailable() -> Error {
        Error::ServerError {
            endpoint: "primary".into(),
            status: 503,
            body: "high demand".into(),
        }
    }

    #[tokio::test]
    async fn an_unavailable_primary_hands_the_call_to_the_backup() {
        let model = Fallback::new(
            ScriptedModel::new().error(unavailable()),
            ScriptedModel::new().text("hi"),
        );
        let response = model.generate(&request()).await.unwrap();
        assert_eq!(response.output_text(), "hi");
    }

    #[tokio::test]
    async fn a_spent_quota_also_falls_over() {
        let spent = Error::QuotaExceeded {
            endpoint: "primary".into(),
            status: 402,
            body: "out of credit".into(),
        };
        let model = Fallback::new(
            ScriptedModel::new().error(spent),
            ScriptedModel::new().text("hi"),
        );
        let mut stream = model.stream(&request()).await.unwrap();
        while stream.next().await.unwrap().is_some() {}
        let response = stream.into_response().unwrap();
        assert_eq!(response.output_text(), "hi");
    }

    #[tokio::test]
    async fn an_unreachable_primary_falls_over() {
        let unreachable = Error::Http {
            endpoint: "primary".into(),
            kind: crate::client::error::TransportError::Connect,
            message: "connection refused".into(),
        };
        assert!(!unreachable.is_retryable());
        let model = Fallback::new(
            ScriptedModel::new().error(unreachable),
            ScriptedModel::new().text("hi"),
        );
        let response = model.generate(&request()).await.unwrap();
        assert_eq!(response.output_text(), "hi");
    }

    #[tokio::test]
    async fn a_bad_request_is_returned_without_asking_the_backup() {
        let bad = Error::BadRequest {
            endpoint: "primary".into(),
            body: "no".into(),
        };
        let model = Fallback::new(
            ScriptedModel::new().error(bad),
            ScriptedModel::new().text("hi"),
        );
        let error = model.generate(&request()).await.unwrap_err();
        assert!(matches!(error, Error::BadRequest { .. }));
        assert!(model.backup.requests().is_empty());
    }

    #[tokio::test]
    async fn when_both_fail_the_backups_error_is_returned() {
        let limited = Error::RateLimit {
            endpoint: "backup".into(),
            retry_after: None,
            body: String::new(),
        };
        let model = Fallback::new(
            ScriptedModel::new().error(unavailable()),
            ScriptedModel::new().error(limited),
        );
        let error = model.generate(&request()).await.unwrap_err();
        assert!(matches!(error, Error::RateLimit { .. }));
    }
}
