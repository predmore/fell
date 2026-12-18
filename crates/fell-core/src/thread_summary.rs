//! Local cache for AI-generated thread summaries.

mod reply;

use fell_api::ai::valid_harness_id;
pub use fell_api::ai::{CachedThreadSummary, ThreadSummaryStatus};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use crate::ai_policy::{AiFeature, AiPolicy};
use crate::store::begin_immediate;
use crate::{AccountId, ContextBuilder, Error, Result, Store, ThreadId};

pub use reply::{parse_summary_reply, summary_output_schema};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS ai_thread_summaries (
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    thread_id TEXT NOT NULL,
    context_hash BLOB NOT NULL CHECK (length(context_hash) = 32),
    harness_id TEXT NOT NULL,
    generated_unix INTEGER NOT NULL,
    summary_json TEXT NOT NULL,
    PRIMARY KEY (account_id, thread_id)
);
CREATE TABLE IF NOT EXISTS ai_summary_purge (
    account_id TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
    revision BLOB NOT NULL CHECK (length(revision) = 16)
);
CREATE TRIGGER IF NOT EXISTS ai_summary_purge_account_insert AFTER INSERT ON accounts BEGIN
    INSERT INTO ai_summary_purge (account_id, revision) VALUES (new.id, randomblob(16));
END;
INSERT INTO ai_summary_purge (account_id, revision)
SELECT id, randomblob(16) FROM accounts a
WHERE NOT EXISTS (SELECT 1 FROM ai_summary_purge WHERE account_id = a.id);
CREATE TRIGGER IF NOT EXISTS ai_thread_summaries_message_delete AFTER DELETE ON messages BEGIN
    DELETE FROM ai_thread_summaries
    WHERE account_id = old.account_id AND thread_id = old.thread_id AND NOT EXISTS (
        SELECT 1 FROM messages WHERE account_id = old.account_id AND thread_id = old.thread_id
    );
END;
CREATE TRIGGER IF NOT EXISTS ai_thread_summaries_message_move
AFTER UPDATE OF account_id, thread_id ON messages
WHEN old.account_id <> new.account_id OR old.thread_id <> new.thread_id BEGIN
    DELETE FROM ai_thread_summaries
    WHERE account_id = old.account_id AND thread_id = old.thread_id AND NOT EXISTS (
        SELECT 1 FROM messages WHERE account_id = old.account_id AND thread_id = old.thread_id
    );
END;
";

mod input;
pub use input::{SummaryPreparation, SummaryTaskInput};

#[derive(Debug, PartialEq, Eq)]
pub enum SummaryRecordOutcome {
    Saved(Box<CachedThreadSummary>),
    ContextChanged,
    PolicyChanged,
    Purged,
    Cancelled,
}

impl Store {
    pub fn cached_thread_summary(
        &self,
        account: &AccountId,
        thread: &ThreadId,
    ) -> Result<Option<CachedThreadSummary>> {
        let row = self
            .conn
            .query_row(
                "SELECT context_hash, harness_id, generated_unix, summary_json
                 FROM ai_thread_summaries WHERE account_id = ?1 AND thread_id = ?2",
                params![account.as_str(), thread.as_str()],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((context_hash, harness_id, generated_unix, json)) = row else {
            return Ok(None);
        };
        // A cache written in an incompatible format can be regenerated.
        let Ok(summary) = serde_json::from_str(&json) else {
            return Ok(None);
        };
        Ok(Some(CachedThreadSummary {
            context_hash,
            harness_id,
            generated_unix,
            summary,
        }))
    }

    /// Store a complete reply only while its consent and captured context
    /// still apply. Sync and purge cannot race the final check and write.
    pub fn record_thread_summary(
        &self,
        input: &SummaryTaskInput,
        value: Value,
        generated_unix: i64,
    ) -> Result<SummaryRecordOutcome> {
        self.record_thread_summary_if_active(input, value, generated_unix, || true)
    }

    /// If the caller cannot start the commit, roll back the prepared write.
    pub fn record_thread_summary_if_active(
        &self,
        input: &SummaryTaskInput,
        value: Value,
        generated_unix: i64,
        begin_commit: impl FnOnce() -> bool,
    ) -> Result<SummaryRecordOutcome> {
        let summary = parse_summary_reply(value, input.context())?;
        let context_hash = input.context().content_hash();
        let account = input.account();
        let thread = input.thread();
        let tx = begin_immediate(&self.conn)?;
        let settings = self.ai_feature_settings(account, AiFeature::Summary)?;
        let policy = settings.policy(input.panel_harness(), |id| {
            (id == input.harness_id()).then_some(input.locality())
        });
        if matches!(policy, AiPolicy::Denied(_)) {
            return Ok(SummaryRecordOutcome::PolicyChanged);
        }
        if purge_revision(&tx, account)? != Some(input.purge_revision()) {
            return Ok(SummaryRecordOutcome::Purged);
        }
        match ContextBuilder::new(self).build_for_summary_in(&tx, account, thread) {
            Ok(current) if current.content_hash() == context_hash => {}
            Ok(_) | Err(Error::UnknownThread) => return Ok(SummaryRecordOutcome::ContextChanged),
            Err(error) => return Err(error),
        }
        let row = CachedThreadSummary {
            context_hash,
            harness_id: input.harness_id().to_owned(),
            generated_unix,
            summary,
        };
        write_thread_summary(&tx, account, thread, &row)?;
        self.seal_private_files()?;
        if !begin_commit() {
            return Ok(SummaryRecordOutcome::Cancelled);
        }
        tx.commit()?;
        Ok(SummaryRecordOutcome::Saved(Box::new(row)))
    }

    /// Delete this feature's derived data for one account and invalidate
    /// pending writes captured before the purge.
    pub fn purge_thread_summaries(&self, account: &AccountId) -> Result<usize> {
        let tx = begin_immediate(&self.conn)?;
        let deleted = purge_summaries(&tx, account)?;
        self.seal_private_files()?;
        tx.commit()?;
        Ok(deleted)
    }
}

pub(crate) fn purge_summaries(conn: &Connection, account: &AccountId) -> Result<usize> {
    let deleted = conn.execute(
        "DELETE FROM ai_thread_summaries WHERE account_id = ?1",
        [account.as_str()],
    )?;
    conn.execute(
        "INSERT INTO ai_summary_purge (account_id, revision)
         SELECT id, randomblob(16) FROM accounts WHERE id = ?1
         ON CONFLICT(account_id) DO UPDATE SET revision = excluded.revision",
        [account.as_str()],
    )?;
    Ok(deleted)
}

pub(crate) fn purge_revision(conn: &Connection, account: &AccountId) -> Result<Option<[u8; 16]>> {
    Ok(conn
        .query_row(
            "SELECT revision FROM ai_summary_purge WHERE account_id = ?1",
            [account.as_str()],
            |row| row.get(0),
        )
        .optional()?)
}

fn write_thread_summary(
    conn: &Connection,
    account: &AccountId,
    thread: &ThreadId,
    row: &CachedThreadSummary,
) -> Result<()> {
    if !valid_harness_id(&row.harness_id) {
        return Err(Error::Invalid("Invalid summary harness ID".into()));
    }
    let summary_json = serde_json::to_string(&row.summary)
        .map_err(|_| Error::Invalid("Could not store thread summary".into()))?;
    let saved = conn.execute(
        "INSERT INTO ai_thread_summaries
                 (account_id, thread_id, context_hash, harness_id, generated_unix, summary_json)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6 WHERE EXISTS (
                 SELECT 1 FROM messages WHERE account_id = ?1 AND thread_id = ?2
             )
             ON CONFLICT(account_id, thread_id) DO UPDATE SET
                 context_hash = excluded.context_hash, harness_id = excluded.harness_id,
                 generated_unix = excluded.generated_unix, summary_json = excluded.summary_json",
        params![
            account.as_str(),
            thread.as_str(),
            row.context_hash.as_slice(),
            row.harness_id,
            row.generated_unix,
            summary_json,
        ],
    )?;
    if saved == 0 {
        return Err(Error::UnknownThread);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_policy::{AiDenial, AiFeature, AiFeatureSettings, Locality};
    use crate::store::context::format_context_hash;
    use crate::{Account, BackendKind};
    use fell_api::ai::{CitedSummaryText, SummaryActionItem, SummaryCitation, ThreadSummary};

    fn account(id: &str) -> Account {
        Account {
            id: AccountId(id.into()),
            display_name: id.into(),
            email: format!("{id}@example.test"),
            backend_kind: BackendKind::Bridge,
        }
    }

    fn seed_thread(store: &Store, account: &AccountId, thread: &ThreadId) {
        insert_mail(store, account, thread, "message", 0);
    }

    fn insert_mail(store: &Store, account: &AccountId, thread: &ThreadId, id: &str, date: i64) {
        store
            .conn
            .execute(
                "INSERT INTO messages (account_id, message_id, remote_id, thread_id,
                references_header, from_email, subject, date_unix, snippet, body_text)
             VALUES (?1, ?2, ?2, ?3, '', 'ada@example.test', 'Lunch', ?4, '', 'Lunch details')",
                params![account.as_str(), id, thread.as_str(), date],
            )
            .unwrap();
    }

    fn example() -> CachedThreadSummary {
        CachedThreadSummary {
            context_hash: [7; 32],
            harness_id: "goose".into(),
            generated_unix: 123,
            summary: ThreadSummary {
                headline: "Lunch plans".into(),
                bullets: vec![CitedSummaryText {
                    text: "Ada suggested Tuesday.".into(),
                    citations: vec![SummaryCitation {
                        citation_key: "m1".into(),
                        message_id: fell_api::MessageId::new("message"),
                        thread_id: fell_api::ThreadId::new("thread"),
                    }],
                }],
                open_questions: vec!["Where to meet?".into()],
                action_items: vec![SummaryActionItem {
                    text: "Choose a place".into(),
                    owner_guess: None,
                }],
                background: None,
            },
        }
    }

    #[test]
    fn opening_an_older_store_adds_the_cache_and_persists_cited_summaries() {
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("mail.db");
        let account = account("work");
        let thread = ThreadId("thread".into());
        {
            let store = Store::open(&db).unwrap();
            store.upsert_account(&account).unwrap();
            seed_thread(&store, &account.id, &thread);
            store
                .conn
                .execute("DROP TABLE ai_thread_summaries", [])
                .unwrap();
        }
        let saved = example();
        {
            let store = Store::open(&db).unwrap();
            assert_eq!(
                store.cached_thread_summary(&account.id, &thread).unwrap(),
                None
            );
            write_thread_summary(&store.conn, &account.id, &thread, &saved).unwrap();
        }
        let store = Store::open(&db).unwrap();
        let read = store
            .cached_thread_summary(&account.id, &thread)
            .unwrap()
            .unwrap();
        assert_eq!(read, saved);
        assert!(!read.is_stale(saved.context_hash));
        assert!(read.is_stale([8; 32]));
        assert!(!format!("{read:?}").contains("Lunch"));
    }

    #[test]
    fn writes_and_purge_are_scoped_to_the_account_and_preserve_mail() {
        let store = Store::open_in_memory().unwrap();
        let work = account("work");
        let personal = account("personal");
        let thread = ThreadId("thread".into());
        store.upsert_account(&work).unwrap();
        store.testing_seed_legacy_account(&personal).unwrap();
        seed_thread(&store, &work.id, &thread);
        let saved = example();
        assert!(matches!(
            write_thread_summary(&store.conn, &personal.id, &thread, &saved),
            Err(Error::UnknownThread)
        ));
        write_thread_summary(&store.conn, &work.id, &thread, &saved).unwrap();
        assert_eq!(
            store.cached_thread_summary(&personal.id, &thread).unwrap(),
            None
        );
        seed_thread(&store, &personal.id, &thread);
        let mut replacement = saved.clone();
        replacement.context_hash = [8; 32];
        write_thread_summary(&store.conn, &personal.id, &thread, &saved).unwrap();
        write_thread_summary(&store.conn, &personal.id, &thread, &replacement).unwrap();
        assert_eq!(store.purge_thread_summaries(&work.id).unwrap(), 1);
        assert_eq!(
            store.cached_thread_summary(&work.id, &thread).unwrap(),
            None
        );
        assert!(store.has_thread(&work.id, &thread).unwrap());
        assert_eq!(
            store.cached_thread_summary(&personal.id, &thread).unwrap(),
            Some(replacement)
        );
    }

    #[test]
    fn cache_is_removed_when_the_last_message_moves_or_leaves() {
        let store = Store::open_in_memory().unwrap();
        let account = account("work");
        let original = ThreadId("thread".into());
        let moved = ThreadId("merged".into());
        store.upsert_account(&account).unwrap();
        seed_thread(&store, &account.id, &original);
        write_thread_summary(&store.conn, &account.id, &original, &example()).unwrap();
        store
            .conn
            .execute(
                "UPDATE messages SET thread_id = ?1 WHERE account_id = ?2 AND thread_id = ?3",
                params![moved.as_str(), account.id.as_str(), original.as_str()],
            )
            .unwrap();
        assert_eq!(
            store.cached_thread_summary(&account.id, &original).unwrap(),
            None
        );
        write_thread_summary(&store.conn, &account.id, &moved, &example()).unwrap();
        store
            .delete_message(&account.id, &crate::MessageId("message".into()))
            .unwrap();
        assert_eq!(
            store.cached_thread_summary(&account.id, &moved).unwrap(),
            None
        );
    }

    #[test]
    fn an_incompatible_cache_can_be_replaced() {
        let store = Store::open_in_memory().unwrap();
        let account = account("work");
        let thread = ThreadId("thread".into());
        store.upsert_account(&account).unwrap();
        seed_thread(&store, &account.id, &thread);
        let saved = example();
        write_thread_summary(&store.conn, &account.id, &thread, &saved).unwrap();
        store
            .conn
            .execute("UPDATE ai_thread_summaries SET summary_json = '{}'", [])
            .unwrap();
        assert_eq!(
            store.cached_thread_summary(&account.id, &thread).unwrap(),
            None
        );
        write_thread_summary(&store.conn, &account.id, &thread, &saved).unwrap();
        assert_eq!(
            store.cached_thread_summary(&account.id, &thread).unwrap(),
            Some(saved)
        );
    }

    #[test]
    fn preparation_checks_consent_and_harness_selection_before_loading_mail() {
        let store = Store::open_in_memory().unwrap();
        let account = account("work");
        let thread = ThreadId("thread".into());
        store.upsert_account(&account).unwrap();
        let denied = store
            .prepare_thread_summary(&account.id, &thread, false, Some("goose"), |_| {
                panic!("a disabled feature needs no harness lookup");
            })
            .unwrap();
        assert!(matches!(
            denied,
            SummaryPreparation::Denied(AiDenial::FeatureDisabled)
        ));

        let mut settings = AiFeatureSettings {
            enabled: true,
            harness_override: None,
        };
        store
            .set_ai_feature_settings(&account.id, AiFeature::Summary, &settings)
            .unwrap();
        let locality = |harness: &str| (harness == "goose").then_some(Locality::Local);
        let denied = store
            .prepare_thread_summary(&account.id, &thread, false, None, locality)
            .unwrap();
        assert!(matches!(
            denied,
            SummaryPreparation::Denied(AiDenial::NoHarness)
        ));

        settings.harness_override = Some("missing".into());
        store
            .set_ai_feature_settings(&account.id, AiFeature::Summary, &settings)
            .unwrap();
        let denied = store
            .prepare_thread_summary(&account.id, &thread, false, Some("goose"), locality)
            .unwrap();
        assert!(matches!(
            denied,
            SummaryPreparation::Denied(AiDenial::UnknownHarness)
        ));

        settings.harness_override = Some("goose".into());
        store
            .set_ai_feature_settings(&account.id, AiFeature::Summary, &settings)
            .unwrap();
        seed_thread(&store, &account.id, &thread);
        let SummaryPreparation::Generate(input) = store
            .prepare_thread_summary(&account.id, &thread, false, None, locality)
            .unwrap()
        else {
            panic!("summary should run with the chosen override");
        };
        assert_eq!(input.harness_id(), "goose");
        assert_eq!(input.panel_harness(), None);
        assert_eq!(input.locality(), Locality::Local);
    }

    #[test]
    fn preparation_reuses_current_cache_and_marks_it_stale_on_mail_changes() {
        let store = Store::open_in_memory().unwrap();
        let account = account("work");
        let thread = ThreadId("thread".into());
        let earlier = ThreadId("earlier".into());
        store.upsert_account(&account).unwrap();
        store
            .set_ai_feature_settings(
                &account.id,
                AiFeature::Summary,
                &AiFeatureSettings {
                    enabled: true,
                    harness_override: None,
                },
            )
            .unwrap();
        insert_mail(&store, &account.id, &thread, "message", 20);

        let prepare = |refresh| {
            store
                .prepare_thread_summary(&account.id, &thread, refresh, Some("goose"), |_| {
                    Some(Locality::Local)
                })
                .unwrap()
        };
        let SummaryPreparation::Generate(input) = prepare(false) else {
            panic!("cache is empty");
        };
        assert_eq!(input.account(), &account.id);
        assert_eq!(input.thread(), &thread);
        assert_eq!(input.panel_harness(), Some("goose"));
        let mut cached = example();
        cached.context_hash = input.context().content_hash();
        write_thread_summary(&store.conn, &account.id, &thread, &cached).unwrap();
        assert!(matches!(prepare(false), SummaryPreparation::Cached(row) if row == cached));
        assert!(matches!(prepare(true), SummaryPreparation::Generate(_)));
        let status = || {
            store
                .thread_summary_status(&account.id, &thread)
                .unwrap()
                .unwrap()
        };
        assert!(!status().stale);

        insert_mail(&store, &account.id, &earlier, "previous", 10);
        let stale = status();
        assert!(stale.stale);
        assert_eq!(stale.cached, cached);
        let SummaryPreparation::Generate(input) = prepare(false) else {
            panic!("related mail invalidates the cache");
        };
        assert_eq!(input.context().items[1].thread_id, earlier);
        cached.context_hash = input.context().content_hash();
        write_thread_summary(&store.conn, &account.id, &thread, &cached).unwrap();

        insert_mail(&store, &account.id, &thread, "new-reply", 30);
        assert!(status().stale);
        assert!(matches!(prepare(false), SummaryPreparation::Generate(_)));
        store
            .set_ai_feature_settings(
                &account.id,
                AiFeature::Summary,
                &AiFeatureSettings::default(),
            )
            .unwrap();
        assert_eq!(status().cached, cached);
    }

    #[test]
    fn recording_uses_the_original_citations_and_keeps_the_previous_summary_on_failure() {
        let store = Store::open_in_memory().unwrap();
        let account = account("work");
        let thread = ThreadId("thread".into());
        store.upsert_account(&account).unwrap();
        enable_summary(&store, &account.id);
        insert_mail(&store, &account.id, &thread, "original", 10);
        let original = prepare_run(&store, &account.id, &thread);
        let SummaryRecordOutcome::Saved(saved) = store
            .record_thread_summary(&original, valid_reply(&original), 20)
            .unwrap()
        else {
            panic!("the captured reply should be saved");
        };
        let citations = &saved.summary.bullets[0].citations;
        assert_eq!(citations.len(), 1);
        assert_eq!(citations[0].message_id.as_str(), "original");
        assert_eq!(saved.context_hash, original.context().content_hash());
        assert_eq!(saved.generated_unix, 20);
        assert!(
            store
                .record_thread_summary(&original, serde_json::json!({}), 21)
                .is_err()
        );
        assert_eq!(
            store
                .record_thread_summary_if_active(&original, valid_reply(&original), 22, || false)
                .unwrap(),
            SummaryRecordOutcome::Cancelled
        );
        assert_eq!(
            store.cached_thread_summary(&account.id, &thread).unwrap(),
            Some((*saved).clone())
        );
        insert_mail(&store, &account.id, &thread, "reply", 30);
        assert_eq!(
            store
                .record_thread_summary(&original, valid_reply(&original), 40)
                .unwrap(),
            SummaryRecordOutcome::ContextChanged
        );
        let status = store
            .thread_summary_status(&account.id, &thread)
            .unwrap()
            .unwrap();
        assert_eq!(status.cached, *saved);
        assert!(status.stale);
    }

    #[test]
    fn recording_checks_live_consent_and_does_not_repopulate_a_purged_cache() {
        let store = Store::open_in_memory().unwrap();
        let account = account("work");
        let thread = ThreadId("thread".into());
        store.upsert_account(&account).unwrap();
        enable_summary(&store, &account.id);
        seed_thread(&store, &account.id, &thread);
        let pending = prepare_run(&store, &account.id, &thread);
        store
            .set_ai_feature_settings(
                &account.id,
                AiFeature::Summary,
                &AiFeatureSettings::default(),
            )
            .unwrap();
        assert_eq!(
            store
                .record_thread_summary(&pending, valid_reply(&pending), 20)
                .unwrap(),
            SummaryRecordOutcome::PolicyChanged
        );
        enable_summary(&store, &account.id);
        assert_eq!(store.purge_thread_summaries(&account.id).unwrap(), 0);
        assert_eq!(
            store
                .record_thread_summary(&pending, valid_reply(&pending), 30)
                .unwrap(),
            SummaryRecordOutcome::Purged
        );
        assert!(
            store
                .cached_thread_summary(&account.id, &thread)
                .unwrap()
                .is_none()
        );

        let fresh = prepare_run(&store, &account.id, &thread);
        assert!(matches!(
            store
                .record_thread_summary(&fresh, valid_reply(&fresh), 40)
                .unwrap(),
            SummaryRecordOutcome::Saved(_)
        ));
    }

    #[test]
    fn recording_rejects_a_reply_for_a_recreated_account() {
        let store = Store::open_in_memory().unwrap();
        let account = account("work");
        let thread = ThreadId("thread".into());
        store.upsert_account(&account).unwrap();
        enable_summary(&store, &account.id);
        seed_thread(&store, &account.id, &thread);
        let pending = prepare_run(&store, &account.id, &thread);

        store
            .delete_message(&account.id, &crate::MessageId("message".into()))
            .unwrap();
        store
            .conn
            .execute("DELETE FROM accounts WHERE id = ?1", [account.id.as_str()])
            .unwrap();
        store.upsert_account(&account).unwrap();
        enable_summary(&store, &account.id);
        seed_thread(&store, &account.id, &thread);
        let fresh = prepare_run(&store, &account.id, &thread);
        assert_eq!(
            pending.context().content_hash(),
            fresh.context().content_hash()
        );
        assert_eq!(
            store
                .record_thread_summary(&pending, valid_reply(&pending), 20)
                .unwrap(),
            SummaryRecordOutcome::Purged
        );
        assert!(matches!(
            store
                .record_thread_summary(&fresh, valid_reply(&fresh), 30)
                .unwrap(),
            SummaryRecordOutcome::Saved(_)
        ));
    }

    fn enable_summary(store: &Store, account: &AccountId) {
        store
            .set_ai_feature_settings(
                account,
                AiFeature::Summary,
                &AiFeatureSettings {
                    enabled: true,
                    harness_override: None,
                },
            )
            .unwrap();
    }

    fn prepare_run(store: &Store, account: &AccountId, thread: &ThreadId) -> SummaryTaskInput {
        let SummaryPreparation::Generate(input) = store
            .prepare_thread_summary(account, thread, true, Some("goose"), |_| {
                Some(Locality::Local)
            })
            .unwrap()
        else {
            panic!("summary should run");
        };
        input
    }

    fn valid_reply(input: &SummaryTaskInput) -> Value {
        serde_json::json!({
            "context_hash": format_context_hash(input.context().content_hash()),
            "headline": "Lunch plans",
            "bullets": [{"text": "Lunch details", "citations": ["m1", "forged"]}],
            "open_questions": [],
            "action_items": [],
            "background": null,
        })
    }
}
