//! Durable passage vectors for one account and provider identity.

use rusqlite::{Connection, OptionalExtension, params};

use super::{Store, begin_immediate, immediate_transaction};
use crate::embed::{decode_vector, encode_vector};
use crate::{AccountId, Error, MessageId, ProviderId, ProviderKind, Result};

mod legacy;
mod retirement;
mod selection;
mod status;
pub use legacy::LegacyEmbeddingImport;
pub(super) use retirement::SCHEMA as RETIREMENT_SCHEMA;
pub(crate) use retirement::{purge_retired_embedding_page, queue_retired_indexes};
pub(super) use selection::SCHEMA as SELECTION_SCHEMA;
pub(crate) use selection::{
    PROMOTION_WINDOW, SearchSelection, active_key_on, ensure_search_log, key_by_id_on, key_id_on,
    search_selection, select_on, target_key_on,
};
pub(super) use status::ensure_progress;
pub(crate) use status::set_build_problem;
pub use status::{EmbeddingIndexProblem, EmbeddingIndexState, EmbeddingIndexStatus};

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS embedding_index_keys (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    provider_kind TEXT NOT NULL CHECK (provider_kind IN ('local', 'remote')),
    model TEXT NOT NULL,
    dims INTEGER NOT NULL CHECK (dims > 0),
    revision TEXT NOT NULL,
    UNIQUE (account_id, provider_kind, model, dims, revision),
    UNIQUE (id, account_id),
    UNIQUE (id, dims)
);

CREATE TABLE IF NOT EXISTS embedding_index_messages (
    index_id INTEGER NOT NULL,
    account_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    input_hash TEXT NOT NULL,
    PRIMARY KEY (index_id, message_id),
    FOREIGN KEY (index_id, account_id) REFERENCES embedding_index_keys(id, account_id)
        ON DELETE CASCADE,
    FOREIGN KEY (account_id, message_id) REFERENCES messages(account_id, message_id)
        ON DELETE CASCADE
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS idx_embedding_index_message
    ON embedding_index_messages(account_id, message_id);

CREATE TABLE IF NOT EXISTS embedding_legacy_import (
    index_id INTEGER PRIMARY KEY REFERENCES embedding_index_keys(id) ON DELETE CASCADE,
    before_date INTEGER,
    before_rowid INTEGER,
    CHECK ((before_date IS NULL) = (before_rowid IS NULL))
);

CREATE TABLE IF NOT EXISTS embedding_index_passages (
    index_id INTEGER NOT NULL,
    message_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL CHECK (ordinal >= 0),
    dims INTEGER NOT NULL,
    vector BLOB NOT NULL CHECK (length(vector) = dims * 4),
    PRIMARY KEY (index_id, message_id, ordinal),
    FOREIGN KEY (index_id, message_id) REFERENCES embedding_index_messages(index_id, message_id)
        ON DELETE CASCADE,
    FOREIGN KEY (index_id, dims) REFERENCES embedding_index_keys(id, dims)
) WITHOUT ROWID;

CREATE TRIGGER IF NOT EXISTS embedding_index_source_changed
AFTER UPDATE OF subject, body_text, snippet ON messages
WHEN old.subject IS NOT new.subject
    OR COALESCE(old.body_text, old.snippet) IS NOT COALESCE(new.body_text, new.snippet)
BEGIN
    DELETE FROM embedding_index_messages
    WHERE account_id = old.account_id AND message_id = old.message_id;
END;
"#;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EmbeddingIndexKey {
    pub account: AccountId,
    pub provider: ProviderId,
}

impl EmbeddingIndexKey {
    fn provider_kind(&self) -> &'static str {
        match self.provider.kind {
            ProviderKind::Local => "local",
            ProviderKind::Remote => "remote",
        }
    }

    fn dims(&self) -> Result<i64> {
        i64::try_from(self.provider.dims)
            .ok()
            .filter(|&dims| dims > 0 && dims <= i64::MAX / 4)
            .ok_or_else(|| Error::Invalid("invalid embedding index dimensions".into()))
    }
}

/// The stored fields used to prepare a message's passages, and the hash of
/// the prepared input. A writer compares the fields before saving vectors.
pub struct EmbeddingInput<'a> {
    pub subject: &'a str,
    pub body: &'a str,
    pub hash: &'a str,
}

/// The material already indexed for one message and key. An empty vector
/// list records a completed message with no embeddable passages.
pub struct IndexedPassages {
    pub input_hash: String,
    pub vectors: Vec<Vec<f32>>,
}

impl Store {
    /// Prepare durable storage for this key. A worker can reuse the same key
    /// after restart, with the passages already written under it.
    pub fn register_embedding_index(&self, key: &EmbeddingIndexKey) -> Result<()> {
        register_index(&self.conn, key)
    }

    /// Remove one key and its passages. Purging the build target also clears
    /// the search selection for the account.
    pub fn purge_embedding_index(&self, key: &EmbeddingIndexKey) -> Result<()> {
        self.conn.execute(
            "DELETE FROM embedding_index_keys WHERE account_id = ?1 AND provider_kind = ?2
             AND model = ?3 AND dims = ?4 AND revision = ?5",
            params![
                key.account.as_str(),
                key.provider_kind(),
                key.provider.model,
                key.dims()?,
                key.provider.revision
            ],
        )?;
        Ok(())
    }

    /// Replace one message's passages atomically. Returns false if the
    /// key was purged or the message changed while vectors were being computed.
    pub fn replace_indexed_passages(
        &self,
        key: &EmbeddingIndexKey,
        message: &MessageId,
        input: EmbeddingInput<'_>,
        vectors: &[Vec<f32>],
    ) -> Result<bool> {
        let dims = key.dims()?;
        let blobs = vectors
            .iter()
            .map(|vector| {
                if vector.len() != key.provider.dims || vector.iter().any(|v| !v.is_finite()) {
                    return Err(Error::Invalid("invalid embedding passage vector".into()));
                }
                Ok(encode_vector(vector))
            })
            .collect::<Result<Vec<_>>>()?;
        let tx = immediate_transaction(&self.conn)?;
        let index_id: Option<i64> = tx
            .query_row(
                "SELECT k.id FROM embedding_index_keys k
             JOIN messages m ON m.account_id = k.account_id
             WHERE k.account_id = ?1 AND k.provider_kind = ?2 AND k.model = ?3
               AND k.dims = ?4 AND k.revision = ?5 AND m.message_id = ?6
               AND m.subject = ?7 AND COALESCE(m.body_text, m.snippet) = ?8",
                params![
                    key.account.as_str(),
                    key.provider_kind(),
                    key.provider.model,
                    dims,
                    key.provider.revision,
                    message.as_str(),
                    input.subject,
                    input.body
                ],
                |row| row.get(0),
            )
            .optional()?;
        let Some(index_id) = index_id else {
            return Ok(false);
        };
        tx.execute(
            "DELETE FROM embedding_index_messages WHERE index_id = ?1 AND message_id = ?2",
            params![index_id, message.as_str()],
        )?;
        tx.execute(
            "INSERT INTO embedding_index_messages (index_id, account_id, message_id, input_hash)
             VALUES (?1, ?2, ?3, ?4)",
            params![index_id, key.account.as_str(), message.as_str(), input.hash],
        )?;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO embedding_index_passages (index_id, message_id, ordinal, dims, vector)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for (ordinal, blob) in (0_i64..).zip(&blobs) {
                insert.execute(params![index_id, message.as_str(), ordinal, dims, blob])?;
            }
        }
        tx.commit()?;
        Ok(true)
    }

    /// Read a single message from exactly the requested vector space.
    pub fn indexed_passages(
        &self,
        key: &EmbeddingIndexKey,
        message: &MessageId,
    ) -> Result<Option<IndexedPassages>> {
        let dims = key.dims()?;
        let mut select = self.conn.prepare_cached(
            "SELECT m.input_hash, p.vector
             FROM embedding_index_keys k
             JOIN embedding_index_messages m ON m.index_id = k.id
             LEFT JOIN embedding_index_passages p
               ON p.index_id = m.index_id AND p.message_id = m.message_id
             WHERE k.account_id = ?1 AND k.provider_kind = ?2 AND k.model = ?3
               AND k.dims = ?4 AND k.revision = ?5 AND m.message_id = ?6
             ORDER BY p.ordinal",
        )?;
        let mut rows = select.query(params![
            key.account.as_str(),
            key.provider_kind(),
            key.provider.model,
            dims,
            key.provider.revision,
            message.as_str(),
        ])?;
        let Some(first) = rows.next()? else {
            return Ok(None);
        };
        let input_hash = first.get(0)?;
        let mut vectors = Vec::new();
        let mut row = Some(first);
        while let Some(current) = row {
            if let Some(blob) = current.get::<_, Option<Vec<u8>>>(1)? {
                vectors.push(decode_vector(dims, &blob)?);
            }
            row = rows.next()?;
        }
        Ok(Some(IndexedPassages {
            input_hash,
            vectors,
        }))
    }
}

fn register_index(conn: &Connection, key: &EmbeddingIndexKey) -> Result<()> {
    conn.execute(
        "INSERT INTO embedding_index_keys (account_id, provider_kind, model, dims, revision)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (account_id, provider_kind, model, dims, revision) DO NOTHING",
        params![
            key.account.as_str(),
            key.provider_kind(),
            key.provider.model,
            key.dims()?,
            key.provider.revision
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use super::*;
    use crate::store::tests::msg;
    use crate::test_support::mailbox;

    fn key(account: &str, kind: ProviderKind, dims: usize) -> EmbeddingIndexKey {
        EmbeddingIndexKey {
            account: AccountId(account.into()),
            provider: ProviderId {
                kind,
                model: "test".into(),
                dims,
                revision: "1".into(),
            },
        }
    }

    fn seed(store: &Store, account_id: &AccountId) -> MessageId {
        let mut account = mailbox::account();
        account.id = account_id.clone();
        // Real mailbox files have one owner. Seed synthetic account rows
        // to exercise isolation even if data for two accounts is present.
        crate::store::upsert_account_on(&store.conn, &account).unwrap();
        let mut message = msg("m@x", None, None, "Invoice", "Due Friday");
        message.account_id = account_id.clone();
        store.upsert_message(&message).unwrap();
        message.headers.message_id
    }

    fn input() -> EmbeddingInput<'static> {
        EmbeddingInput {
            subject: "Invoice",
            body: "Due Friday",
            hash: "test-hash",
        }
    }

    #[test]
    fn progress_migrates_existing_keys_and_follows_source_changes_and_purges() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("progress.db");
        let store = Store::open_for_part_fetch(&path).unwrap();
        let target = key("a", ProviderKind::Local, 2);
        let id = seed(&store, &target.account);
        // Recreate the schema and writes from the previous release.
        store
            .conn
            .execute_batch(
                "DROP TRIGGER embedding_progress_register;
             DROP TRIGGER embedding_progress_purge;
             DROP TRIGGER embedding_progress_message_insert;
             DROP TRIGGER embedding_progress_message_delete;
             DROP TRIGGER embedding_progress_index_insert;
             DROP TRIGGER embedding_progress_index_delete;
             DROP TABLE embedding_index_progress;
             DROP TABLE embedding_mailbox_progress;",
            )
            .unwrap();
        store
            .select_embedding_index(&target.account, Some(&target.provider), None)
            .unwrap();
        assert!(
            store
                .replace_indexed_passages(&target, &id, input(), &[])
                .unwrap()
        );
        drop(store);

        let store = Store::open_existing_without_index(&path).unwrap();
        let status = || {
            store
                .embedding_index_status(&target.account)
                .unwrap()
                .unwrap()
        };
        assert_eq!((status().indexed, status().total), (1, 1));
        assert_eq!(status().state, EmbeddingIndexState::Building);
        assert!(store.promote_embedding_index(&target).unwrap());
        assert_eq!(status().state, EmbeddingIndexState::Ready);
        assert!(
            store
                .replace_indexed_passages(&target, &id, input(), &[vec![1.0, 0.0]])
                .unwrap()
        );
        assert_eq!((status().indexed, status().total), (1, 1));

        let mut edited = msg("m@x", None, None, "Invoice", "Changed body");
        edited.account_id = target.account.clone();
        store.upsert_message(&edited).unwrap();
        assert_eq!((status().indexed, status().total), (0, 1));
        assert_eq!(status().state, EmbeddingIndexState::Building);
        let edited_input = EmbeddingInput {
            body: "Changed body",
            ..input()
        };
        assert!(
            store
                .replace_indexed_passages(&target, &id, edited_input, &[])
                .unwrap()
        );
        store
            .conn
            .execute("DELETE FROM messages WHERE account_id = 'a'", [])
            .unwrap();
        assert_eq!((status().indexed, status().total), (0, 0));

        store.purge_embedding_index(&target).unwrap();
        assert!(
            store
                .embedding_index_status(&target.account)
                .unwrap()
                .is_none()
        );
        store.upsert_message(&edited).unwrap();
        store
            .select_embedding_index(&target.account, Some(&target.provider), None)
            .unwrap();
        assert_eq!((status().indexed, status().total), (0, 1));
    }

    #[test]
    fn inference_errors_follow_coverage_when_messages_are_indexed_or_deleted() {
        let store = Store::open_in_memory().unwrap();
        store
            .conn
            .pragma_update(None, "recursive_triggers", false)
            .unwrap();
        let target = key("a", ProviderKind::Local, 2);
        let id = seed(&store, &target.account);
        store
            .select_embedding_index(&target.account, Some(&target.provider), None)
            .unwrap();
        let index_id = store
            .conn
            .query_row(
                "SELECT target_id FROM embedding_index_selection",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let fail = || {
            set_build_problem(
                &store.conn,
                index_id,
                Some(EmbeddingIndexProblem::InferenceFailed),
            )
            .unwrap();
        };
        let status = || {
            store
                .embedding_index_status(&target.account)
                .unwrap()
                .unwrap()
        };
        fail();
        assert_eq!(
            status().last_error,
            Some(EmbeddingIndexProblem::InferenceFailed)
        );
        assert!(
            store
                .replace_indexed_passages(&target, &id, input(), &[])
                .unwrap()
        );
        assert!(store.promote_embedding_index(&target).unwrap());

        let mut pending = msg("pending@x", None, None, "New mail", "");
        pending.account_id = target.account.clone();
        store.upsert_message(&pending).unwrap();
        assert_eq!(status().state, EmbeddingIndexState::Building);
        assert_eq!(status().last_error, None);

        fail();
        assert!(
            store
                .delete_message(&target.account, &pending.headers.message_id)
                .unwrap()
        );
        store.upsert_message(&pending).unwrap();
        assert_eq!((status().indexed, status().total), (1, 2));
        assert_eq!(status().state, EmbeddingIndexState::Building);
        assert_eq!(status().last_error, None);

        // Deleting an indexed message leaves the unindexed one pending.
        // Its error remains and fresh mail cannot make this look complete.
        fail();
        assert!(store.delete_message(&target.account, &id).unwrap());
        assert_eq!((status().indexed, status().total), (0, 1));
        let mut fresh = msg("fresh@x", None, None, "More mail", "");
        fresh.account_id = target.account.clone();
        store.upsert_message(&fresh).unwrap();
        assert_eq!((status().indexed, status().total), (0, 2));
        assert_eq!(status().state, EmbeddingIndexState::Error);
        assert_eq!(
            status().last_error,
            Some(EmbeddingIndexProblem::InferenceFailed)
        );
    }

    #[test]
    fn retirement_waits_for_full_coverage_and_reselection_cancels_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("retirement.db");
        let store = Store::open_for_part_fetch(&path).unwrap();
        let old = key("a", ProviderKind::Local, 2);
        let target = key("a", ProviderKind::Remote, 3);
        let oldest = seed(&store, &old.account);
        store.conn.execute_batch(
            "WITH RECURSIVE dates(n) AS (VALUES(2) UNION ALL SELECT n+1 FROM dates WHERE n < 2001)
             INSERT INTO messages (account_id, message_id, remote_id, thread_id, references_header,
                                   from_email, subject, date_unix, snippet)
             SELECT 'a', 'new-' || n, 'remote-' || n, 'thread-' || n, '', '', '', n, '' FROM dates;",
        ).unwrap();
        store
            .select_embedding_index(&old.account, Some(&old.provider), None)
            .unwrap();
        let target_id = |store: &Store| -> i64 {
            store
                .conn
                .query_row(
                    "SELECT target_id FROM embedding_index_selection",
                    [],
                    |row| row.get(0),
                )
                .unwrap()
        };
        let fill = |store: &Store, index_id: i64, after: i64| {
            store.conn.execute(
                "INSERT INTO embedding_index_messages (index_id, account_id, message_id, input_hash)
                 SELECT ?1, account_id, message_id, '' FROM messages
                 WHERE account_id = 'a' AND date_unix > ?2",
                params![index_id, after],
            ).unwrap();
        };
        let old_id = target_id(&store);
        fill(&store, old_id, 0);
        assert!(store.promote_embedding_index(&old).unwrap());
        store
            .select_embedding_index(&target.account, Some(&target.provider), Some(&old.provider))
            .unwrap();
        let new_id = target_id(&store);
        fill(&store, new_id, 1);
        assert!(store.promote_embedding_index(&target).unwrap());
        queue_retired_indexes(&store.conn, new_id).unwrap();
        assert!(!purge_retired_embedding_page(&store.conn).unwrap());

        assert!(
            store
                .replace_indexed_passages(&target, &oldest, input(), &[])
                .unwrap()
        );
        queue_retired_indexes(&store.conn, new_id).unwrap();
        assert!(purge_retired_embedding_page(&store.conn).unwrap());
        drop(store);

        let store = Store::open_existing_without_index(&path).unwrap();
        let remaining = || {
            store
                .conn
                .query_row(
                    "SELECT count(*) FROM embedding_index_messages WHERE index_id = ?1",
                    [old_id],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap()
        };
        assert_eq!(remaining(), 2001 - 128);
        assert!(purge_retired_embedding_page(&store.conn).unwrap());
        assert_eq!(remaining(), 2001 - 256);
        store
            .select_embedding_index(&old.account, Some(&old.provider), Some(&target.provider))
            .unwrap();
        assert!(!purge_retired_embedding_page(&store.conn).unwrap());
        assert_eq!(remaining(), 2001 - 256);
        assert_eq!(
            store.active_embedding_index(&old.account).unwrap(),
            Some(target)
        );
    }

    #[test]
    fn legacy_import_resumes_and_preserves_current_results() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail.db");
        let store = Store::open_mailbox(&path, false, true).unwrap();
        let local = key("a", ProviderKind::Local, 2);
        let oldest = seed(&store, &local.account);
        let mut entries = vec![(oldest.clone(), "1")];
        for (id, date, version) in [("stale@x", 2, "0"), ("newest@x", 3, "1")] {
            let mut message = msg(id, None, None, "Invoice", &format!("Due on day {date}"));
            message.account_id = local.account.clone();
            message.headers.date_unix = date;
            store.upsert_message(&message).unwrap();
            entries.push((message.headers.message_id, version));
        }
        for (message, version) in entries {
            store.conn.execute(
                "INSERT INTO message_embeddings (account_id, message_id, model, model_version, dims, body_hash, vector)
                 VALUES ('a', ?1, 'test', ?2, 2, 'body-hash', ?3)",
                params![message.as_str(), version, encode_vector(&[1.0, 0.0])],
            ).unwrap();
        }
        store
            .select_embedding_index(&local.account, Some(&local.provider), None)
            .unwrap();
        assert!(
            store
                .replace_indexed_passages(&local, &oldest, input(), &[vec![0.0, 1.0]])
                .unwrap()
        );

        let one = NonZeroU32::MIN;
        let newest = MessageId::new("newest@x");
        assert_eq!(
            store.import_legacy_embedding_batch(&local, one).unwrap(),
            LegacyEmbeddingImport {
                examined: 1,
                imported: 1,
                finished: false,
            }
        );
        assert_eq!(
            store
                .indexed_passages(&local, &newest)
                .unwrap()
                .unwrap()
                .input_hash,
            "legacy:body-hash"
        );
        drop(store);

        let store = Store::open_existing_without_index(&path).unwrap();
        assert_eq!(
            store
                .import_legacy_embedding_batch(&local, NonZeroU32::new(5).unwrap())
                .unwrap(),
            LegacyEmbeddingImport {
                examined: 2,
                imported: 0,
                finished: true,
            }
        );
        assert!(
            store
                .indexed_passages(&local, &MessageId::new("stale@x"))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            store
                .indexed_passages(&local, &oldest)
                .unwrap()
                .unwrap()
                .vectors,
            [vec![0.0, 1.0]]
        );
        assert_eq!(
            store
                .import_legacy_embedding_batch(&local, one)
                .unwrap()
                .examined,
            0
        );

        let remote = key("a", ProviderKind::Remote, 2);
        store
            .select_embedding_index(&remote.account, Some(&remote.provider), None)
            .unwrap();
        assert!(
            store
                .import_legacy_embedding_batch(&remote, one)
                .unwrap()
                .finished
        );
        assert!(store.indexed_passages(&remote, &newest).unwrap().is_none());
    }

    #[test]
    fn legacy_import_rolls_back_passages_and_the_cursor_together() {
        let store = Store::open_in_memory().unwrap();
        let local = key("a", ProviderKind::Local, 2);
        let id = seed(&store, &local.account);
        store
            .select_embedding_index(&local.account, Some(&local.provider), None)
            .unwrap();
        store.conn.execute(
            "INSERT INTO message_embeddings (account_id, message_id, model, model_version, dims, body_hash, vector)
             VALUES ('a', ?1, 'test', '1', 2, 'legacy', ?2)",
            params![id.as_str(), encode_vector(&[1.0, 0.0])],
        ).unwrap();
        store.conn.execute_batch(
            "CREATE TEMP TRIGGER interrupt_legacy_import BEFORE INSERT ON embedding_index_passages
             BEGIN SELECT RAISE(ABORT, 'test interruption'); END;"
        ).unwrap();
        let one = NonZeroU32::MIN;
        assert!(store.import_legacy_embedding_batch(&local, one).is_err());
        assert!(store.indexed_passages(&local, &id).unwrap().is_none());
        store
            .conn
            .execute_batch("DROP TRIGGER interrupt_legacy_import;")
            .unwrap();
        assert_eq!(
            store
                .import_legacy_embedding_batch(&local, one)
                .unwrap()
                .imported,
            1
        );
    }

    #[test]
    fn an_authorized_previous_index_stays_active_until_the_build_is_ready() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail.db");
        let store = Store::open_mailbox(&path, false, true).unwrap();
        let old = key("a", ProviderKind::Local, 2);
        let new = key("a", ProviderKind::Remote, 3);
        let id = seed(&store, &old.account);
        store
            .select_embedding_index(&old.account, Some(&old.provider), None)
            .unwrap();
        assert!(
            store
                .active_embedding_index(&old.account)
                .unwrap()
                .is_none()
        );
        assert!(!store.promote_embedding_index(&old).unwrap());
        assert!(
            store
                .replace_indexed_passages(&old, &id, input(), &[vec![1.0, 0.0]])
                .unwrap()
        );
        assert!(store.promote_embedding_index(&old).unwrap());

        store
            .select_embedding_index(&old.account, Some(&new.provider), Some(&old.provider))
            .unwrap();
        assert!(!store.promote_embedding_index(&old).unwrap());
        assert!(!store.promote_embedding_index(&new).unwrap());
        drop(store);

        let store = Store::open_existing_without_index(&path).unwrap();
        let status = store.embedding_index_status(&old.account).unwrap().unwrap();
        assert_eq!(status.active_key.as_ref(), Some(&old));
        assert_eq!(status.building_key.as_ref(), Some(&new));
        assert_eq!((status.indexed, status.total), (0, 1));
        assert!(
            store
                .replace_indexed_passages(&new, &id, input(), &[vec![0.0, 1.0, 0.0]])
                .unwrap()
        );
        assert!(store.promote_embedding_index(&new).unwrap());
        let status = store.embedding_index_status(&new.account).unwrap().unwrap();
        assert_eq!(status.active_key.as_ref(), Some(&new));
        assert!(status.building_key.is_none());
        assert_eq!(
            store
                .indexed_passages(status.active_key.as_ref().unwrap(), &id)
                .unwrap()
                .unwrap()
                .vectors[0]
                .len(),
            3
        );

        store
            .select_embedding_index(&new.account, Some(&old.provider), Some(&new.provider))
            .unwrap();
        assert_eq!(
            store.active_embedding_index(&new.account).unwrap().as_ref(),
            Some(&new)
        );
        store.purge_embedding_index(&old).unwrap();
        assert!(
            store
                .embedding_index_status(&new.account)
                .unwrap()
                .is_none()
        );
        assert!(store.indexed_passages(&new, &id).unwrap().is_some());
    }

    #[test]
    fn selecting_without_previous_authorization_and_turning_off_clear_the_active_key() {
        let store = Store::open_in_memory().unwrap();
        let previous = key("a", ProviderKind::Remote, 3);
        let next = key("a", ProviderKind::Local, 2);
        let id = seed(&store, &previous.account);
        store
            .select_embedding_index(&previous.account, Some(&previous.provider), None)
            .unwrap();
        assert!(
            store
                .replace_indexed_passages(&previous, &id, input(), &[])
                .unwrap()
        );
        assert!(store.promote_embedding_index(&previous).unwrap());

        store
            .select_embedding_index(&next.account, Some(&next.provider), None)
            .unwrap();
        assert!(
            store
                .active_embedding_index(&next.account)
                .unwrap()
                .is_none()
        );
        assert!(!store.promote_embedding_index(&previous).unwrap());
        assert!(
            store
                .replace_indexed_passages(&next, &id, input(), &[])
                .unwrap()
        );
        assert!(store.promote_embedding_index(&next).unwrap());
        store.purge_embedding_index(&next).unwrap();
        assert!(
            store
                .active_embedding_index(&next.account)
                .unwrap()
                .is_none()
        );

        store
            .select_embedding_index(&previous.account, Some(&previous.provider), None)
            .unwrap();
        assert!(store.promote_embedding_index(&previous).unwrap());
        store
            .select_embedding_index(&previous.account, None, Some(&previous.provider))
            .unwrap();
        assert!(
            store
                .embedding_index_status(&previous.account)
                .unwrap()
                .is_none()
        );
        assert!(!store.promote_embedding_index(&previous).unwrap());
    }

    #[test]
    fn promotion_requires_both_minimum_coverage_and_the_newest_mail() {
        let store = Store::open_in_memory().unwrap();
        let target = key("a", ProviderKind::Local, 2);
        seed(&store, &target.account);
        store.conn.execute_batch(
            "WITH RECURSIVE dates(n) AS (VALUES (2) UNION ALL SELECT n + 1 FROM dates WHERE n < 10001)
             INSERT INTO messages (account_id, message_id, remote_id, thread_id, references_header,
                                    from_email, subject, date_unix, snippet)
             SELECT 'a', n || '@x', '', 'thread', '', 'sender@example.test', 'Invoice', n, '' FROM dates;"
        ).unwrap();
        store
            .select_embedding_index(&target.account, Some(&target.provider), None)
            .unwrap();
        // The newest 2,000 fall just below 20% of this mailbox.
        store.conn.execute_batch(
            "INSERT INTO embedding_index_messages (index_id, account_id, message_id, input_hash)
             SELECT s.target_id, m.account_id, m.message_id, 'completed'
             FROM messages m JOIN embedding_index_selection s ON s.account_id = m.account_id
             WHERE m.date_unix >= 8002;"
        ).unwrap();
        assert!(!store.promote_embedding_index(&target).unwrap());
        // Complete enough older messages to clear 20%, then lose the newest.
        store.conn.execute_batch(
            "INSERT INTO embedding_index_messages (index_id, account_id, message_id, input_hash)
             SELECT s.target_id, m.account_id, m.message_id, 'completed'
             FROM messages m JOIN embedding_index_selection s ON s.account_id = m.account_id
             WHERE m.date_unix < 3;
             DELETE FROM embedding_index_messages WHERE message_id = '10001@x';"
        ).unwrap();
        assert!(!store.promote_embedding_index(&target).unwrap());
        store.conn.execute_batch(
            "INSERT INTO embedding_index_messages (index_id, account_id, message_id, input_hash)
             SELECT target_id, account_id, '10001@x', 'completed' FROM embedding_index_selection;"
        ).unwrap();
        assert!(store.promote_embedding_index(&target).unwrap());
        let status = store
            .embedding_index_status(&target.account)
            .unwrap()
            .unwrap();
        assert_eq!((status.indexed, status.total), (2002, 10001));
        assert_eq!(status.active_key.as_ref(), Some(&target));
        assert_eq!(status.building_key.as_ref(), Some(&target));
    }

    #[test]
    fn indexes_for_different_providers_and_accounts_can_coexist() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail.db");
        let store = Store::open_mailbox(&path, false, true).unwrap();
        let local = key("a", ProviderKind::Local, 2);
        let remote = key("a", ProviderKind::Remote, 3);
        let other = key("b", ProviderKind::Local, 2);
        let id = seed(&store, &local.account);
        seed(&store, &other.account);
        for key in [&local, &remote, &other] {
            store.register_embedding_index(key).unwrap();
        }
        let local_vectors = [vec![1.0, 0.0], vec![0.0, 1.0]];
        let remote_vectors = [vec![0.0, 1.0, 0.0]];
        assert!(
            store
                .replace_indexed_passages(&local, &id, input(), &local_vectors)
                .unwrap()
        );
        assert!(
            store
                .replace_indexed_passages(&remote, &id, input(), &remote_vectors)
                .unwrap()
        );
        let other_vectors = [vec![0.0, 1.0]];
        assert!(
            store
                .replace_indexed_passages(&other, &id, input(), &other_vectors)
                .unwrap()
        );
        assert!(
            store
                .replace_indexed_passages(&local, &id, input(), &remote_vectors)
                .is_err()
        );
        drop(store);

        let store = Store::open_existing_without_index(&path).unwrap();
        let indexed = store.indexed_passages(&local, &id).unwrap().unwrap();
        assert_eq!(indexed.input_hash, "test-hash");
        assert_eq!(indexed.vectors, local_vectors);
        assert_eq!(
            store
                .indexed_passages(&remote, &id)
                .unwrap()
                .unwrap()
                .vectors,
            remote_vectors
        );
        store.purge_embedding_index(&local).unwrap();
        assert!(store.indexed_passages(&local, &id).unwrap().is_none());
        assert!(
            !store
                .replace_indexed_passages(&local, &id, input(), &local_vectors)
                .unwrap()
        );
        assert_eq!(
            store
                .indexed_passages(&other, &id)
                .unwrap()
                .unwrap()
                .vectors,
            other_vectors
        );
    }

    #[test]
    fn edited_and_deleted_messages_cannot_keep_passages() {
        let store = Store::open_in_memory().unwrap();
        let local = key("a", ProviderKind::Local, 2);
        let id = seed(&store, &local.account);
        store.register_embedding_index(&local).unwrap();
        assert!(
            store
                .replace_indexed_passages(&local, &id, input(), &[vec![1.0, 0.0]])
                .unwrap()
        );
        store
            .conn
            .execute(
                "UPDATE messages SET subject = 'Paid' WHERE account_id = 'a'",
                [],
            )
            .unwrap();
        assert!(store.indexed_passages(&local, &id).unwrap().is_none());
        assert!(
            !store
                .replace_indexed_passages(&local, &id, input(), &[vec![1.0, 0.0]])
                .unwrap()
        );

        let empty = EmbeddingInput {
            subject: "Paid",
            ..input()
        };
        assert!(
            store
                .replace_indexed_passages(&local, &id, empty, &[])
                .unwrap()
        );
        assert!(
            store
                .indexed_passages(&local, &id)
                .unwrap()
                .unwrap()
                .vectors
                .is_empty()
        );
        store.delete_message(&local.account, &id).unwrap();
        assert!(store.indexed_passages(&local, &id).unwrap().is_none());
    }
}
