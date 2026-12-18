//! The API key for a remote embedding endpoint.
//!
//! This is the one model key Fell holds. A [`crate::RemoteConfig`] stores only
//! an [`ApiKeyRef`]: the name of a desktop keyring entry or of an environment
//! variable. The key itself lives in the keyring and is read on a worker
//! thread when the remote provider opens. [`ApiKey`] has no `Debug` or
//! `Display`, and no error in this module carries the key or the variable's
//! value.

use sha2::{Digest, Sha256};

use crate::AccountId;
use crate::credentials::{KeyringError, PasswordStore};

/// Prefix of keyring entry names for embedding keys. Mail password entries
/// are bare SHA-256 hex, so the two never share a name.
pub(crate) const KEYRING_PREFIX: &str = "embedding-api-key:";

/// Where to find the key for one remote embedding configuration.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ApiKeyRef {
    /// A desktop keyring entry. Build it with [`ApiKeyRef::keyring`].
    Keyring(KeyringEntry),
    /// An environment variable read when the provider opens. Only the name is
    /// stored. Fell does not pass it to agent harnesses.
    Env(EnvVarName),
}

/// An opaque keyring entry name scoped to an account and configuration.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyringEntry(String);

impl KeyringEntry {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A validated environment variable name: ASCII letters, digits and `_`,
/// not starting with a digit.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EnvVarName(String);

impl EnvVarName {
    pub fn new(name: &str) -> Result<Self, ApiKeyError> {
        let mut chars = name.chars();
        let valid = chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
            && name.len() <= 128;
        if valid {
            Ok(Self(name.to_owned()))
        } else {
            Err(ApiKeyError::InvalidName)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl ApiKeyRef {
    /// The keyring entry for `config_id`, an identifier the settings store
    /// assigns to one remote configuration of `account`. A new configuration
    /// id gets a new entry.
    pub fn keyring(account: &AccountId, config_id: &str) -> Self {
        let mut hash = Sha256::new();
        for field in [account.as_str(), config_id] {
            hash.update((field.len() as u64).to_be_bytes());
            hash.update(field);
        }
        Self::Keyring(KeyringEntry(format!(
            "{KEYRING_PREFIX}{:x}",
            hash.finalize()
        )))
    }

    pub fn env(name: &str) -> Result<Self, ApiKeyError> {
        EnvVarName::new(name).map(Self::Env)
    }

    /// Read the key. Blocks on the keyring, so call it on a worker thread.
    /// A locked or unavailable keyring is an error, never a fallback.
    pub fn resolve(&self, store: &dyn PasswordStore) -> Result<ApiKey, ApiKeyError> {
        let key = match self {
            Self::Keyring(entry) => store.read(entry.as_str())?,
            Self::Env(name) => std::env::var(name.as_str()).map_err(|error| match error {
                std::env::VarError::NotPresent => ApiKeyError::EnvMissing,
                std::env::VarError::NotUnicode(_) => ApiKeyError::Invalid,
            })?,
        };
        ApiKey::new(key)
    }

    /// Save or replace the key. Environment references cannot be written.
    pub fn store(&self, store: &dyn PasswordStore, key: &ApiKey) -> Result<(), ApiKeyError> {
        match self {
            Self::Keyring(entry) => Ok(store.store(entry.as_str(), key.expose())?),
            Self::Env(_) => Err(ApiKeyError::ReadOnly),
        }
    }

    /// Delete the keyring entry when the configuration is cleared or purged.
    /// A missing entry counts as removed. Environment references only drop
    /// the name, which the caller does by discarding the reference.
    pub fn remove(&self, store: &dyn PasswordStore) -> Result<(), ApiKeyError> {
        match self {
            Self::Keyring(entry) => match store.remove(entry.as_str()) {
                Ok(()) | Err(KeyringError::Missing) => Ok(()),
                Err(error) => Err(error.into()),
            },
            Self::Env(_) => Ok(()),
        }
    }
}

/// A bearer key for a remote embedding endpoint. It has no `Debug`,
/// `Display`, `Clone` or serialization, so it reaches only the request header.
pub struct ApiKey(String);

impl ApiKey {
    /// Accept a nonempty key of visible ASCII, at most 4 KiB. Anything else
    /// could not travel in an HTTP header unchanged.
    pub fn new(key: String) -> Result<Self, ApiKeyError> {
        let key = key.trim();
        if key.is_empty() || key.len() > 4096 || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(ApiKeyError::Invalid);
        }
        Ok(Self(key.to_owned()))
    }

    /// The key text, for the `Authorization` header only.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

/// Failures that are safe to show and log. None carries the key, the keyring
/// entry name, or the environment variable's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ApiKeyError {
    #[error("{}", keyring_message(*.0))]
    Keyring(#[from] KeyringError),
    #[error("the embedding API key variable is not set in Fell's environment")]
    EnvMissing,
    #[error("the embedding API key is empty, too long, or has spaces or control characters")]
    Invalid,
    #[error("the embedding API key variable name is not valid")]
    InvalidName,
    #[error("an embedding API key read from the environment cannot be saved")]
    ReadOnly,
}

fn keyring_message(error: KeyringError) -> &'static str {
    match error {
        KeyringError::Missing => "no embedding API key is saved in the desktop keyring",
        KeyringError::Locked => {
            "the desktop keyring is locked; unlock it to use the embedding API key"
        }
        KeyringError::Unavailable { timed_out: true } => {
            "the desktop Secret Service did not respond in time"
        }
        KeyringError::Unavailable { timed_out: false } => {
            "the desktop Secret Service is unavailable"
        }
        KeyringError::Invalid => "the saved embedding API key is empty or is not valid UTF-8",
        KeyringError::Ambiguous => {
            "the desktop keyring has more than one entry for this embedding API key"
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;

    use super::*;

    const SYNTHETIC: &str = "sk-synthetic-7f3a9c";

    #[derive(Default)]
    struct Memory {
        items: RefCell<HashMap<String, String>>,
        locked: Cell<bool>,
    }

    impl PasswordStore for Memory {
        fn read(&self, key: &str) -> Result<String, KeyringError> {
            if self.locked.get() {
                return Err(KeyringError::Locked);
            }
            self.items
                .borrow()
                .get(key)
                .cloned()
                .ok_or(KeyringError::Missing)
        }

        fn store(&self, key: &str, password: &str) -> Result<(), KeyringError> {
            if self.locked.get() {
                return Err(KeyringError::Locked);
            }
            self.items.borrow_mut().insert(key.into(), password.into());
            Ok(())
        }

        fn remove(&self, key: &str) -> Result<(), KeyringError> {
            if self.locked.get() {
                return Err(KeyringError::Locked);
            }
            self.items.borrow_mut().remove(key);
            Ok(())
        }
    }

    fn key(text: &str) -> ApiKey {
        ApiKey::new(text.into()).unwrap()
    }

    #[test]
    fn keyring_store_replace_read_and_remove() {
        let store = Memory::default();
        let account = AccountId("work".into());
        let reference = ApiKeyRef::keyring(&account, "remote-1");
        assert!(matches!(
            reference.resolve(&store),
            Err(ApiKeyError::Keyring(KeyringError::Missing))
        ));
        reference.store(&store, &key("first")).unwrap();
        reference.store(&store, &key(SYNTHETIC)).unwrap();
        assert_eq!(reference.resolve(&store).unwrap().expose(), SYNTHETIC);
        assert_eq!(store.items.borrow().len(), 1);
        reference.remove(&store).unwrap();
        assert!(store.items.borrow().is_empty());
        reference.remove(&store).unwrap();
    }

    #[test]
    fn entries_are_scoped_to_account_and_config_and_never_a_mail_password_name() {
        let a = ApiKeyRef::keyring(&AccountId("a".into()), "1");
        let b = ApiKeyRef::keyring(&AccountId("b".into()), "1");
        let c = ApiKeyRef::keyring(&AccountId("a".into()), "2");
        let shifted = ApiKeyRef::keyring(&AccountId("a1".into()), "");
        assert!(a != b && a != c && a != shifted);
        let ApiKeyRef::Keyring(entry) = a else {
            unreachable!()
        };
        let hash = entry.as_str().strip_prefix(KEYRING_PREFIX).unwrap();
        assert!(hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn a_locked_keyring_is_a_recoverable_error_not_a_fallback() {
        let store = Memory::default();
        let reference = ApiKeyRef::keyring(&AccountId("work".into()), "remote-1");
        reference.store(&store, &key(SYNTHETIC)).unwrap();
        store.locked.set(true);
        let error = reference.resolve(&store).err().unwrap();
        assert_eq!(error, ApiKeyError::Keyring(KeyringError::Locked));
        assert_eq!(
            reference.remove(&store),
            Err(ApiKeyError::Keyring(KeyringError::Locked))
        );
        store.locked.set(false);
        assert_eq!(reference.resolve(&store).unwrap().expose(), SYNTHETIC);
    }

    #[test]
    fn env_references_store_only_the_name() {
        let store = Memory::default();
        assert_eq!(ApiKeyRef::env("1BAD"), Err(ApiKeyError::InvalidName));
        assert_eq!(ApiKeyRef::env("A-B"), Err(ApiKeyError::InvalidName));
        assert_eq!(ApiKeyRef::env(""), Err(ApiKeyError::InvalidName));
        let reference = ApiKeyRef::env("FELL_TEST_EMBEDDING_KEY_UNSET_9d1").unwrap();
        assert!(matches!(
            reference.resolve(&store),
            Err(ApiKeyError::EnvMissing)
        ));
        assert_eq!(
            reference.store(&store, &key(SYNTHETIC)),
            Err(ApiKeyError::ReadOnly)
        );
        reference.remove(&store).unwrap();
        assert!(store.items.borrow().is_empty());
    }

    #[test]
    fn clearing_the_remote_config_deletes_its_key() {
        let store = Memory::default();
        let reference = ApiKeyRef::keyring(&AccountId("work".into()), "remote-1");
        reference.store(&store, &key(SYNTHETIC)).unwrap();
        let mut remote = crate::RemoteConfig::new("https://example.test/v1".into(), "m".into());
        remote.api_key = Some(reference);
        let mut config = crate::EmbeddingConfig {
            mode: crate::EmbeddingMode::Remote,
            remote: Some(remote),
        };
        let kept = config.clone();
        store.locked.set(true);
        assert!(config.clear_remote(&store).is_err());
        assert_eq!(config, kept);
        store.locked.set(false);
        config.clear_remote(&store).unwrap();
        assert_eq!(config, crate::EmbeddingConfig::default());
        assert!(store.items.borrow().is_empty());
    }

    #[test]
    fn keys_must_fit_an_authorization_header() {
        assert_eq!(key("  padded\n").expose(), "padded");
        for bad in ["", "   ", "two words", "line\r\nX-Injected: 1", "caf\u{e9}"] {
            assert_eq!(ApiKey::new(bad.into()).err(), Some(ApiKeyError::Invalid));
        }
        assert!(ApiKey::new("k".repeat(4097)).is_err());
    }

    #[test]
    fn debug_and_errors_never_show_the_key() {
        let store = Memory::default();
        let reference = ApiKeyRef::keyring(&AccountId("work".into()), "remote-1");
        reference.store(&store, &key(SYNTHETIC)).unwrap();
        let mut config = crate::RemoteConfig::new("https://example.test/v1".into(), "m".into());
        config.api_key = Some(reference.clone());
        let mut text = format!("{config:?} {reference:?}");
        store.locked.set(true);
        for error in [
            reference.resolve(&store).err().unwrap(),
            ApiKey::new(format!("{SYNTHETIC} x")).err().unwrap(),
        ] {
            text.push_str(&format!("{error} {error:?}"));
        }
        assert!(!text.contains(SYNTHETIC), "{text}");
    }
}
