//! Locally stored classifications from an explicitly enabled triage feature.

use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};

use crate::notes::display_safe;
use crate::store::immediate_transaction;
use crate::{AccountId, Error, Result, Store, ThreadId};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS triage_suggestions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    thread_id TEXT NOT NULL,
    message_set_hash BLOB NOT NULL CHECK (length(message_set_hash) = 32),
    category TEXT NOT NULL CHECK (category IN (
        'people', 'work', 'finance', 'travel', 'orders', 'newsletters', 'notifications', 'other'
    )),
    priority TEXT NOT NULL CHECK (priority IN ('urgent', 'normal', 'low')),
    needs_reply INTEGER NOT NULL CHECK (needs_reply IN (0, 1)),
    harness TEXT NOT NULL,
    created_unix INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending' CHECK (
        status IN ('pending', 'accepted', 'dismissed', 'stale')
    )
);
CREATE INDEX IF NOT EXISTS triage_suggestions_thread
    ON triage_suggestions(account_id, thread_id);
CREATE INDEX IF NOT EXISTS triage_suggestions_current
    ON triage_suggestions(account_id, thread_id, id DESC) WHERE status <> 'stale';
CREATE VIEW IF NOT EXISTS current_triage_suggestions AS
    SELECT s.* FROM triage_suggestions s WHERE s.status <> 'stale' AND s.id = (
        SELECT latest.id FROM triage_suggestions latest
        WHERE latest.account_id = s.account_id AND latest.thread_id = s.thread_id
          AND latest.status <> 'stale'
        ORDER BY latest.id DESC LIMIT 1
    );

CREATE TRIGGER IF NOT EXISTS triage_suggestions_message_insert AFTER INSERT ON messages BEGIN
    UPDATE triage_suggestions SET status = 'stale'
    WHERE account_id = new.account_id AND thread_id = new.thread_id AND status <> 'stale';
END;
CREATE TRIGGER IF NOT EXISTS triage_suggestions_message_delete AFTER DELETE ON messages BEGIN
    UPDATE triage_suggestions SET status = 'stale'
    WHERE account_id = old.account_id AND thread_id = old.thread_id AND status <> 'stale';
END;
CREATE TRIGGER IF NOT EXISTS triage_suggestions_message_move
AFTER UPDATE OF account_id, thread_id, message_id ON messages
WHEN old.account_id <> new.account_id OR old.thread_id <> new.thread_id
  OR old.message_id <> new.message_id
BEGIN
    UPDATE triage_suggestions SET status = 'stale'
    WHERE account_id = old.account_id AND thread_id = old.thread_id AND status <> 'stale';
    UPDATE triage_suggestions SET status = 'stale'
    WHERE account_id = new.account_id AND thread_id = new.thread_id AND status <> 'stale';
END;
CREATE TRIGGER IF NOT EXISTS triage_suggestions_body_update
AFTER UPDATE OF body_fingerprint ON messages
WHEN old.body_fingerprint <> new.body_fingerprint
BEGIN
    UPDATE triage_suggestions SET status = 'stale'
    WHERE account_id = new.account_id AND thread_id = new.thread_id AND status <> 'stale';
END;
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriageCategory {
    People,
    Work,
    Finance,
    Travel,
    Orders,
    Newsletters,
    Notifications,
    Other,
}

impl TriageCategory {
    pub const ALL: [Self; 8] = [
        Self::People,
        Self::Work,
        Self::Finance,
        Self::Travel,
        Self::Orders,
        Self::Newsletters,
        Self::Notifications,
        Self::Other,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::People => "people",
            Self::Work => "work",
            Self::Finance => "finance",
            Self::Travel => "travel",
            Self::Orders => "orders",
            Self::Newsletters => "newsletters",
            Self::Notifications => "notifications",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriagePriority {
    Urgent,
    Normal,
    Low,
}

impl TriagePriority {
    pub const ALL: [Self; 3] = [Self::Urgent, Self::Normal, Self::Low];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Urgent => "urgent",
            Self::Normal => "normal",
            Self::Low => "low",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TriageClassification {
    pub category: TriageCategory,
    pub priority: TriagePriority,
    pub needs_reply: bool,
}

/// The account, thread, message IDs and body fingerprints for a triage task.
pub struct TriageSnapshot {
    account: AccountId,
    thread: ThreadId,
    message_set_hash: [u8; 32],
}

impl Store {
    /// Capture this snapshot before reading the task's context. Context and
    /// snapshot should come from the same read transaction when available.
    pub fn triage_snapshot(
        &self,
        account: &AccountId,
        thread: &ThreadId,
    ) -> Result<Option<TriageSnapshot>> {
        Ok(
            message_set_hash(self.connection(), account, thread)?.map(|message_set_hash| {
                TriageSnapshot {
                    account: account.clone(),
                    thread: thread.clone(),
                    message_set_hash,
                }
            }),
        )
    }

    /// Record classification metadata. If the message set or body fingerprints
    /// changed during the task, return `None` and discard its result.
    pub fn record_triage_classification(
        &self,
        snapshot: &TriageSnapshot,
        classification: TriageClassification,
        harness: &str,
        created_unix: i64,
    ) -> Result<Option<i64>> {
        if harness.is_empty() || harness.len() > 128 || display_safe(harness, false) != harness {
            return Err(Error::Invalid("invalid triage harness name".into()));
        }
        let tx = immediate_transaction(self.connection())?;
        if message_set_hash(&tx, &snapshot.account, &snapshot.thread)?
            != Some(snapshot.message_set_hash)
        {
            return Ok(None);
        }
        let id = tx.query_row(
            "INSERT INTO triage_suggestions
             (account_id, thread_id, message_set_hash, category, priority, needs_reply, harness, created_unix)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) RETURNING id",
            params![
                snapshot.account.as_str(),
                snapshot.thread.as_str(),
                snapshot.message_set_hash.as_slice(),
                classification.category.as_str(),
                classification.priority.as_str(),
                classification.needs_reply,
                harness,
                created_unix,
            ],
            |row| row.get(0),
        )?;
        tx.commit()?;
        Ok(Some(id))
    }
}

pub(crate) fn drop_thread(conn: &Connection, account: &str, thread: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM triage_suggestions WHERE account_id = ?1 AND thread_id = ?2",
        params![account, thread],
    )?;
    Ok(())
}

fn message_set_hash(
    conn: &Connection,
    account: &AccountId,
    thread: &ThreadId,
) -> Result<Option<[u8; 32]>> {
    let mut stmt = conn.prepare_cached(
        "SELECT message_id, body_fingerprint FROM messages
         WHERE account_id = ?1 AND thread_id = ?2 ORDER BY message_id",
    )?;
    let mut rows = stmt.query(params![account.as_str(), thread.as_str()])?;
    let mut hash = Sha256::new();
    let mut any = false;
    while let Some(row) = rows.next()? {
        for field in [0, 1] {
            let bytes = row
                .get_ref(field)?
                .as_bytes()
                .map_err(|_| Error::Invalid("invalid stored triage message metadata".into()))?;
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        }
        any = true;
    }
    Ok(any.then(|| hash.finalize().into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::OptionalExtension;

    fn message(store: &Store, account: &str, id: &str, thread: &str) {
        store
            .connection()
            .execute(
                "INSERT INTO messages (
                account_id, message_id, remote_id, thread_id, references_header,
                from_email, subject, date_unix, snippet, folders
            ) VALUES (?1, ?2, ?2, ?3, '', 'sender@example.test', 'Notes', 100, '', 'INBOX')",
                params![account, id, thread],
            )
            .unwrap();
    }

    #[test]
    fn classification_tracks_the_latest_current_account_thread() {
        let store = Store::open_in_memory().unwrap();
        store
            .connection()
            .execute_batch(
                "INSERT INTO accounts VALUES ('a', 'One', 'a@example.test', 'bridge'),
                                         ('b', 'Two', 'b@example.test', 'bridge');",
            )
            .unwrap();
        let account = AccountId("a".into());
        let thread = ThreadId("t".into());
        let snapshot = || store.triage_snapshot(&account, &thread).unwrap();
        let record = |snapshot: &TriageSnapshot, priority, when| {
            store
                .record_triage_classification(
                    snapshot,
                    TriageClassification {
                        category: TriageCategory::Work,
                        priority,
                        needs_reply: true,
                    },
                    "fixture",
                    when,
                )
                .unwrap()
        };
        let current = || {
            store.connection().query_row(
            "SELECT priority FROM current_triage_suggestions WHERE account_id = 'a' AND thread_id = 't'",
            [],
            |row| row.get::<_, String>(0),
        ).optional().unwrap()
        };

        assert!(snapshot().is_none());
        message(&store, "a", "first", "t");
        let first = snapshot().unwrap();
        assert!(record(&first, TriagePriority::Low, 100).is_some());
        assert!(record(&first, TriagePriority::Urgent, 99).is_some());
        message(&store, "b", "first", "t");
        assert_eq!(current().as_deref(), Some("urgent"));

        message(&store, "a", "second", "t");
        assert!(current().is_none());
        assert!(record(&first, TriagePriority::Low, 101).is_none());

        assert!(record(&snapshot().unwrap(), TriagePriority::Normal, 102).is_some());
        store
            .connection()
            .execute(
                "UPDATE messages SET unread = 0 WHERE account_id = 'a' AND message_id = 'second'",
                [],
            )
            .unwrap();
        assert_eq!(current().as_deref(), Some("normal"));

        let before_body = snapshot().unwrap();
        store.connection().execute(
            "UPDATE messages SET body_fingerprint = 'body' WHERE account_id = 'a' AND message_id = 'second'",
            [],
        ).unwrap();
        assert!(current().is_none());
        assert!(record(&before_body, TriagePriority::Normal, 103).is_none());
        assert!(record(&snapshot().unwrap(), TriagePriority::Normal, 104).is_some());

        store.connection().execute(
            "UPDATE messages SET thread_id = 'other' WHERE account_id = 'a' AND message_id = 'second'",
            [],
        ).unwrap();
        assert!(current().is_none());
        assert!(
            store
                .delete_message(&account, &crate::MessageId::new("first"))
                .unwrap()
        );
        let retained: i64 = store.connection().query_row(
            "SELECT count(*) FROM triage_suggestions WHERE account_id = 'a' AND thread_id = 't'",
            [],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(retained, 0);
    }
}
