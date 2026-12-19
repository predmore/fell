//! [`RemoteProvider`]: `fell-core`'s [`EmbeddingProvider`] over an
//! OpenAI-compatible `POST /embeddings`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fell_core::{
    ApiKey, EmbedError, EmbeddingLimits, EmbeddingProvider, Passage, ProviderId, ProviderKind,
    RemoteConfig,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    Clock, Endpoint, EndpointError, HttpRequest, HttpTransport, PlainHttp, SystemClock,
    TransportError,
};

pub const DEFAULT_CONCURRENCY: usize = 2;
pub const MAX_CONCURRENCY: usize = 8;
/// Tries per request, including the first. Their total time is bounded by
/// this many request timeouts.
const MAX_ATTEMPTS: u32 = 4;
const MAX_BATCH: usize = 2048;
const MAX_RESPONSE_BYTES: usize = 64 << 20;
/// The longest request timeout a configuration may ask for.
const MAX_TIMEOUT: Duration = Duration::from_secs(600);
/// Bytes allowed per vector component in a response, generous enough for
/// pretty-printed JSON.
const BYTES_PER_VALUE: usize = 48;
/// Without the provider's tokenizer, assume a token can be as short as
/// three characters.
const CHARS_PER_TOKEN: usize = 3;
/// The only text a connection test or dimension probe sends.
pub const PROBE_TEXT: &str = "Fell is checking that this embedding endpoint works.";

pub struct RemoteOptions {
    pub plain_http: PlainHttp,
    /// Requests in flight for one `embed_batch`, clamped to 1..=8.
    pub concurrency: usize,
    pub clock: Arc<dyn Clock>,
}

impl RemoteOptions {
    pub fn new(plain_http: PlainHttp) -> Self {
        Self {
            plain_http,
            concurrency: DEFAULT_CONCURRENCY,
            clock: Arc::new(SystemClock),
        }
    }
}

/// Opening or testing an endpoint failed. Messages name only the host and
/// an HTTP status, never the URL path, the key, or anything the server sent.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RemoteError {
    #[error(transparent)]
    Endpoint(#[from] EndpointError),
    #[error("enter the embedding model name")]
    Model,
    #[error(
        "batch size, input tokens and dimensions must be greater than zero, and the timeout between zero and ten minutes"
    )]
    Limits,
    #[error("{}", describe(host, *error))]
    Request { host: String, error: EmbedError },
}

fn describe(host: &str, error: EmbedError) -> String {
    match error {
        EmbedError::Retryable { .. } => format!("{host} did not answer in time or is busy"),
        EmbedError::Fatal {
            status: Some(status @ (401 | 403)),
        } => format!("{host} did not accept the API key (HTTP {status})"),
        EmbedError::Fatal {
            status: Some(status @ 404),
        } => format!("{host} has no embeddings endpoint or model by that name (HTTP {status})"),
        EmbedError::Fatal {
            status: Some(status),
        } => format!("{host} refused the request (HTTP {status})"),
        EmbedError::Fatal { status: None } => format!(
            "{host} could not be reached safely: it redirected, its certificate is not trusted, \
             or a plain http:// name pointed outside your network"
        ),
        EmbedError::Rejected { status } => match status {
            Some(status) => format!("{host} rejected the input (HTTP {status})"),
            None => format!("{host} rejected the input"),
        },
        EmbedError::Unavailable => format!("{host} is unavailable"),
        EmbedError::Invalid => format!("{host} returned vectors Fell cannot use"),
    }
}

/// What "Test connection" reports. No mail is sent, only [`PROBE_TEXT`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionReport {
    pub host: String,
    /// The final URL Fell posts to.
    pub url: String,
    pub latency: Duration,
    pub dims: usize,
    /// `None` when no `dimensions` was configured. `Some(false)` when the
    /// endpoint refused it or ignored it.
    pub dimensions_accepted: Option<bool>,
}

/// Test a configuration with one fixed string. When `dimensions` is set and
/// the endpoint rejects it, try once more without it to report the
/// endpoint's own size.
pub fn test_connection(
    config: &RemoteConfig,
    key: Option<ApiKey>,
    transport: Arc<dyn HttpTransport>,
    options: RemoteOptions,
) -> Result<ConnectionReport, RemoteError> {
    let client = Client::new(config, key, transport, &options)?;
    let start = client.clock.now();
    let probe = [PROBE_TEXT];
    let (vectors, dimensions_accepted) = match config.dimensions {
        None => (client.embed(&probe, None, None), None),
        Some(dimensions) => match client.embed(&probe, Some(dimensions), None) {
            Ok(vectors) => {
                let accepted = vectors[0].len() == dimensions as usize;
                (Ok(vectors), Some(accepted))
            }
            Err(EmbedError::Rejected { .. }) => (client.embed(&probe, None, None), Some(false)),
            Err(error) => (Err(error), None),
        },
    };
    let vectors = vectors.map_err(|error| client.error(error))?;
    Ok(ConnectionReport {
        host: client.endpoint.host(),
        url: client.endpoint.url().to_string(),
        latency: client.clock.now().saturating_duration_since(start),
        dims: vectors[0].len(),
        dimensions_accepted,
    })
}

pub struct RemoteProvider {
    client: Client,
    dimensions: Option<u32>,
    dims: usize,
    limits: EmbeddingLimits,
    concurrency: usize,
    revision: String,
}

impl RemoteProvider {
    /// Validate the configuration and settle the vector size. Without a
    /// configured `dimensions`, this sends [`PROBE_TEXT`] once to learn it.
    /// Call only after the account's consent for this endpoint is checked.
    pub fn open(
        config: &RemoteConfig,
        key: Option<ApiKey>,
        transport: Arc<dyn HttpTransport>,
        options: RemoteOptions,
    ) -> Result<Self, RemoteError> {
        Self::open_until(config, key, transport, options, &AtomicBool::new(false))
    }

    /// As [`RemoteProvider::open`], but the dimension probe starts no new
    /// attempt once `cancel` is set.
    pub fn open_until(
        config: &RemoteConfig,
        key: Option<ApiKey>,
        transport: Arc<dyn HttpTransport>,
        options: RemoteOptions,
        cancel: &AtomicBool,
    ) -> Result<Self, RemoteError> {
        let client = Client::new(config, key, transport, &options)?;
        let dims = match config.dimensions {
            Some(dimensions) => dimensions as usize,
            None => client
                .embed_until(&[PROBE_TEXT], None, None, &|| {
                    cancel.load(Ordering::Relaxed)
                })
                .map_err(|error| client.error(error))?[0]
                .len(),
        };
        let mut hash = Sha256::new();
        for field in [
            client.endpoint.url().as_str(),
            &client.model,
            &config.dimensions.map(|d| d.to_string()).unwrap_or_default(),
        ] {
            hash.update((field.len() as u64).to_be_bytes());
            hash.update(field);
        }
        let revision = format!("{:x}", hash.finalize())[..32].to_owned();
        Ok(Self {
            dimensions: config.dimensions,
            dims,
            limits: EmbeddingLimits {
                max_input_tokens: config.max_input_tokens,
                // Keep each response under the size cap.
                max_batch: config.max_batch.min(MAX_BATCH).min(
                    ((MAX_RESPONSE_BYTES - (64 << 10))
                        / dims.saturating_mul(BYTES_PER_VALUE).max(1))
                    .max(1),
                ),
                max_chars_per_input: config.max_input_tokens.saturating_mul(CHARS_PER_TOKEN),
            },
            concurrency: options.concurrency.clamp(1, MAX_CONCURRENCY),
            revision,
            client,
        })
    }

    /// The host, for the activity indicator and the ledger.
    pub fn host(&self) -> String {
        self.client.endpoint.host()
    }

    fn embed_chunk(
        &self,
        texts: &[&str],
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.client
            .embed_until(texts, self.dimensions, Some(self.dims), stop)
    }
}

impl std::fmt::Debug for RemoteProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteProvider")
            .field("host", &self.host())
            .field("dims", &self.dims)
            .finish_non_exhaustive()
    }
}

impl EmbeddingProvider for RemoteProvider {
    fn identity(&self) -> ProviderId {
        ProviderId {
            kind: ProviderKind::Remote,
            model: self.client.model.clone(),
            dims: self.dims,
            revision: self.revision.clone(),
        }
    }

    fn limits(&self) -> EmbeddingLimits {
        self.limits
    }

    fn embed_batch(&self, passages: &[Passage<'_>]) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.embed_batch_until(passages, &AtomicBool::new(false))
    }

    /// Stops before the next request or retry once `cancel` is set. A
    /// request already sent runs to its timeout and its result is dropped.
    fn embed_batch_until(
        &self,
        passages: &[Passage<'_>],
        cancel: &AtomicBool,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        let cancelled = || cancel.load(Ordering::Relaxed);
        let texts: Vec<&str> = passages.iter().map(|passage| passage.text).collect();
        let chunks: Vec<&[&str]> = texts.chunks(self.limits.max_batch).collect();
        match chunks.as_slice() {
            [] => return Ok(Vec::new()),
            [only] => return self.embed_chunk(only, &cancelled),
            _ => {}
        }
        let next = AtomicUsize::new(0);
        let failed = AtomicBool::new(false);
        let results: Vec<Mutex<Option<Result<_, _>>>> =
            chunks.iter().map(|_| Mutex::new(None)).collect();
        std::thread::scope(|scope| {
            for _ in 0..self.concurrency.min(chunks.len()) {
                scope.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let stop = || failed.load(Ordering::Relaxed) || cancelled();
                        if i >= chunks.len() || stop() {
                            break;
                        }
                        let result = self.embed_chunk(chunks[i], &stop);
                        // Stop early only for provider-wide failures, so a
                        // timeout on one chunk cannot hide a bad key on another.
                        if let Err(EmbedError::Fatal { .. } | EmbedError::Unavailable) = result {
                            failed.store(true, Ordering::Relaxed);
                        }
                        *results[i].lock().unwrap() = Some(result);
                    }
                });
            }
        });
        let results: Vec<_> = results
            .into_iter()
            .map(|slot| slot.into_inner().unwrap())
            .collect();
        // A bad key or missing model must not hide behind another chunk's
        // timeout, so report the most serious failure.
        if let Some(error) = results
            .iter()
            .filter_map(|r| r.as_ref()?.as_ref().err())
            .max_by_key(|error| severity(**error))
        {
            return Err(*error);
        }
        // Chunks left unsent after a cancel are a clean stop, not bad input.
        if cancelled() && results.iter().any(Option::is_none) {
            return Err(EmbedError::Retryable { retry_after: None });
        }
        let mut out = Vec::with_capacity(texts.len());
        for result in results {
            out.extend(result.ok_or(EmbedError::Invalid)??);
        }
        Ok(out)
    }

    fn embed_query(&self, query: &str) -> Result<Vec<f32>, EmbedError> {
        self.embed_chunk(&[query], &|| false)?
            .pop()
            .ok_or(EmbedError::Invalid)
    }
}

struct Client {
    endpoint: Endpoint,
    model: String,
    key: Option<ApiKey>,
    timeout: Duration,
    transport: Arc<dyn HttpTransport>,
    clock: Arc<dyn Clock>,
}

#[derive(Serialize)]
struct Request<'a> {
    model: &'a str,
    input: &'a [&'a str],
    encoding_format: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    dimensions: Option<u32>,
}

#[derive(Deserialize)]
struct Response {
    data: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    index: Option<usize>,
    embedding: Vec<f64>,
}

impl Client {
    fn new(
        config: &RemoteConfig,
        key: Option<ApiKey>,
        transport: Arc<dyn HttpTransport>,
        options: &RemoteOptions,
    ) -> Result<Self, RemoteError> {
        let endpoint = Endpoint::parse(&config.base_url, options.plain_http)?;
        let model = config.model.trim();
        if model.is_empty() || model.len() > 512 || model.chars().any(char::is_control) {
            return Err(RemoteError::Model);
        }
        if config.max_batch == 0
            || config.max_input_tokens == 0
            || config.timeout.is_zero()
            || config.timeout > MAX_TIMEOUT
            || config.dimensions == Some(0)
        {
            return Err(RemoteError::Limits);
        }
        Ok(Self {
            endpoint,
            model: model.to_owned(),
            key,
            timeout: config.timeout,
            transport,
            clock: options.clock.clone(),
        })
    }

    fn error(&self, error: EmbedError) -> RemoteError {
        RemoteError::Request {
            host: self.endpoint.host(),
            error,
        }
    }

    /// One logical request with retries on timeouts, connection failures,
    /// 408, 429 and 5xx. `Retry-After` is honoured. All tries fit within
    /// [`MAX_ATTEMPTS`] request timeouts; a wait that would pass that
    /// returns [`EmbedError::Retryable`] with the delay for the caller.
    fn embed(
        &self,
        texts: &[&str],
        dimensions: Option<u32>,
        expected: Option<usize>,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.embed_until(texts, dimensions, expected, &|| false)
    }

    /// As [`Client::embed`], but gives up before another try once `stop` is
    /// set, so a provider-wide failure elsewhere does not keep resending.
    fn embed_until(
        &self,
        texts: &[&str],
        dimensions: Option<u32>,
        expected: Option<usize>,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let body = serde_json::to_vec(&Request {
            model: &self.model,
            input: texts,
            encoding_format: "float",
            dimensions,
        })
        .map_err(|_| EmbedError::Invalid)?;
        let deadline = self.clock.now() + self.timeout * MAX_ATTEMPTS;
        let mut attempt = 0;
        loop {
            if stop() {
                return Err(EmbedError::Retryable { retry_after: None });
            }
            let remaining = deadline.saturating_duration_since(self.clock.now());
            if remaining.is_zero() {
                return Err(EmbedError::Retryable { retry_after: None });
            }
            let result = self.attempt(&body, texts.len(), expected, remaining.min(self.timeout));
            attempt += 1;
            let Err(EmbedError::Retryable { retry_after }) = result else {
                return result;
            };
            let delay = retry_after.unwrap_or_else(|| backoff(attempt));
            let wake = self.clock.now().checked_add(delay);
            if attempt >= MAX_ATTEMPTS || wake.is_none_or(|wake| wake >= deadline) || stop() {
                return Err(EmbedError::Retryable { retry_after });
            }
            self.clock.sleep(delay);
        }
    }

    fn attempt(
        &self,
        body: &[u8],
        count: usize,
        expected: Option<usize>,
        timeout: Duration,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        let max_response_bytes = match expected {
            Some(dims) => count
                .saturating_mul(dims)
                .saturating_mul(BYTES_PER_VALUE)
                .saturating_add(64 << 10)
                .min(MAX_RESPONSE_BYTES),
            None => MAX_RESPONSE_BYTES,
        };
        let response = self
            .transport
            .post(&HttpRequest {
                url: self.endpoint.url(),
                body,
                bearer: self.key.as_ref(),
                timeout,
                max_response_bytes,
            })
            .map_err(|error| match error {
                TransportError::Timeout | TransportError::Connect | TransportError::Other => {
                    EmbedError::Retryable { retry_after: None }
                }
                TransportError::Redirect | TransportError::Tls | TransportError::PublicAddress => {
                    EmbedError::Fatal { status: None }
                }
                TransportError::TooLarge => EmbedError::Invalid,
            })?;
        match response.status {
            200..=299 if response.body.len() <= max_response_bytes => {
                parse(&response.body, count, expected)
            }
            200..=299 => Err(EmbedError::Invalid),
            408 | 429 | 500..=599 => Err(EmbedError::Retryable {
                retry_after: response.retry_after,
            }),
            400 | 413 | 422 => Err(EmbedError::Rejected {
                status: Some(response.status),
            }),
            status => Err(EmbedError::Fatal {
                status: Some(status),
            }),
        }
    }
}

/// Check the response against the request and L2-normalise every vector.
/// Nothing in the response other than these numbers is used.
fn parse(body: &[u8], count: usize, expected: Option<usize>) -> Result<Vec<Vec<f32>>, EmbedError> {
    let response: Response = serde_json::from_slice(body).map_err(|_| EmbedError::Invalid)?;
    if response.data.len() != count {
        return Err(EmbedError::Invalid);
    }
    let indexed = response
        .data
        .iter()
        .filter(|item| item.index.is_some())
        .count();
    if indexed != 0 && indexed != count {
        return Err(EmbedError::Invalid);
    }
    let dims = expected.unwrap_or(response.data[0].embedding.len());
    let mut out: Vec<Option<Vec<f32>>> = vec![None; count];
    for (position, item) in response.data.into_iter().enumerate() {
        let slot = out
            .get_mut(item.index.unwrap_or(position))
            .ok_or(EmbedError::Invalid)?;
        if slot.is_some() || dims == 0 || item.embedding.len() != dims {
            return Err(EmbedError::Invalid);
        }
        let mut vector: Vec<f32> = item.embedding.iter().map(|&v| v as f32).collect();
        let norm = vector
            .iter()
            .map(|&v| f64::from(v) * f64::from(v))
            .sum::<f64>()
            .sqrt();
        if !vector.iter().all(|v| v.is_finite()) || !norm.is_finite() || norm == 0.0 {
            return Err(EmbedError::Invalid);
        }
        for v in &mut vector {
            *v = (f64::from(*v) / norm) as f32;
        }
        *slot = Some(vector);
    }
    out.into_iter()
        .map(|v| v.ok_or(EmbedError::Invalid))
        .collect()
}

fn severity(error: EmbedError) -> u8 {
    match error {
        EmbedError::Retryable { .. } => 0,
        EmbedError::Rejected { .. } => 1,
        EmbedError::Invalid => 2,
        EmbedError::Unavailable => 3,
        EmbedError::Fatal { .. } => 4,
    }
}

/// 0.5 s, 1 s, 2 s … with up to 50% random jitter.
fn backoff(attempt: u32) -> Duration {
    use std::hash::{BuildHasher, RandomState};
    let base = Duration::from_millis(500) * 2u32.pow(attempt.saturating_sub(1).min(6));
    let jitter = RandomState::new().hash_one(attempt) % (base.as_millis() as u64 / 2 + 1);
    base + Duration::from_millis(jitter)
}

#[cfg(test)]
#[path = "provider_tests.rs"]
mod tests;
