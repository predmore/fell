//! [`RemoteSource`]: the [`RemoteEmbeddingSource`] that lets the background
//! indexer reach a user-chosen endpoint, and only one the account agreed to.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use fell_core::credentials::PasswordStore;
use fell_core::{
    AccountId, EmbedError, OpenedRemote, RemoteConfig, RemoteConsent, RemoteEmbeddingSource,
};

use crate::{Endpoint, HttpTransport, PlainHttp, RemoteError, RemoteOptions, RemoteProvider};

/// A keyring that worker threads can share.
pub type SharedKeyring = Arc<dyn PasswordStore + Send + Sync>;

type Options = dyn Fn(PlainHttp) -> RemoteOptions + Send + Sync;

/// Remote endpoints per account, opened through one transport.
///
/// The settings layer calls [`RemoteSource::set_config`] while an account's
/// mode is remote and clears it otherwise. Opening checks the endpoint's
/// host, model and plain HTTP use against the account's consent before it
/// reads the key or sends anything.
pub struct RemoteSource {
    configs: Mutex<HashMap<AccountId, RemoteConfig>>,
    keyring: SharedKeyring,
    transport: Arc<dyn HttpTransport>,
    options: Box<Options>,
}

impl RemoteSource {
    pub fn new(keyring: SharedKeyring, transport: Arc<dyn HttpTransport>) -> Self {
        Self::with_options(keyring, transport, RemoteOptions::new)
    }

    /// As [`RemoteSource::new`], building each provider's options from the
    /// plain HTTP choice the consent allows.
    pub fn with_options(
        keyring: SharedKeyring,
        transport: Arc<dyn HttpTransport>,
        options: impl Fn(PlainHttp) -> RemoteOptions + Send + Sync + 'static,
    ) -> Self {
        Self {
            configs: Mutex::default(),
            keyring,
            transport,
            options: Box::new(options),
        }
    }

    /// Use `config` for `account` while its mode is remote, or stop with `None`.
    pub fn set_config(&self, account: &AccountId, config: Option<RemoteConfig>) {
        let mut configs = self.configs.lock().unwrap_or_else(|p| p.into_inner());
        match config {
            Some(config) => configs.insert(account.clone(), config),
            None => configs.remove(account),
        };
    }
}

/// Whether `consent` covers `config`, judged only from the configuration.
/// Returns the endpoint when it does.
pub fn consented_endpoint(config: &RemoteConfig, consent: &RemoteConsent) -> Option<Endpoint> {
    let plain_http = if consent.plain_http {
        PlainHttp::Confirmed
    } else {
        PlainHttp::Refuse
    };
    let endpoint = Endpoint::parse(&config.base_url, plain_http).ok()?;
    consent
        .covers(
            &endpoint.host(),
            config.model.trim(),
            endpoint.is_plain_http(),
        )
        .then_some(endpoint)
}

impl RemoteEmbeddingSource for RemoteSource {
    fn remote_config(&self, account: &AccountId) -> Option<RemoteConfig> {
        self.configs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(account)
            .cloned()
    }

    fn open(
        &self,
        _account: &AccountId,
        config: &RemoteConfig,
        consent: &RemoteConsent,
        cancel: &AtomicBool,
    ) -> Result<OpenedRemote, EmbedError> {
        // Nothing is read or sent for an endpoint the account did not agree to.
        let endpoint = consented_endpoint(config, consent).ok_or(EmbedError::Unavailable)?;
        let key = config
            .api_key
            .as_ref()
            .map(|reference| reference.resolve(self.keyring.as_ref()))
            .transpose()
            .map_err(|_| EmbedError::Fatal { status: None })?;
        if cancel.load(Ordering::Relaxed) {
            return Err(EmbedError::Retryable { retry_after: None });
        }
        let plain_http = if endpoint.is_plain_http() {
            PlainHttp::Confirmed
        } else {
            PlainHttp::Refuse
        };
        let provider = RemoteProvider::open_until(
            config,
            key,
            Arc::clone(&self.transport),
            (self.options)(plain_http),
            cancel,
        )
        .map_err(|error| match error {
            RemoteError::Request { error, .. } => error,
            _ => EmbedError::Unavailable,
        })?;
        Ok(OpenedRemote {
            host: provider.host(),
            plain_http: endpoint.is_plain_http(),
            provider: Arc::new(provider),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use fell_core::credentials::KeyringError;
    use fell_core::{ApiKey, ApiKeyRef};

    use super::*;
    use crate::test_support::{ScriptedTransport, embeddings};

    const KEY: &str = "sk-synthetic-source-0d4e";

    #[derive(Default)]
    struct Keyring(Mutex<HashMap<String, String>>);

    impl PasswordStore for Keyring {
        fn read(&self, key: &str) -> Result<String, KeyringError> {
            self.0
                .lock()
                .unwrap()
                .get(key)
                .cloned()
                .ok_or(KeyringError::Missing)
        }

        fn store(&self, key: &str, password: &str) -> Result<(), KeyringError> {
            self.0.lock().unwrap().insert(key.into(), password.into());
            Ok(())
        }

        fn remove(&self, key: &str) -> Result<(), KeyringError> {
            self.0.lock().unwrap().remove(key);
            Ok(())
        }
    }

    fn account() -> AccountId {
        AccountId("work".into())
    }

    fn consent(host: &str, model: &str, plain_http: bool) -> RemoteConsent {
        RemoteConsent {
            host: host.into(),
            model: model.into(),
            plain_http,
        }
    }

    fn source(transport: &Arc<ScriptedTransport>) -> (RemoteSource, RemoteConfig) {
        let keyring = Arc::new(Keyring::default());
        let reference = ApiKeyRef::keyring(&account(), "remote-1");
        reference
            .store(keyring.as_ref(), &ApiKey::new(KEY.into()).unwrap())
            .unwrap();
        let mut config = RemoteConfig::new("https://embed.example.test/v1".into(), " m ".into());
        config.api_key = Some(reference);
        let transport: Arc<dyn HttpTransport> = transport.clone();
        (RemoteSource::new(keyring, transport), config)
    }

    #[test]
    fn an_endpoint_outside_the_consent_is_refused_before_any_request() {
        let transport = Arc::new(ScriptedTransport::new([embeddings(&[vec![1.0, 0.0]])]));
        let (source, config) = source(&transport);
        let mut lan = RemoteConfig::new("http://192.168.1.20:11434/v1".into(), "m".into());
        lan.dimensions = Some(2);
        for (config, consent) in [
            (&config, consent("other.example.test", "m", false)),
            (&config, consent("embed.example.test", "other", false)),
            (&config, consent("embed.example.test:443", "m", false)),
            // Plain HTTP to a LAN address needs its own confirmation.
            (&lan, consent("192.168.1.20:11434", "m", false)),
        ] {
            let opened = source.open(&account(), config, &consent, &AtomicBool::new(false));
            assert!(
                matches!(opened, Err(EmbedError::Unavailable)),
                "{consent:?}"
            );
        }
        assert!(transport.requests().is_empty());
    }

    #[test]
    fn a_covered_endpoint_opens_with_its_key_and_host() {
        let transport = Arc::new(ScriptedTransport::new([embeddings(&[vec![1.0, 0.0]])]));
        let (source, config) = source(&transport);
        let opened = source
            .open(
                &account(),
                &config,
                &consent("embed.example.test", "m", false),
                &AtomicBool::new(false),
            )
            .unwrap();
        assert_eq!(opened.host, "embed.example.test");
        assert!(!opened.plain_http);
        assert_eq!(opened.provider.identity().dims, 2);
        let requests = transport.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].bearer.as_deref(), Some(KEY));
        assert_eq!(requests[0].body["input"][0], crate::PROBE_TEXT);
    }

    #[test]
    fn a_cancelled_batch_sends_nothing_more() {
        let transport = Arc::new(ScriptedTransport::new([embeddings(&[vec![1.0, 0.0]])]));
        let (source, mut config) = source(&transport);
        config.dimensions = Some(2);
        let opened = source
            .open(
                &account(),
                &config,
                &consent("embed.example.test", "m", false),
                &AtomicBool::new(false),
            )
            .unwrap();
        // A probe that is cancelled before it starts sends nothing either.
        let mut probing = config.clone();
        probing.dimensions = None;
        assert!(matches!(
            source.open(
                &account(),
                &probing,
                &consent("embed.example.test", "m", false),
                &AtomicBool::new(true),
            ),
            Err(EmbedError::Retryable { .. })
        ));
        let cancelled = opened.provider.embed_batch_until(
            &[fell_core::Passage { text: "mail" }],
            &AtomicBool::new(true),
        );
        assert!(matches!(cancelled, Err(EmbedError::Retryable { .. })));
        // A batch over the request limit is cut into chunks; a cancel
        // before they run is the same clean stop.
        let texts: Vec<fell_core::Passage<'_>> = (0..40)
            .map(|_| fell_core::Passage { text: "mail" })
            .collect();
        let mut small = config.clone();
        small.max_batch = 8;
        let chunked = source
            .open(
                &account(),
                &small,
                &consent("embed.example.test", "m", false),
                &AtomicBool::new(false),
            )
            .unwrap();
        assert!(matches!(
            chunked
                .provider
                .embed_batch_until(&texts, &AtomicBool::new(true)),
            Err(EmbedError::Retryable { .. })
        ));
        assert!(transport.requests().is_empty());
        let lan = consent("192.168.1.20:11434", "m", true);
        let mut plain = RemoteConfig::new("http://192.168.1.20:11434/v1".into(), "m".into());
        plain.dimensions = Some(2);
        assert!(consented_endpoint(&plain, &lan).is_some());
        source.set_config(&account(), Some(plain.clone()));
        assert_eq!(source.remote_config(&account()), Some(plain));
        source.set_config(&account(), None);
        assert_eq!(source.remote_config(&account()), None);
    }
}
