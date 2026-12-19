//! Interface between the embedding index and its local or remote backend.

use std::{fmt, sync::Arc, time::Duration};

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
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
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
    /// The selected provider could not be loaded or configured.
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

    /// As [`EmbeddingProvider::embed_batch`], but stops early once `cancel`
    /// is set and then returns [`EmbedError::Retryable`]. Remote providers
    /// check it before each request and retry; a request already sent runs
    /// to its deadline and the caller discards its result. The default
    /// ignores `cancel`, which suits local models that finish quickly.
    fn embed_batch_until(
        &self,
        passages: &[Passage<'_>],
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        let _ = cancel;
        self.embed_batch(passages)
    }

    /// Embed a nonblank query within the input limits in the same vector
    /// space and with the same vector guarantees as the indexed passages.
    fn embed_query(&self, query: &str) -> Result<Vec<f32>, EmbedError>;
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddingMode {
    #[default]
    Off,
    Local,
    Remote,
}

/// Embedding settings for one account. An explicit mode always takes
/// precedence over the default for a new account.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct EmbeddingConfig {
    pub mode: EmbeddingMode,
    pub remote: Option<RemoteConfig>,
}

impl EmbeddingConfig {
    /// Use only when the account has no saved embedding settings.
    pub fn for_local_install(installed: bool) -> Self {
        Self {
            mode: if installed {
                EmbeddingMode::Local
            } else {
                EmbeddingMode::Off
            },
            remote: None,
        }
    }

    /// Drop the remote endpoint and delete its keyring entry. Remote mode
    /// becomes Off. If the keyring cannot delete the entry, the configuration
    /// is left as it was so the caller can retry after unlocking.
    pub fn clear_remote(
        &mut self,
        store: &dyn crate::credentials::PasswordStore,
    ) -> Result<(), crate::ApiKeyError> {
        if let Some(key) = self
            .remote
            .as_ref()
            .and_then(|remote| remote.api_key.as_ref())
        {
            key.remove(store)?;
        }
        self.remote = None;
        if self.mode == EmbeddingMode::Remote {
            self.mode = EmbeddingMode::Off;
        }
        Ok(())
    }

    /// Load only the selected provider. The application supplies the
    /// remote loader after checking consent for this configuration.
    pub fn load_provider(
        &self,
        local: impl FnOnce() -> Result<Option<Arc<dyn EmbeddingProvider>>, EmbedError>,
        remote: impl FnOnce(&RemoteConfig) -> Result<Arc<dyn EmbeddingProvider>, EmbedError>,
    ) -> Result<Option<Arc<dyn EmbeddingProvider>>, EmbedError> {
        match self.mode {
            EmbeddingMode::Off => Ok(None),
            EmbeddingMode::Local => local(),
            EmbeddingMode::Remote => {
                remote(self.remote.as_ref().ok_or(EmbedError::Unavailable)?).map(Some)
            }
        }
    }
}

/// Settings for one OpenAI-compatible endpoint. The transport validates
/// the URL and enforces its limits when it opens the provider.
#[derive(Clone, PartialEq, Eq)]
pub struct RemoteConfig {
    pub base_url: String,
    pub model: String,
    pub dimensions: Option<u32>,
    /// Where the bearer key is kept, if the endpoint needs one. The key
    /// itself is never part of the configuration.
    pub api_key: Option<crate::ApiKeyRef>,
    pub timeout: Duration,
    pub max_batch: usize,
    pub max_input_tokens: usize,
}

impl RemoteConfig {
    pub fn new(base_url: String, model: String) -> Self {
        Self {
            base_url,
            model,
            dimensions: None,
            api_key: None,
            timeout: Duration::from_secs(15),
            max_batch: 32,
            max_input_tokens: 512,
        }
    }
}

impl fmt::Debug for RemoteConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteConfig")
            .field("dimensions", &self.dimensions)
            .field("api_key", &self.api_key)
            .field("timeout", &self.timeout)
            .field("max_batch", &self.max_batch)
            .field("max_input_tokens", &self.max_input_tokens)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(ProviderKind);

    impl EmbeddingProvider for Fake {
        fn identity(&self) -> ProviderId {
            ProviderId {
                kind: self.0,
                model: "test".into(),
                dims: 1,
                revision: "1".into(),
            }
        }

        fn limits(&self) -> EmbeddingLimits {
            EmbeddingLimits {
                max_input_tokens: 10,
                max_batch: 2,
                max_chars_per_input: 10,
            }
        }

        fn embed_batch(&self, passages: &[Passage<'_>]) -> Result<Vec<Vec<f32>>, EmbedError> {
            Ok(vec![vec![1.0]; passages.len()])
        }

        fn embed_query(&self, _: &str) -> Result<Vec<f32>, EmbedError> {
            Ok(vec![1.0])
        }
    }

    #[test]
    fn load_only_the_selected_provider() {
        let mut config = EmbeddingConfig {
            mode: EmbeddingMode::Off,
            remote: Some(RemoteConfig::new(
                "https://example.test/v1".into(),
                "example".into(),
            )),
        };
        let off = config.load_provider(|| panic!("local loader"), |_| panic!("remote loader"));
        assert!(off.unwrap().is_none());
        config.mode = EmbeddingMode::Local;
        let local = config.load_provider(
            || Ok(Some(Arc::new(Fake(ProviderKind::Local)))),
            |_| panic!("remote loader"),
        );
        assert_eq!(local.unwrap().unwrap().identity().kind, ProviderKind::Local);
        config.mode = EmbeddingMode::Remote;
        let remote = config.load_provider(
            || panic!("local loader"),
            |config| {
                assert_eq!(config.model, "example");
                Ok(Arc::new(Fake(ProviderKind::Remote)))
            },
        );
        assert_eq!(
            remote.unwrap().unwrap().identity().kind,
            ProviderKind::Remote
        );
    }

    #[test]
    fn defaults_use_only_the_local_install() {
        assert_eq!(
            EmbeddingConfig::for_local_install(false).mode,
            EmbeddingMode::Off
        );
        assert_eq!(
            EmbeddingConfig::for_local_install(true).mode,
            EmbeddingMode::Local
        );
        let missing_remote = EmbeddingConfig {
            mode: EmbeddingMode::Remote,
            remote: None,
        }
        .load_provider(|| panic!("local loader"), |_| panic!("remote loader"));
        assert!(matches!(missing_remote, Err(EmbedError::Unavailable)));
    }

    #[test]
    fn config_debug_excludes_the_address_and_model_text() {
        let config = RemoteConfig::new(
            "https://example.test/v1?token=synthetic".into(),
            "example-model".into(),
        );
        let debug = format!("{config:?}");
        assert!(!debug.contains("synthetic") && !debug.contains("example"));
    }
}
