//! Consent, activity ledger and purge for remote embeddings.
//!
//! Mail text goes to a remote embedding endpoint only while the account has
//! consented to that exact host and model. A new host or model needs a new
//! consent. Withdrawing consent stops the indexer before its next request and
//! cancels requests in flight. The ledger records what was sent as counts
//! only: never subjects, bodies, addresses, URLs or vectors.

use rusqlite::{OptionalExtension, params};

use crate::credentials::PasswordStore;
use crate::store::begin_immediate;
use crate::{AccountId, ApiKeyError, EmbeddingConfig, Error, Result, Store};

/// Ledger rows kept per account. Older rows are dropped as new runs end.
const KEEP_PER_ACCOUNT: i64 = 500;
const MAX_HOST_LEN: usize = 261;
const MAX_MODEL_LEN: usize = 512;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS embedding_remote_consent (
    account_id TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
    host TEXT NOT NULL CHECK (length(host) > 0),
    model TEXT NOT NULL CHECK (length(model) > 0),
    plain_http INTEGER NOT NULL CHECK (plain_http IN (0, 1)),
    granted_unix INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS embedding_remote_ledger (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    started_unix INTEGER NOT NULL,
    ended_unix INTEGER NOT NULL CHECK (ended_unix >= started_unix),
    host TEXT NOT NULL,
    messages INTEGER NOT NULL CHECK (messages >= 0),
    passages INTEGER NOT NULL CHECK (passages >= 0),
    bytes INTEGER NOT NULL CHECK (bytes >= 0),
    outcome TEXT NOT NULL CHECK (outcome IN ('completed', 'stopped', 'failed'))
);
CREATE INDEX IF NOT EXISTS embedding_remote_ledger_account
    ON embedding_remote_ledger(account_id, id DESC);
";

/// What an account agreed to: sending mail text to `host` (with any
/// non-default port, as the confirmation named it) for `model`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteConsent {
    pub host: String,
    pub model: String,
    /// The second confirmation for plain HTTP to a loopback or LAN address.
    pub plain_http: bool,
}

impl RemoteConsent {
    /// Whether this consent covers sending to `host` for `model`. Any other
    /// host or model, or plain HTTP without its own confirmation, does not.
    pub fn covers(&self, host: &str, model: &str, plain_http: bool) -> bool {
        self.host == host && self.model == model && (self.plain_http || !plain_http)
    }

    fn validate(&self) -> Result<()> {
        let host_ok = bare_host(&self.host);
        let model_ok = !self.model.trim().is_empty()
            && self.model.len() <= MAX_MODEL_LEN
            && !self.model.chars().any(char::is_control);
        if host_ok && model_ok {
            Ok(())
        } else {
            Err(Error::Invalid(
                "remote embedding consent needs a host name and a model name".into(),
            ))
        }
    }
}

/// How a run of remote indexing ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteRunOutcome {
    /// The run indexed what it found and went idle.
    Completed,
    /// Consent was withdrawn, the mode changed, or Fell closed the mailbox.
    Stopped,
    /// The endpoint failed and the remaining work stays pending.
    Failed,
}

impl RemoteRunOutcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        [Self::Completed, Self::Stopped, Self::Failed]
            .into_iter()
            .find(|outcome| outcome.as_str() == raw)
    }
}

/// One run of remote indexing for one account. Counts only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEmbeddingRun {
    pub started_unix: i64,
    pub ended_unix: i64,
    pub host: String,
    /// Messages whose passages were sent.
    pub messages: u64,
    /// Passages sent, including any sent again after a failure.
    pub passages: u64,
    /// UTF-8 bytes of passage text sent, before JSON encoding.
    pub bytes: u64,
    pub outcome: RemoteRunOutcome,
}

/// What [`Store::purge_remote_embeddings`] removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RemoteEmbeddingPurge {
    pub consent: bool,
    pub indexes: usize,
}

/// A host name or address with an optional port: no scheme, path, query,
/// fragment or user information.
fn bare_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= MAX_HOST_LEN
        && host
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'/' | b'?' | b'#' | b'@'))
}

fn count(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

impl Store {
    /// Record the account's consent to send mail text to this host and model.
    /// It replaces any earlier consent, so the indexer stops using an older
    /// host or model at its next check.
    pub fn grant_remote_embedding_consent(
        &self,
        account: &AccountId,
        consent: &RemoteConsent,
        granted_unix: i64,
    ) -> Result<()> {
        consent.validate()?;
        let tx = begin_immediate(&self.conn)?;
        crate::agent::require_account(&tx, account)?;
        tx.execute(
            "INSERT INTO embedding_remote_consent
                 (account_id, host, model, plain_http, granted_unix)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (account_id) DO UPDATE SET
                 host = excluded.host, model = excluded.model,
                 plain_http = excluded.plain_http, granted_unix = excluded.granted_unix",
            params![
                account.as_str(),
                consent.host,
                consent.model,
                consent.plain_http,
                granted_unix
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The account's current consent, if any. Without one, nothing is sent.
    pub fn remote_embedding_consent(&self, account: &AccountId) -> Result<Option<RemoteConsent>> {
        remote_consent(&self.conn, account)
    }

    /// Stop remote indexing for the account: switching to off or local, or
    /// turning remote off. The indexer cancels requests in flight. Returns
    /// whether a consent was removed.
    pub fn withdraw_remote_embedding_consent(&self, account: &AccountId) -> Result<bool> {
        Ok(self.conn.execute(
            "DELETE FROM embedding_remote_consent WHERE account_id = ?1",
            [account.as_str()],
        )? > 0)
    }

    /// Note one run of remote indexing in the account's ledger.
    pub fn record_remote_embedding_run(
        &self,
        account: &AccountId,
        run: &RemoteEmbeddingRun,
    ) -> Result<()> {
        let tx = begin_immediate(&self.conn)?;
        insert_run(&tx, account, run)?;
        self.seal_private_files()?;
        tx.commit()?;
        Ok(())
    }

    /// The account's remote indexing runs, newest first.
    pub fn remote_embedding_ledger(
        &self,
        account: &AccountId,
        limit: usize,
    ) -> Result<Vec<RemoteEmbeddingRun>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT started_unix, ended_unix, host, messages, passages, bytes, outcome
             FROM embedding_remote_ledger WHERE account_id = ?1
             ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(
            params![account.as_str(), i64::try_from(limit).unwrap_or(i64::MAX)],
            |row| {
                Ok((
                    RemoteEmbeddingRun {
                        started_unix: row.get(0)?,
                        ended_unix: row.get(1)?,
                        host: row.get(2)?,
                        messages: row.get::<_, i64>(3)?.max(0) as u64,
                        passages: row.get::<_, i64>(4)?.max(0) as u64,
                        bytes: row.get::<_, i64>(5)?.max(0) as u64,
                        outcome: RemoteRunOutcome::Completed,
                    },
                    row.get::<_, String>(6)?,
                ))
            },
        )?;
        let mut runs = Vec::new();
        for row in rows {
            let (mut run, outcome) = row?;
            let Some(outcome) = RemoteRunOutcome::parse(&outcome) else {
                continue;
            };
            run.outcome = outcome;
            runs.push(run);
        }
        Ok(runs)
    }

    /// "Delete remote index and key": withdraw consent, delete every remote
    /// index of the account with its passages, then drop the endpoint from
    /// `config` and delete its keyring entry.
    ///
    /// Consent and indexes go first, so a locked keyring cannot keep mail
    /// flowing. If the keyring cannot delete the entry, the error is
    /// returned, `config` is left as it was, and calling this again finishes
    /// the job. The ledger stays; [`Store::purge_ai_data`] deletes it.
    pub fn purge_remote_embeddings(
        &self,
        account: &AccountId,
        config: &mut EmbeddingConfig,
        keyring: &dyn PasswordStore,
    ) -> std::result::Result<RemoteEmbeddingPurge, RemotePurgeError> {
        let tx = begin_immediate(&self.conn).map_err(Error::from)?;
        let consent = tx
            .execute(
                "DELETE FROM embedding_remote_consent WHERE account_id = ?1",
                [account.as_str()],
            )
            .map_err(Error::from)?
            > 0;
        // Deleting a remote build target would drop the selection row with
        // it. Keep a local active key selected instead.
        tx.execute(
            "UPDATE embedding_index_selection SET target_id = active_id
             WHERE account_id = ?1
               AND target_id IN (SELECT id FROM embedding_index_keys WHERE provider_kind = 'remote')
               AND active_id IN (SELECT id FROM embedding_index_keys WHERE provider_kind = 'local')",
            [account.as_str()],
        )
        .map_err(Error::from)?;
        let indexes = tx
            .execute(
                "DELETE FROM embedding_index_keys
                 WHERE account_id = ?1 AND provider_kind = 'remote'",
                [account.as_str()],
            )
            .map_err(Error::from)?;
        tx.commit().map_err(Error::from)?;
        config.clear_remote(keyring)?;
        Ok(RemoteEmbeddingPurge { consent, indexes })
    }
}

/// [`Store::purge_remote_embeddings`] failed. Neither variant carries the key.
#[derive(Debug, thiserror::Error)]
pub enum RemotePurgeError {
    #[error(transparent)]
    Store(#[from] Error),
    #[error(transparent)]
    Key(#[from] ApiKeyError),
}

pub(crate) fn remote_consent(
    conn: &rusqlite::Connection,
    account: &AccountId,
) -> Result<Option<RemoteConsent>> {
    Ok(conn
        .prepare_cached(
            "SELECT host, model, plain_http FROM embedding_remote_consent WHERE account_id = ?1",
        )?
        .query_row([account.as_str()], |row| {
            Ok(RemoteConsent {
                host: row.get(0)?,
                model: row.get(1)?,
                plain_http: row.get(2)?,
            })
        })
        .optional()?)
}

/// Add a run inside the caller's write transaction. The host must be bare,
/// so no URL, path or credential can reach the ledger.
pub(crate) fn insert_run(
    tx: &rusqlite::Connection,
    account: &AccountId,
    run: &RemoteEmbeddingRun,
) -> Result<()> {
    if !bare_host(&run.host) {
        return Err(Error::Invalid(
            "remote embedding ledger rows take a host name, not a URL".into(),
        ));
    }
    crate::agent::require_account(tx, account)?;
    tx.execute(
        "INSERT INTO embedding_remote_ledger
             (account_id, started_unix, ended_unix, host, messages, passages, bytes, outcome)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            account.as_str(),
            run.started_unix,
            run.ended_unix.max(run.started_unix),
            run.host,
            count(run.messages),
            count(run.passages),
            count(run.bytes),
            run.outcome.as_str(),
        ],
    )?;
    tx.execute(
        "DELETE FROM embedding_remote_ledger WHERE account_id = ?1 AND id NOT IN (
             SELECT id FROM embedding_remote_ledger WHERE account_id = ?1
             ORDER BY id DESC LIMIT ?2
         )",
        params![account.as_str(), KEEP_PER_ACCOUNT],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;

    use super::*;
    use crate::credentials::KeyringError;
    use crate::{
        Account, ApiKey, ApiKeyRef, BackendKind, EmbeddingIndexKey, EmbeddingMode, ProviderId,
        ProviderKind, RemoteConfig,
    };

    const SYNTHETIC: &str = "sk-synthetic-remote-purge-41c2";

    #[derive(Default)]
    struct Memory {
        items: RefCell<HashMap<String, String>>,
        locked: Cell<bool>,
    }

    impl PasswordStore for Memory {
        fn read(&self, key: &str) -> std::result::Result<String, KeyringError> {
            self.items
                .borrow()
                .get(key)
                .cloned()
                .ok_or(KeyringError::Missing)
        }

        fn store(&self, key: &str, password: &str) -> std::result::Result<(), KeyringError> {
            self.items.borrow_mut().insert(key.into(), password.into());
            Ok(())
        }

        fn remove(&self, key: &str) -> std::result::Result<(), KeyringError> {
            if self.locked.get() {
                return Err(KeyringError::Locked);
            }
            self.items.borrow_mut().remove(key);
            Ok(())
        }
    }

    fn account(id: &str) -> AccountId {
        AccountId(id.into())
    }

    fn store_with(accounts: &[&str]) -> Store {
        let store = Store::open_in_memory().unwrap();
        for id in accounts {
            store
                .testing_seed_legacy_account(&Account {
                    id: account(id),
                    display_name: (*id).into(),
                    email: format!("{id}@example.test"),
                    backend_kind: BackendKind::Bridge,
                })
                .unwrap();
        }
        store
    }

    fn consent(host: &str, model: &str) -> RemoteConsent {
        RemoteConsent {
            host: host.into(),
            model: model.into(),
            plain_http: false,
        }
    }

    fn run(started: i64, outcome: RemoteRunOutcome) -> RemoteEmbeddingRun {
        RemoteEmbeddingRun {
            started_unix: started,
            ended_unix: started + 5,
            host: "embed.example.test".into(),
            messages: 3,
            passages: 4,
            bytes: 1200,
            outcome,
        }
    }

    #[test]
    fn consent_covers_only_its_host_model_and_transport() {
        let given = consent("embed.example.test", "text-embed-3");
        assert!(given.covers("embed.example.test", "text-embed-3", false));
        assert!(!given.covers("other.example.test", "text-embed-3", false));
        assert!(!given.covers("embed.example.test:8443", "text-embed-3", false));
        assert!(!given.covers("embed.example.test", "text-embed-4", false));
        assert!(!given.covers("embed.example.test", "text-embed-3", true));
        let lan = RemoteConsent {
            plain_http: true,
            ..consent("192.168.1.20:11434", "nomic")
        };
        assert!(lan.covers("192.168.1.20:11434", "nomic", true));
        assert!(lan.covers("192.168.1.20:11434", "nomic", false));
    }

    #[test]
    fn a_new_host_or_model_replaces_the_consent_and_withdrawal_removes_it() {
        let store = store_with(&["work", "home"]);
        let work = account("work");
        assert_eq!(store.remote_embedding_consent(&work).unwrap(), None);
        assert!(matches!(
            store.grant_remote_embedding_consent(&account("nobody"), &consent("a.test", "m"), 1),
            Err(Error::UnknownAccount(_))
        ));
        store
            .grant_remote_embedding_consent(&work, &consent("a.test", "m"), 1)
            .unwrap();
        store
            .grant_remote_embedding_consent(&work, &consent("b.test", "m"), 2)
            .unwrap();
        assert_eq!(
            store.remote_embedding_consent(&work).unwrap(),
            Some(consent("b.test", "m"))
        );
        assert_eq!(
            store.remote_embedding_consent(&account("home")).unwrap(),
            None
        );
        assert!(store.withdraw_remote_embedding_consent(&work).unwrap());
        assert!(!store.withdraw_remote_embedding_consent(&work).unwrap());
        assert_eq!(store.remote_embedding_consent(&work).unwrap(), None);
    }

    #[test]
    fn consent_needs_a_bare_host_and_a_model() {
        let store = store_with(&["work"]);
        let work = account("work");
        for bad in [
            consent("", "m"),
            consent("a.test", " "),
            consent("https://a.test/v1", "m"),
            consent("user@a.test", "m"),
            consent("a .test", "m"),
            consent("a.test", "m\n"),
        ] {
            assert!(
                matches!(
                    store.grant_remote_embedding_consent(&work, &bad, 1),
                    Err(Error::Invalid(_))
                ),
                "{bad:?}"
            );
        }
        store
            .grant_remote_embedding_consent(&work, &consent("[::1]:8080", "nomic-embed"), 1)
            .unwrap();
    }

    #[test]
    fn the_ledger_holds_counts_newest_first_and_trims() {
        let store = store_with(&["work"]);
        let work = account("work");
        store
            .record_remote_embedding_run(&work, &run(10, RemoteRunOutcome::Completed))
            .unwrap();
        store
            .record_remote_embedding_run(&work, &run(20, RemoteRunOutcome::Stopped))
            .unwrap();
        for host in [
            "https://embed.example.test/v1",
            "user:secret@embed.example.test",
            "",
        ] {
            let mut bad = run(30, RemoteRunOutcome::Completed);
            bad.host = host.into();
            assert!(matches!(
                store.record_remote_embedding_run(&work, &bad),
                Err(Error::Invalid(_))
            ));
        }
        let ledger = store.remote_embedding_ledger(&work, 10).unwrap();
        assert_eq!(
            ledger,
            [
                run(20, RemoteRunOutcome::Stopped),
                run(10, RemoteRunOutcome::Completed)
            ]
        );
        let columns: Vec<String> = store
            .conn
            .prepare("SELECT name FROM pragma_table_info('embedding_remote_ledger')")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            columns,
            [
                "id",
                "account_id",
                "started_unix",
                "ended_unix",
                "host",
                "messages",
                "passages",
                "bytes",
                "outcome"
            ]
        );
        for started in 0..KEEP_PER_ACCOUNT {
            store
                .record_remote_embedding_run(&work, &run(100 + started, RemoteRunOutcome::Failed))
                .unwrap();
        }
        let ledger = store.remote_embedding_ledger(&work, usize::MAX).unwrap();
        assert_eq!(ledger.len() as i64, KEEP_PER_ACCOUNT);
        assert_eq!(ledger.last().unwrap().started_unix, 100);
        assert_eq!(
            store.purge_ai_data(&work).unwrap().remote_embedding_runs,
            500
        );
        assert!(store.remote_embedding_ledger(&work, 10).unwrap().is_empty());
    }

    fn key(account: &AccountId, kind: ProviderKind, model: &str) -> EmbeddingIndexKey {
        EmbeddingIndexKey {
            account: account.clone(),
            provider: ProviderId {
                kind,
                model: model.into(),
                dims: 2,
                revision: "r1".into(),
            },
        }
    }

    #[test]
    fn purge_removes_consent_remote_indexes_and_the_key() {
        let store = store_with(&["work", "home"]);
        let work = account("work");
        let home = account("home");
        let keyring = Memory::default();
        let reference = ApiKeyRef::keyring(&work, "remote-1");
        reference
            .store(&keyring, &ApiKey::new(SYNTHETIC.into()).unwrap())
            .unwrap();
        let mut remote = RemoteConfig::new("https://embed.example.test/v1".into(), "m".into());
        remote.api_key = Some(reference);
        let mut config = EmbeddingConfig {
            mode: EmbeddingMode::Remote,
            remote: Some(remote),
        };
        let local = key(&work, ProviderKind::Local, "minilm");
        for index in [
            &local,
            &key(&work, ProviderKind::Remote, "a"),
            &key(&work, ProviderKind::Remote, "b"),
            &key(&home, ProviderKind::Remote, "a"),
        ] {
            store.register_embedding_index(index).unwrap();
        }
        store
            .conn
            .execute(
                "INSERT INTO messages (
                     account_id, message_id, remote_id, thread_id, references_header,
                     from_email, subject, date_unix, snippet, body_text, folders
                 ) VALUES ('work', 'm1', 'm1', 't1', '', 'sender@example.test', 'Notes', 100,
                           '', 'private body', 'INBOX')",
                [],
            )
            .unwrap();
        for index in [&local, &key(&work, ProviderKind::Remote, "a")] {
            assert!(
                store
                    .replace_indexed_passages(
                        index,
                        &crate::MessageId::new("m1"),
                        crate::EmbeddingInput {
                            subject: "Notes",
                            body: "private body",
                            hash: "h",
                        },
                        &[vec![0.6, 0.8]],
                    )
                    .unwrap()
            );
        }
        store
            .grant_remote_embedding_consent(&work, &consent("embed.example.test", "m"), 1)
            .unwrap();
        store
            .record_remote_embedding_run(&work, &run(1, RemoteRunOutcome::Completed))
            .unwrap();

        // A locked keyring still stops sends and deletes the vectors.
        keyring.locked.set(true);
        let kept = config.clone();
        let error = store
            .purge_remote_embeddings(&work, &mut config, &keyring)
            .unwrap_err();
        assert!(matches!(error, RemotePurgeError::Key(_)));
        assert!(!format!("{error} {error:?}").contains(SYNTHETIC));
        assert_eq!(config, kept);
        assert_eq!(store.remote_embedding_consent(&work).unwrap(), None);
        assert_eq!(keyring.items.borrow().len(), 1);

        keyring.locked.set(false);
        let purged = store
            .purge_remote_embeddings(&work, &mut config, &keyring)
            .unwrap();
        assert_eq!(
            purged,
            RemoteEmbeddingPurge {
                consent: false,
                indexes: 0
            }
        );
        assert_eq!(config, EmbeddingConfig::default());
        assert!(keyring.items.borrow().is_empty());
        let remaining: Vec<(String, String)> = store
            .conn
            .prepare("SELECT account_id, provider_kind FROM embedding_index_keys ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            remaining,
            [
                ("work".to_owned(), "local".to_owned()),
                ("home".to_owned(), "remote".to_owned())
            ]
        );
        assert_eq!(store.remote_embedding_ledger(&work, 10).unwrap().len(), 1);
        // Only the local key's passage is left.
        let passages: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM embedding_index_passages", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(passages, 1);
        assert!(
            store
                .indexed_passages(&local, &crate::MessageId::new("m1"))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn purging_a_remote_build_keeps_the_local_search_key() {
        let store = store_with(&["work"]);
        let work = account("work");
        let local = key(&work, ProviderKind::Local, "minilm");
        let remote = key(&work, ProviderKind::Remote, "a");
        store
            .select_embedding_index(&work, Some(&local.provider), None)
            .unwrap();
        assert!(store.promote_embedding_index(&local).unwrap());
        store
            .select_embedding_index(&work, Some(&remote.provider), Some(&local.provider))
            .unwrap();
        let mut config = EmbeddingConfig::default();
        store
            .purge_remote_embeddings(&work, &mut config, &Memory::default())
            .unwrap();
        assert_eq!(
            store.active_embedding_index(&work).unwrap(),
            Some(local.clone())
        );
        let status = store.embedding_index_status(&work).unwrap().unwrap();
        assert_eq!(status.active_key, Some(local));
        assert_eq!(status.building_key, None);
    }

    #[test]
    fn the_first_purge_reports_what_it_removed() {
        let store = store_with(&["work"]);
        let work = account("work");
        store
            .register_embedding_index(&key(&work, ProviderKind::Remote, "a"))
            .unwrap();
        store
            .grant_remote_embedding_consent(&work, &consent("a.test", "a"), 1)
            .unwrap();
        let mut config = EmbeddingConfig::default();
        assert_eq!(
            store
                .purge_remote_embeddings(&work, &mut config, &Memory::default())
                .unwrap(),
            RemoteEmbeddingPurge {
                consent: true,
                indexes: 1
            }
        );
    }
}
