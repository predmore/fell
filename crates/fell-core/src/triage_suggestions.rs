//! Locally stored classifications from an explicitly enabled triage feature.

mod batch;
mod reply;
mod resolution;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub use batch::TriageBatchSettings;
pub(crate) use batch::disable_triage_batch;
pub use fell_api::ai::{TriageCategory, TriagePriority};
pub use reply::TriageReply;
pub(crate) use resolution::{REPLY_OPENED, undo_resolution, undo_snooze_resolution};

use crate::notes::{Suggestion, display_safe};
use crate::store::{WriteTx, immediate_transaction, label_names};
use crate::{AccountId, AiContext, ContextBuilder, Error, MessageId, Result, Store, ThreadId};

const SCHEMA: &str = "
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
    ),
    details TEXT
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

CREATE TABLE IF NOT EXISTS triage_suggestion_resolutions (
    action_id INTEGER PRIMARY KEY,
    suggestion_id INTEGER NOT NULL REFERENCES triage_suggestions(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS triage_suggestion_resolutions_suggestion
    ON triage_suggestion_resolutions(suggestion_id);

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

pub(crate) fn ensure_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA)?;
    conn.execute_batch(batch::SCHEMA)?;
    if !crate::store::bodies::has_column(conn, "triage_suggestions", "details")?
        && let Err(err) = conn.execute("ALTER TABLE triage_suggestions ADD COLUMN details TEXT", [])
        && !crate::store::duplicate_column(&err)
    {
        return Err(err.into());
    }
    Ok(())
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
    /// The account's AI data purge revision; a purge since capture drops the result.
    purge: Option<[u8; 16]>,
}

/// A same-thread context and the storage snapshot it describes.
pub struct TriageTaskInput {
    snapshot: TriageSnapshot,
    context: AiContext,
    labels: Vec<String>,
}

impl TriageTaskInput {
    pub fn thread(&self) -> &ThreadId {
        &self.snapshot.thread
    }

    pub fn context(&self) -> &AiContext {
        &self.context
    }

    pub fn labels(&self) -> &[String] {
        &self.labels
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordedTriageReply {
    pub id: i64,
    pub dropped_actions: usize,
}

/// The newest reviewable proposal for a thread.
pub struct TriageSuggestion {
    pub id: i64,
    pub classification: TriageClassification,
    pub harness: String,
    pub created_unix: i64,
    pub actions: Vec<Suggestion>,
    pub explanation: String,
    pub citations: Vec<MessageId>,
}

#[derive(Serialize, Deserialize)]
struct StoredDetails {
    actions: Vec<String>,
    explanation: String,
    citations: Vec<String>,
}

impl Store {
    /// Capture this snapshot before reading the task's context. Context and
    /// snapshot should come from the same read transaction when available.
    pub fn triage_snapshot(
        &self,
        account: &AccountId,
        thread: &ThreadId,
    ) -> Result<Option<TriageSnapshot>> {
        let Some(message_set_hash) = message_set_hash(self.connection(), account, thread)? else {
            return Ok(None);
        };
        Ok(Some(TriageSnapshot {
            account: account.clone(),
            thread: thread.clone(),
            message_set_hash,
            purge: crate::thread_summary::purge_revision(self.connection(), account)?,
        }))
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
        let Some(tx) = self.triage_write(snapshot, harness)? else {
            return Ok(None);
        };
        let id = insert_suggestion(&tx, snapshot, classification, harness, created_unix, None)?;
        tx.commit()?;
        Ok(Some(id))
    }

    /// Capture the exact context and label names used to validate a task reply.
    pub fn triage_task_input(
        &self,
        account: &AccountId,
        thread: &ThreadId,
    ) -> Result<Option<TriageTaskInput>> {
        let read = self.connection().unchecked_transaction()?;
        let Some(snapshot) = self.triage_snapshot(account, thread)? else {
            return Ok(None);
        };
        let context = ContextBuilder::new(self).build_for_triage_in(&read, account, thread)?;
        let labels = label_names(&read, account)?;
        read.commit()?;
        Ok(Some(TriageTaskInput {
            snapshot,
            context,
            labels,
        }))
    }

    /// Record a task reply whose citation keys refer to the captured input.
    /// A changed thread discards the reply. Recording does not change the mail.
    pub fn record_triage_reply(
        &self,
        input: &TriageTaskInput,
        value: Value,
        harness: &str,
        created_unix: i64,
    ) -> Result<Option<RecordedTriageReply>> {
        let reply =
            TriageReply::parse(value, input.thread(), input.labels(), &input.context.items)?;
        let details = serde_json::to_string(&StoredDetails {
            actions: reply.actions().iter().map(Suggestion::wire_name).collect(),
            explanation: reply.explanation().to_owned(),
            citations: reply
                .citations()
                .iter()
                .map(|id| id.as_str().to_owned())
                .collect(),
        })
        .map_err(|_| invalid_details())?;
        let Some(tx) = self.triage_write(&input.snapshot, harness)? else {
            return Ok(None);
        };
        let id = insert_suggestion(
            &tx,
            &input.snapshot,
            reply.classification(),
            harness,
            created_unix,
            Some(&details),
        )?;
        tx.commit()?;
        Ok(Some(RecordedTriageReply {
            id,
            dropped_actions: reply.dropped_actions(),
        }))
    }

    pub fn pending_triage_suggestion(
        &self,
        account: &AccountId,
        thread: &ThreadId,
    ) -> Result<Option<TriageSuggestion>> {
        let row = self.connection().query_row(
            "SELECT id, category, priority, needs_reply, harness, created_unix, details
             FROM current_triage_suggestions
             WHERE account_id = ?1 AND thread_id = ?2 AND status = 'pending' AND details IS NOT NULL",
            params![account.as_str(), thread.as_str()],
            |row| Ok((
                row.get(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get::<_, String>(6)?,
            )),
        ).optional()?;
        let Some((id, category, priority, needs_reply, harness, created_unix, details)) = row
        else {
            return Ok(None);
        };
        let category = TriageCategory::ALL
            .into_iter()
            .find(|value| value.as_str() == category)
            .ok_or_else(invalid_details)?;
        let priority = TriagePriority::ALL
            .into_iter()
            .find(|value| value.as_str() == priority)
            .ok_or_else(invalid_details)?;
        let details: StoredDetails =
            serde_json::from_str(&details).map_err(|_| invalid_details())?;
        let actions = details
            .actions
            .iter()
            .map(|raw| Suggestion::parse(raw))
            .collect::<Result<Vec<_>>>()?;
        Ok(Some(TriageSuggestion {
            id,
            classification: TriageClassification {
                category,
                priority,
                needs_reply,
            },
            harness,
            created_unix,
            actions,
            explanation: details.explanation,
            citations: details.citations.into_iter().map(MessageId).collect(),
        }))
    }

    fn triage_write(
        &self,
        snapshot: &TriageSnapshot,
        harness: &str,
    ) -> Result<Option<WriteTx<'_>>> {
        if harness.is_empty() || harness.len() > 128 || display_safe(harness, false) != harness {
            return Err(Error::Invalid("invalid triage harness name".into()));
        }
        let tx = immediate_transaction(self.connection())?;
        if message_set_hash(&tx, &snapshot.account, &snapshot.thread)?
            != Some(snapshot.message_set_hash)
            || crate::thread_summary::purge_revision(&tx, &snapshot.account)? != snapshot.purge
        {
            return Ok(None);
        }
        Ok(Some(tx))
    }
}

fn insert_suggestion(
    conn: &Connection,
    snapshot: &TriageSnapshot,
    classification: TriageClassification,
    harness: &str,
    created_unix: i64,
    details: Option<&str>,
) -> Result<i64> {
    Ok(conn.query_row(
            "INSERT INTO triage_suggestions
             (account_id, thread_id, message_set_hash, category, priority, needs_reply, harness, created_unix, details)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) RETURNING id",
            params![
                snapshot.account.as_str(),
                snapshot.thread.as_str(),
                snapshot.message_set_hash.as_slice(),
                classification.category.as_str(),
                classification.priority.as_str(),
                classification.needs_reply,
                harness,
                created_unix,
                details,
            ],
            |row| row.get(0),
        )?)
}

fn invalid_details() -> Error {
    Error::Invalid("Invalid stored triage suggestion".into())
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
    fn reply_details_migrate_and_follow_the_current_thread_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mail.db");
        let account = AccountId("a".into());
        let other = AccountId("b".into());
        let thread = ThreadId("t".into());
        {
            let store = Store::open(&path).unwrap();
            store
                .connection()
                .execute_batch(
                    "INSERT INTO accounts VALUES ('a', 'One', 'a@example.test', 'bridge'),
                                             ('b', 'Two', 'b@example.test', 'bridge');",
                )
                .unwrap();
            message(&store, "a", "first", "t");
            message(&store, "b", "first", "t");
            let snapshot = store.triage_snapshot(&account, &thread).unwrap().unwrap();
            store
                .record_triage_classification(
                    &snapshot,
                    TriageClassification {
                        category: TriageCategory::Work,
                        priority: TriagePriority::Normal,
                        needs_reply: false,
                    },
                    "fixture",
                    100,
                )
                .unwrap()
                .unwrap();
            store
                .connection()
                .execute("ALTER TABLE triage_suggestions DROP COLUMN details", [])
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        let legacy: String = store
            .connection()
            .query_row(
                "SELECT category FROM current_triage_suggestions WHERE account_id = 'a'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(legacy, "work");
        assert!(
            store
                .pending_triage_suggestion(&account, &thread)
                .unwrap()
                .is_none()
        );
        let input = store.triage_task_input(&account, &thread).unwrap().unwrap();
        assert_eq!(input.context().items[0].message_id.as_str(), "first");
        let reply = serde_json::json!({
            "category": "finance",
            "priority": "urgent",
            "needs_reply": true,
            "actions": ["archive", "label:Unknown", "reply", "snooze:2000000000"],
            "explanation": "The invoice is due.",
            "citations": ["m1"]
        });
        let saved = store
            .record_triage_reply(&input, reply.clone(), "fixture", 101)
            .unwrap()
            .unwrap();
        assert_eq!(saved.dropped_actions, 1);
        drop(store);
        let store = Store::open(&path).unwrap();
        let pending = store
            .pending_triage_suggestion(&account, &thread)
            .unwrap()
            .unwrap();
        assert_eq!(pending.id, saved.id);
        assert_eq!(pending.classification.category, TriageCategory::Finance);
        assert_eq!(pending.classification.priority, TriagePriority::Urgent);
        assert!(pending.classification.needs_reply);
        assert_eq!(pending.harness, "fixture");
        assert_eq!(pending.created_unix, 101);
        assert_eq!(pending.explanation, "The invoice is due.");
        assert_eq!(
            pending.actions,
            [
                Suggestion::Archive,
                Suggestion::Reply,
                Suggestion::Snooze(2_000_000_000)
            ]
        );
        assert_eq!(pending.citations, [MessageId("first".into())]);
        assert!(
            store
                .pending_triage_suggestion(&other, &thread)
                .unwrap()
                .is_none()
        );
        let folders: String = store
            .connection()
            .query_row(
                "SELECT folders FROM messages WHERE account_id = 'a' AND message_id = 'first'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(folders, "INBOX");

        message(&store, "a", "second", "t");
        assert!(
            store
                .pending_triage_suggestion(&account, &thread)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            store
                .record_triage_reply(&input, reply, "fixture", 102)
                .unwrap(),
            None
        );
    }

    #[test]
    fn accepting_one_proposal_uses_the_mail_action_and_undo() {
        let store = Store::open_in_memory().unwrap();
        store
            .connection()
            .execute_batch(
                "INSERT INTO accounts VALUES ('a', 'One', 'a@example.test', 'bridge'),
                                         ('b', 'Two', 'b@example.test', 'bridge');",
            )
            .unwrap();
        message(&store, "a", "first", "t");
        message(&store, "b", "first", "t");
        let account = AccountId("a".into());
        let other = AccountId("b".into());
        let thread = ThreadId("t".into());
        store
            .connection()
            .execute(
                "UPDATE messages SET labels = 'Known' WHERE account_id = 'a'",
                [],
            )
            .unwrap();
        let input = store.triage_task_input(&account, &thread).unwrap().unwrap();
        assert_eq!(input.labels(), ["Known"]);
        let value = serde_json::json!({
            "category": "work",
            "priority": "normal",
            "needs_reply": false,
            "actions": ["archive", "reply", "snooze:1", "label:Known"],
            "explanation": "The meeting has ended.",
            "citations": ["m1"]
        });
        let id = store
            .record_triage_reply(&input, value.clone(), "fixture", 100)
            .unwrap()
            .unwrap()
            .id;
        store
            .connection()
            .execute("UPDATE messages SET labels = '' WHERE account_id = 'a'", [])
            .unwrap();
        for (account, position) in [
            (&account, 99),
            (&other, 0),
            (&account, 1),
            (&account, 2),
            (&account, 3),
        ] {
            assert!(
                store
                    .accept_triage_suggestion(account, &thread, "INBOX", id, position)
                    .is_err()
            );
        }
        assert!(store.undo(&account).is_err());
        assert_eq!(store.threads_in_folder(&account, "INBOX").unwrap().len(), 1);

        let action = store
            .accept_triage_suggestion(&account, &thread, "INBOX", id, 0)
            .unwrap();
        assert_eq!(action.kind, crate::ActionKind::Archive);
        assert!(
            store
                .threads_in_folder(&account, "INBOX")
                .unwrap()
                .is_empty()
        );
        assert!(store.outbox(&account).unwrap().is_empty());
        assert!(
            store
                .pending_triage_suggestion(&account, &thread)
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .accept_triage_suggestion(&account, &thread, "INBOX", id, 0)
                .is_err()
        );
        let (undone, notice, _) = store.undo_with_note(&account).unwrap();
        assert_eq!(undone.id, action.id);
        assert_eq!(notice.as_deref(), Some("Triage suggestion restored"));
        assert_eq!(
            store
                .pending_triage_suggestion(&account, &thread)
                .unwrap()
                .unwrap()
                .id,
            id
        );
        assert_eq!(store.threads_in_folder(&account, "INBOX").unwrap().len(), 1);

        let next = store
            .record_triage_reply(&input, value, "fixture", 101)
            .unwrap()
            .unwrap()
            .id;
        assert!(
            store
                .accept_triage_suggestion(&account, &thread, "INBOX", id, 0)
                .is_err()
        );
        store
            .dismiss_triage_suggestion(&account, &thread, next)
            .unwrap();
        assert!(
            store
                .pending_triage_suggestion(&account, &thread)
                .unwrap()
                .is_none()
        );
        message(&store, "a", "second", "t");
        store.undo(&account).unwrap();
        assert!(
            store
                .pending_triage_suggestion(&account, &thread)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn accepting_snooze_allows_undo_from_either_action_log() {
        let store = Store::open_in_memory().unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO accounts VALUES ('a', 'One', 'a@example.test', 'bridge')",
                [],
            )
            .unwrap();
        message(&store, "a", "first", "t");
        let account = AccountId("a".into());
        let thread = ThreadId("t".into());
        let input = store.triage_task_input(&account, &thread).unwrap().unwrap();
        let until = crate::agent::now_unix() + 3600;
        let reply = serde_json::json!({
            "category": "work",
            "priority": "normal",
            "needs_reply": false,
            "actions": [format!("snooze:{until}")],
            "explanation": "Wait for the meeting.",
            "citations": ["m1"]
        });
        let id = store
            .record_triage_reply(&input, reply, "fixture", 100)
            .unwrap()
            .unwrap()
            .id;
        let snoozed_until = || {
            store.connection().query_row(
            "SELECT snooze_until FROM messages WHERE account_id = 'a' AND message_id = 'first'",
            [],
            |row| row.get::<_, Option<i64>>(0),
        ).unwrap()
        };
        for undo_through_agent_log in [false, true] {
            let action = store
                .accept_triage_suggestion(&account, &thread, "INBOX", id, 0)
                .unwrap();
            assert_eq!(action.kind, crate::ActionKind::Snooze);
            assert_eq!(snoozed_until(), Some(until));
            if undo_through_agent_log {
                store.agent_undo(&account).unwrap();
            } else {
                assert_eq!(store.undo(&account).unwrap().id, action.id);
            }
            assert_eq!(snoozed_until(), None);
            assert_eq!(
                store
                    .pending_triage_suggestion(&account, &thread)
                    .unwrap()
                    .unwrap()
                    .id,
                id
            );
            assert!(store.undo(&account).is_err());
        }

        store
            .accept_triage_suggestion(&account, &thread, "INBOX", id, 0)
            .unwrap();
        let new_time = until + 3600;
        store
            .connection()
            .execute(
                "UPDATE messages SET snooze_until = ?1 WHERE account_id = 'a' AND message_id = 'first'",
                [new_time],
            )
            .unwrap();
        let retired = store.agent_undo(&account).unwrap();
        assert_eq!(retired.summary, crate::agent::SNOOZE_CHANGED_NOTICE);
        assert_eq!(snoozed_until(), Some(new_time));
        assert!(
            store
                .pending_triage_suggestion(&account, &thread)
                .unwrap()
                .is_none()
        );
        assert!(store.undo(&account).is_err());
    }

    #[test]
    fn accepting_a_triage_reply_saves_a_personal_draft_atomically() {
        use crate::compose::{DraftFields, ReplyParts, StoredCompose};

        let store = Store::open_in_memory().unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO accounts VALUES ('a', 'One', 'a@example.test', 'bridge')",
                [],
            )
            .unwrap();
        message(&store, "a", "first", "t");
        message(&store, "a", "other", "other");
        let account = AccountId("a".into());
        let thread = ThreadId("t".into());
        let input = store.triage_task_input(&account, &thread).unwrap().unwrap();
        let reply = serde_json::json!({
            "category": "work",
            "priority": "normal",
            "needs_reply": true,
            "actions": ["reply", "archive"],
            "explanation": "The sender asked a question.",
            "citations": ["m1"]
        });
        let id = store
            .record_triage_reply(&input, reply, "fixture", 100)
            .unwrap()
            .unwrap()
            .id;
        let mut draft = StoredCompose {
            id: "c129".into(),
            account_id: account.clone(),
            fields: DraftFields {
                from: "a@example.test".into(),
                to: vec!["sender@example.test".into()],
                subject: "Re: Notes".into(),
                in_reply_to: Some("first".into()),
                ..Default::default()
            },
            body: String::new(),
            files: Vec::new(),
            identities: Vec::new(),
            managed_signature: None,
            owner: String::new(),
            reply: ReplyParts::default(),
        };
        let pending = || store.pending_triage_suggestion(&account, &thread).unwrap();
        assert!(store.save_triage_reply(&draft, &thread, id, 1).is_err());
        let mut wrong = draft.clone();
        wrong.fields.in_reply_to = Some("other".into());
        assert!(store.save_triage_reply(&wrong, &thread, id, 0).is_err());

        store
            .connection()
            .execute_batch(
                "CREATE TRIGGER refuse_reply_save BEFORE INSERT ON compose_drafts BEGIN
                SELECT RAISE(ABORT, 'fixture failed save');
             END;",
            )
            .unwrap();
        assert!(store.save_triage_reply(&draft, &thread, id, 0).is_err());
        assert!(store.load_compose(&draft.id).unwrap().is_none());
        assert_eq!(pending().unwrap().id, id);
        assert!(store.undo(&account).is_err());
        store
            .connection()
            .execute_batch("DROP TRIGGER refuse_reply_save")
            .unwrap();

        let opening = store.save_triage_reply(&draft, &thread, id, 0).unwrap();
        assert!(pending().is_none());
        assert_eq!(store.load_compose(&draft.id).unwrap().unwrap(), draft);
        store.rollback_triage_reply(opening).unwrap();
        assert!(store.load_compose(&draft.id).unwrap().is_none());
        assert_eq!(pending().unwrap().id, id);

        let opened = store.save_triage_reply(&draft, &thread, id, 0).unwrap();
        draft.body = "A person's reply".into();
        store.save_compose_text(&draft).unwrap();
        let (_, notice, _) = store.undo_with_note(&account).unwrap();
        assert_eq!(notice.as_deref(), Some("Triage suggestion restored"));
        assert_eq!(pending().unwrap().id, id);
        assert_eq!(
            store.load_compose(&draft.id).unwrap().unwrap().body,
            draft.body
        );
        store.rollback_triage_reply(opened).unwrap();
        assert!(store.save_triage_reply(&draft, &thread, id, 0).is_err());
        assert_eq!(
            store.load_compose(&draft.id).unwrap().unwrap().body,
            draft.body
        );
        assert!(store.outbox(&account).unwrap().is_empty());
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
