//! Many requests sent at once and answered within a day, at half price.

mod anthropic;
mod openai;

use crate::client::Client;
use crate::dialect::{Dialect, WireDialect, refusal};
use crate::endpoint::EndpointConfig;
use crate::error::Error;
use crate::model::{GenerateRequest, GenerateResponse};
use serde_json::Value;
use std::collections::HashSet;

/// One request in a batch, under the id its result comes back with.
#[derive(Debug, Clone)]
pub struct BatchRequest {
    /// Names the request's result: 1 to 64 ASCII letters, digits, `-` and
    /// `_`, unique within the batch. Anthropic requires that pattern, so
    /// Freyja holds every provider to it and a batch moves between them.
    pub id: String,
    /// The request, as [`Client::generate`] would send it.
    pub request: GenerateRequest,
}

impl BatchRequest {
    /// Names `request` with `id`.
    pub fn new(id: impl Into<String>, request: GenerateRequest) -> Self {
        Self {
            id: id.into(),
            request,
        }
    }
}

/// A batch as the provider last reported it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Batch {
    /// The provider's id. Keep it: [`Client::batch`],
    /// [`Client::batch_results`] and [`Client::cancel_batch`] take it, from
    /// this process or a later one.
    pub id: String,
    /// Where the batch is.
    pub status: BatchStatus,
    /// How many requests it holds and how they went so far.
    pub counts: BatchCounts,
}

/// Where a batch is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum BatchStatus {
    /// Accepted and being worked on.
    InProgress,
    /// A cancel was asked for and has not finished.
    Cancelling,
    /// Done, cancelled or expired. Results are ready.
    Ended,
    /// The provider rejected the batch as a whole, and there are no results.
    Failed,
}

/// How many requests a batch holds and how they went so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct BatchCounts {
    /// Every request in the batch.
    pub total: u64,
    /// Requests answered.
    pub succeeded: u64,
    /// Requests that failed, were cancelled or expired.
    pub failed: u64,
}

/// The result of one request, under the id it was sent with.
#[derive(Debug)]
#[non_exhaustive]
pub struct BatchResult {
    /// The id from [`BatchRequest::id`].
    pub id: String,
    /// What became of the request.
    pub outcome: BatchOutcome,
}

/// What became of one request in a batch.
#[derive(Debug)]
#[non_exhaustive]
pub enum BatchOutcome {
    /// Answered. The response is what [`Client::generate`] would return.
    Succeeded(GenerateResponse),
    /// Failed, with the error `generate` would have returned.
    Failed(Error),
    /// Cancelled before it ran.
    Cancelled,
    /// Not run before the batch expired.
    Expired,
}

/// The two batch APIs Freyja speaks.
enum Family {
    /// OpenAI, with the path its batch lines post to.
    OpenAi(&'static str),
    Anthropic,
}

fn family(config: &EndpointConfig) -> Result<Family, Error> {
    match config.dialect {
        Dialect::OpenAiResponses => Ok(Family::OpenAi("/v1/responses")),
        Dialect::OpenAiChat => Ok(Family::OpenAi("/v1/chat/completions")),
        Dialect::Anthropic => Ok(Family::Anthropic),
        Dialect::Gemini => Err(refusal::unsupported(config, refusal::BATCH)),
    }
}

fn invalid(config: &EndpointConfig, message: String) -> Error {
    Error::InvalidRequest {
        endpoint: config.name.clone(),
        message,
    }
}

fn malformed(config: &EndpointConfig, message: String) -> Error {
    Error::InvalidResponse {
        endpoint: config.name.clone(),
        message,
    }
}

fn missing(config: &EndpointConfig, field: &str) -> Error {
    malformed(config, format!("batch response has no {field}"))
}

/// Whether `id` can go into a URL path as it is.
fn path_safe(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// A provider's batch id, refused when it could leave its path segment.
fn batch_id<'a>(config: &EndpointConfig, id: &'a str) -> Result<&'a str, Error> {
    if path_safe(id) {
        Ok(id)
    } else {
        Err(invalid(
            config,
            format!("batch id {id:?} may hold only ASCII letters, digits, - and _"),
        ))
    }
}

fn validate(config: &EndpointConfig, requests: &[BatchRequest]) -> Result<(), Error> {
    if requests.is_empty() {
        return Err(invalid(config, "a batch needs at least one request".into()));
    }
    let mut seen = HashSet::new();
    for request in requests {
        if request.id.len() > 64 || !path_safe(&request.id) {
            return Err(invalid(
                config,
                format!(
                    "request id {:?} must be 1 to 64 ASCII letters, digits, - or _",
                    request.id
                ),
            ));
        }
        if !seen.insert(request.id.as_str()) {
            return Err(invalid(
                config,
                format!("request id {:?} appears twice", request.id),
            ));
        }
    }
    Ok(())
}

/// The JSON [`Client::generate`] would send for `request`.
fn body(config: &EndpointConfig, request: &GenerateRequest) -> Result<Value, Error> {
    crate::dialect::with_dialect!(config.dialect, |provider| {
        let wire = provider.build(request, config)?;
        crate::transport::to_value(&wire, request, config)
    })
}

/// A response body read by the dialect's own parser.
fn parse(config: &EndpointConfig, body: &str) -> Result<GenerateResponse, Error> {
    crate::dialect::with_dialect!(config.dialect, |provider| provider.parse(body, config))
}

fn to_bytes(config: &EndpointConfig, value: &Value) -> Result<Vec<u8>, Error> {
    serde_json::to_vec(value).map_err(|error| invalid(config, format!("batch body: {error}")))
}

async fn read_json(config: &EndpointConfig, response: reqwest::Response) -> Result<Value, Error> {
    let body = crate::transport::read_body(response, &config.name).await?;
    serde_json::from_str(&body).map_err(|error| malformed(config, format!("batch body: {error}")))
}

/// Refuses to read results before there are any.
fn ended(config: &EndpointConfig, batch: &Batch) -> Result<(), Error> {
    if batch.status == BatchStatus::Ended {
        Ok(())
    } else {
        Err(invalid(
            config,
            format!(
                "batch {} is {:?}, and results come once it has ended",
                batch.id, batch.status
            ),
        ))
    }
}

/// Sending a batch, checking on it, reading its results and cancelling it.
///
/// OpenAI and Anthropic answer a batch within 24 hours at half the price of
/// the same requests sent one by one. Gemini returns
/// [`Error::UnsupportedCapability`]: its batches take a request format this
/// dialect does not speak.
///
/// ```no_run
/// use freyja::{BatchOutcome, BatchRequest, BatchStatus, Client, Preset, GenerateRequest, Message, Role};
///
/// # async fn run() -> Result<(), freyja::Error> {
/// let client = Client::from_preset(Preset::Anthropic);
/// let requests: Vec<BatchRequest> = ["a", "b"]
///     .into_iter()
///     .map(|id| BatchRequest::new(id, GenerateRequest::new().message(Message::text(Role::User, "hi"))))
///     .collect();
/// let batch = client.submit_batch(&requests).await?;
///
/// while client.batch(&batch.id).await?.status != BatchStatus::Ended {
///     tokio::time::sleep(std::time::Duration::from_secs(60)).await;
/// }
/// for result in client.batch_results(&batch.id).await? {
///     if let BatchOutcome::Succeeded(response) = result.outcome {
///         println!("{}: {}", result.id, response.output_text());
///     }
/// }
/// # Ok(())
/// # }
/// ```
impl Client {
    /// Sends `requests` as one batch.
    ///
    /// Nothing is sent when the batch is empty, an id is malformed or
    /// repeated, or a request is one [`Client::check`] refuses.
    pub async fn submit_batch(&self, requests: &[BatchRequest]) -> Result<Batch, Error> {
        self.require_key()?;
        let family = family(&self.config)?;
        validate(&self.config, requests)?;
        match family {
            Family::OpenAi(endpoint) => openai::submit(self, endpoint, requests).await,
            Family::Anthropic => anthropic::submit(self, requests).await,
        }
    }

    /// The batch `id` as the provider reports it now.
    pub async fn batch(&self, id: &str) -> Result<Batch, Error> {
        self.require_key()?;
        let family = family(&self.config)?;
        let id = batch_id(&self.config, id)?;
        match family {
            Family::OpenAi(_) => openai::get(self, id).await.map(|(batch, _)| batch),
            Family::Anthropic => anthropic::get(self, id).await,
        }
    }

    /// Every result of the batch `id`, in the order the provider gives them.
    ///
    /// Match results to requests by [`BatchResult::id`], since providers do
    /// not keep the order requests were sent in. Returns
    /// [`Error::InvalidRequest`] until the batch has ended.
    pub async fn batch_results(&self, id: &str) -> Result<Vec<BatchResult>, Error> {
        self.require_key()?;
        let family = family(&self.config)?;
        let id = batch_id(&self.config, id)?;
        match family {
            Family::OpenAi(_) => openai::results(self, id).await,
            Family::Anthropic => anthropic::results(self, id).await,
        }
    }

    /// Asks the provider to stop the batch `id`. Requests already answered
    /// keep their results.
    pub async fn cancel_batch(&self, id: &str) -> Result<Batch, Error> {
        self.require_key()?;
        let family = family(&self.config)?;
        let id = batch_id(&self.config, id)?;
        match family {
            Family::OpenAi(_) => openai::cancel(self, id).await,
            Family::Anthropic => anthropic::cancel(self, id).await,
        }
    }

    /// Sends one call to a batch endpoint and returns the response once its
    /// status is a success.
    async fn batch_call(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<(Vec<u8>, &str)>,
    ) -> Result<reqwest::Response, Error> {
        let response = crate::transport::send(
            &self.http,
            &self.config,
            self.api_key.as_deref(),
            method,
            self.config.send_url_at(path),
            body,
        )
        .await?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let retry_after = crate::transport::parse_retry_after(response.headers());
        let body = crate::transport::read_error_body(response, &self.config.name).await?;
        Err(Error::from_status(
            self.config.name.clone(),
            status.as_u16(),
            retry_after,
            body,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::endpoint::Preset;
    use crate::model::{Message, Role};

    fn config() -> EndpointConfig {
        Preset::Anthropic.config()
    }

    fn request(id: &str) -> BatchRequest {
        BatchRequest::new(
            id,
            GenerateRequest::new().message(Message::text(Role::User, "hi")),
        )
    }

    #[test]
    fn ids_must_be_short_safe_and_unique() {
        let long = "a".repeat(65);
        for bad in ["", "a b", "a/b", "ä", long.as_str()] {
            assert!(validate(&config(), &[request(bad)]).is_err(), "{bad:?}");
        }
        assert!(validate(&config(), &[request("a"), request("a")]).is_err());
        assert!(validate(&config(), &[]).is_err());
        assert!(validate(&config(), &[request("a-1"), request("B_2")]).is_ok());
    }

    #[test]
    fn a_batch_id_cannot_leave_its_path_segment() {
        for bad in ["", "../files", "a?b", "a/b"] {
            assert!(batch_id(&config(), bad).is_err(), "{bad:?}");
        }
        assert!(batch_id(&config(), "msgbatch_01-x").is_ok());
    }

    #[test]
    fn gemini_is_refused() {
        let error = family(&Preset::Gemini.config())
            .err()
            .map(|error| error.to_string());
        assert!(error.is_some_and(|message| message.contains(refusal::BATCH)));
    }
}
