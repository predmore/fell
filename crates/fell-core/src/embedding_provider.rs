//! Interface between the embedding index and its local or remote backend.

use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderKind {
    Local,
    Remote,
}

/// The vector space produced by a provider. The index also scopes this
/// identity to an account. A provider's identity stays fixed for its lifetime.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProviderId {
    pub kind: ProviderKind,
    pub model: String,
    pub dims: usize,
    /// Changes when a provider setting or encoder update can change its
    /// vectors. Use an opaque value here for endpoint identity.
    pub revision: String,
}

/// The indexer uses these bounds to prepare and group input passages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddingLimits {
    pub max_input_tokens: usize,
    pub max_batch: usize,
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
    #[error("embedding provider could not complete the request")]
    Retryable { retry_after: Option<Duration> },
    #[error("embedding provider rejected the request")]
    Fatal { status: Option<u16> },
    #[error("embedding provider is unavailable")]
    Unavailable,
    #[error("embedding provider returned invalid vectors")]
    Invalid,
}

/// A configured backend for document and query embeddings. Off mode has no
/// provider. A configured backend can run on a background worker.
pub trait EmbeddingProvider: Send + Sync {
    fn identity(&self) -> ProviderId;
    fn limits(&self) -> EmbeddingLimits;

    /// Return one finite vector of `identity().dims` for each passage in
    /// input order. A failed batch returns an error for the whole batch.
    fn embed_batch(&self, passages: &[Passage<'_>]) -> Result<Vec<Vec<f32>>, EmbedError>;

    /// Embed a query in the same vector space as the indexed passages.
    fn embed_query(&self, query: &str) -> Result<Vec<f32>, EmbedError>;
}
