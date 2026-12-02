//! Interface between the embedding index and its local or remote backend.

use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderKind {
    Local,
    Remote,
}

/// The vector space produced by a provider. The index also scopes this
/// identity to an account. A provider's identity stays fixed for its lifetime.
/// Resolve a positive dimension from configuration or a probe before the
/// provider is used for indexing or search.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProviderId {
    pub kind: ProviderKind,
    pub model: String,
    pub dims: usize,
    /// Changes when a provider setting or encoder update can change its
    /// vectors. Use an opaque value here for endpoint identity.
    pub revision: String,
}

/// Positive bounds for preparing and grouping input passages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddingLimits {
    /// Token budget, including any markers the encoder adds. Use the
    /// encoder's tokenizer when it is available. A remote provider without
    /// a tokenizer supplies a conservative character limit as well.
    pub max_input_tokens: usize,
    /// Maximum passages in one provider request.
    pub max_batch: usize,
    /// Maximum Unicode scalar values in each passage or query.
    pub max_chars_per_input: usize,
}

/// The text a provider can embed. The indexer owns the account, message and
/// passage identifiers and associates them with each result in batch order.
#[derive(Clone, Copy)]
pub struct Passage<'a> {
    pub text: &'a str,
}

/// Errors that can be displayed or logged without recording mail, secrets,
/// endpoint URLs, or response bodies.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum EmbedError {
    /// A transient failure such as a timeout, connection error, or rate limit.
    #[error("embedding provider could not complete the request")]
    Retryable { retry_after: Option<Duration> },
    /// A provider-wide failure such as invalid credentials or a missing
    /// model. Pause indexing and keep the unfinished passages pending.
    #[error("embedding provider needs attention")]
    Fatal { status: Option<u16> },
    /// The provider identified a problem with the input. The indexer can
    /// isolate it by splitting the batch and trying the other passages.
    #[error("embedding input was rejected")]
    Rejected { status: Option<u16> },
    /// The provider cannot run, for example because local weights are absent.
    #[error("embedding provider is unavailable")]
    Unavailable,
    /// The result does not satisfy the vector or batch contract.
    #[error("embedding provider returned invalid vectors")]
    Invalid,
}

/// A configured backend for document and query embeddings. Off mode has no
/// provider. A configured backend can run on a background worker.
/// Calls that wait on a remote service have a finite total deadline including
/// retries. Expiring that deadline returns [`EmbedError::Retryable`].
pub trait EmbeddingProvider: Send + Sync {
    fn identity(&self) -> ProviderId;
    fn limits(&self) -> EmbeddingLimits;

    /// Return one finite, L2-normalized vector of `identity().dims` for each
    /// passage in input order. A failed batch returns an error for the whole
    /// batch. Callers skip blank passages and respect the input limits. An
    /// empty batch returns an empty result without a request or model run.
    fn embed_batch(&self, passages: &[Passage<'_>]) -> Result<Vec<Vec<f32>>, EmbedError>;

    /// Embed a nonblank query within the input limits in the same vector
    /// space and with the same vector guarantees as the indexed passages.
    fn embed_query(&self, query: &str) -> Result<Vec<f32>, EmbedError>;
}
