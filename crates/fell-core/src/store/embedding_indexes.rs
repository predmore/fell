//! Durable passage vectors for one account and provider identity.

use rusqlite::{OptionalExtension, params};

use super::{Store, immediate_transaction};
use crate::embed::{decode_vector, encode_vector};
use crate::{AccountId, Error, MessageId, ProviderId, ProviderKind, Result};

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
        self.conn.execute(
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

    /// Remove one key and its passages, leaving other accounts and keys alone.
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

#[cfg(test)]
mod tests {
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
