//! What each account's AI tasks sent to a harness, and deleting AI data.
//!
//! The ledger records when a task handed mail to a harness: the feature, the
//! harness, whether it is local or remote, and how many messages went with it.
//! It never copies subjects, addresses or bodies.

use fell_api::ai::valid_harness_id;
use rusqlite::params;

use crate::ai_policy::{AiFeature, Locality};
use crate::store::begin_immediate;
use crate::{AccountId, Error, Result, Store};

/// Rows kept per account. Older rows are dropped as new tasks start.
const KEEP_PER_ACCOUNT: i64 = 500;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS ai_task_ledger (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    sent_unix INTEGER NOT NULL,
    feature TEXT NOT NULL,
    harness_id TEXT NOT NULL,
    locality TEXT NOT NULL CHECK (locality IN ('local', 'remote')),
    message_count INTEGER NOT NULL CHECK (message_count >= 0)
);
CREATE INDEX IF NOT EXISTS ai_task_ledger_account ON ai_task_ledger(account_id, id DESC);
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiLedgerEntry {
    pub sent_unix: i64,
    pub feature: AiFeature,
    pub harness_id: String,
    pub locality: Locality,
    pub message_count: u32,
}

/// What `purge_ai_data` removed for one account.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AiPurge {
    pub summaries: usize,
    pub triage_suggestions: usize,
    pub ledger_entries: usize,
    /// Remote embedding runs from the account's ledger.
    pub remote_embedding_runs: usize,
}

impl AiPurge {
    pub fn total(self) -> usize {
        self.summaries + self.triage_suggestions + self.ledger_entries + self.remote_embedding_runs
    }
}

fn locality_str(locality: Locality) -> &'static str {
    match locality {
        Locality::Local => "local",
        Locality::Remote => "remote",
    }
}

fn parse_feature(raw: &str) -> Option<AiFeature> {
    AiFeature::ALL
        .into_iter()
        .find(|feature| feature.as_str() == raw)
}

impl Store {
    /// Note that a task is about to hand mail to a harness.
    pub fn record_ai_task(&self, account: &AccountId, entry: &AiLedgerEntry) -> Result<()> {
        if !valid_harness_id(&entry.harness_id) {
            return Err(Error::Invalid("Invalid harness ID".into()));
        }
        let tx = begin_immediate(&self.conn)?;
        crate::agent::require_account(&tx, account)?;
        tx.execute(
            "INSERT INTO ai_task_ledger
                 (account_id, sent_unix, feature, harness_id, locality, message_count)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                account.as_str(),
                entry.sent_unix,
                entry.feature.as_str(),
                entry.harness_id,
                locality_str(entry.locality),
                entry.message_count,
            ],
        )?;
        tx.execute(
            "DELETE FROM ai_task_ledger WHERE account_id = ?1 AND id NOT IN (
                 SELECT id FROM ai_task_ledger WHERE account_id = ?1
                 ORDER BY id DESC LIMIT ?2
             )",
            params![account.as_str(), KEEP_PER_ACCOUNT],
        )?;
        self.seal_private_files()?;
        tx.commit()?;
        Ok(())
    }

    /// The account's ledger, newest first.
    pub fn ai_task_ledger(&self, account: &AccountId, limit: usize) -> Result<Vec<AiLedgerEntry>> {
        // Skip rows from a newer Fell before the limit, so they can't hide older ones.
        let known = AiFeature::ALL.map(AiFeature::as_str).join(",");
        let mut stmt = self.conn.prepare_cached(
            "SELECT sent_unix, feature, harness_id, locality, message_count
             FROM ai_task_ledger
             WHERE account_id = ?1
               AND instr(',' || ?3 || ',', ',' || feature || ',') > 0
             ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(
            params![
                account.as_str(),
                i64::try_from(limit).unwrap_or(i64::MAX),
                known
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, u32>(4)?,
                ))
            },
        )?;
        let mut entries = Vec::new();
        for row in rows {
            let (sent_unix, feature, harness_id, locality, message_count) = row?;
            let Some(feature) = parse_feature(&feature) else {
                continue;
            };
            entries.push(AiLedgerEntry {
                sent_unix,
                feature,
                harness_id,
                locality: if locality == "local" {
                    Locality::Local
                } else {
                    Locality::Remote
                },
                message_count,
            });
        }
        Ok(entries)
    }

    /// Delete everything AI tasks produced for one account: saved summaries,
    /// triage suggestions and the ledger. Consent settings stay as they are,
    /// and summaries already running for this account are not saved.
    pub fn purge_ai_data(&self, account: &AccountId) -> Result<AiPurge> {
        let tx = begin_immediate(&self.conn)?;
        let summaries = crate::thread_summary::purge_summaries(&tx, account)?;
        // Resolutions cascade; undoing an accepted action still undoes the mail change.
        let triage_suggestions = tx.execute(
            "DELETE FROM triage_suggestions WHERE account_id = ?1",
            [account.as_str()],
        )?;
        let ledger_entries = tx.execute(
            "DELETE FROM ai_task_ledger WHERE account_id = ?1",
            [account.as_str()],
        )?;
        let remote_embedding_runs = tx.execute(
            "DELETE FROM embedding_remote_ledger WHERE account_id = ?1",
            [account.as_str()],
        )?;
        self.seal_private_files()?;
        tx.commit()?;
        Ok(AiPurge {
            summaries,
            triage_suggestions,
            ledger_entries,
            remote_embedding_runs,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Account, BackendKind};

    fn account(id: &str) -> Account {
        Account {
            id: AccountId(id.into()),
            display_name: id.into(),
            email: format!("{id}@example.test"),
            backend_kind: BackendKind::Bridge,
        }
    }

    fn entry(sent_unix: i64, feature: AiFeature) -> AiLedgerEntry {
        AiLedgerEntry {
            sent_unix,
            feature,
            harness_id: "codex".into(),
            locality: Locality::Remote,
            message_count: 3,
        }
    }

    #[test]
    fn the_ledger_is_newest_first_per_account_and_survives_reopening() {
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("mail.db");
        let work = account("work");
        let home = account("home");
        {
            let store = Store::open(&db).unwrap();
            assert!(matches!(
                store.record_ai_task(&work.id, &entry(1, AiFeature::Summary)),
                Err(Error::UnknownAccount(_))
            ));
            store.upsert_account(&work).unwrap();
            store.testing_seed_legacy_account(&home).unwrap();
            store
                .record_ai_task(&work.id, &entry(10, AiFeature::Summary))
                .unwrap();
            let mut local = entry(20, AiFeature::Triage);
            local.harness_id = "goose".into();
            local.locality = Locality::Local;
            local.message_count = 1;
            store.record_ai_task(&work.id, &local).unwrap();
            store
                .record_ai_task(&home.id, &entry(30, AiFeature::Ask))
                .unwrap();
            let mut invalid = entry(40, AiFeature::Ask);
            invalid.harness_id = "https://example.test".into();
            assert!(matches!(
                store.record_ai_task(&work.id, &invalid),
                Err(Error::Invalid(_))
            ));
        }
        let store = Store::open(&db).unwrap();
        let ledger = store.ai_task_ledger(&work.id, 10).unwrap();
        assert_eq!(
            ledger
                .iter()
                .map(|e| (e.sent_unix, e.feature, e.harness_id.as_str(), e.locality))
                .collect::<Vec<_>>(),
            [
                (20, AiFeature::Triage, "goose", Locality::Local),
                (10, AiFeature::Summary, "codex", Locality::Remote),
            ]
        );
        assert_eq!(ledger[0].message_count, 1);
        assert_eq!(store.ai_task_ledger(&work.id, 1).unwrap().len(), 1);
        assert_eq!(store.ai_task_ledger(&home.id, 10).unwrap().len(), 1);
    }

    #[test]
    fn the_ledger_keeps_only_recent_rows() {
        let store = Store::open_in_memory().unwrap();
        let work = account("work");
        store.upsert_account(&work).unwrap();
        for sent in 0..KEEP_PER_ACCOUNT + 5 {
            store
                .record_ai_task(&work.id, &entry(sent, AiFeature::Summary))
                .unwrap();
        }
        let ledger = store.ai_task_ledger(&work.id, usize::MAX).unwrap();
        assert_eq!(ledger.len() as i64, KEEP_PER_ACCOUNT);
        assert_eq!(ledger[0].sent_unix, KEEP_PER_ACCOUNT + 4);
        assert_eq!(ledger.last().unwrap().sent_unix, 5);
    }

    #[test]
    fn rows_from_a_newer_fell_do_not_hide_older_ones() {
        let store = Store::open_in_memory().unwrap();
        let work = account("work");
        store.upsert_account(&work).unwrap();
        store
            .record_ai_task(&work.id, &entry(1, AiFeature::Summary))
            .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO ai_task_ledger
                 (account_id, sent_unix, feature, harness_id, locality, message_count)
                 VALUES (?1, 2, 'future_feature', 'codex', 'remote', 1)",
                [work.id.as_str()],
            )
            .unwrap();
        let ledger = store.ai_task_ledger(&work.id, 1).unwrap();
        assert_eq!(ledger.len(), 1);
        assert_eq!(ledger[0].sent_unix, 1);
    }

    #[test]
    fn a_triage_result_captured_before_a_purge_is_dropped() {
        use crate::triage_suggestions::{TriageCategory, TriageClassification, TriagePriority};
        let store = Store::open_in_memory().unwrap();
        let work = account("work");
        store.upsert_account(&work).unwrap();
        store
            .conn
            .execute(
                "INSERT INTO messages (
                     account_id, message_id, remote_id, thread_id, references_header,
                     from_email, subject, date_unix, snippet, folders
                 ) VALUES (?1, 'm1', 'm1', 't1', '', 'sender@example.test', 'Notes', 100, '', 'INBOX')",
                [work.id.as_str()],
            )
            .unwrap();
        let thread = crate::ThreadId("t1".into());
        let classification = TriageClassification {
            category: TriageCategory::Work,
            priority: TriagePriority::Normal,
            needs_reply: false,
        };
        let before = store.triage_snapshot(&work.id, &thread).unwrap().unwrap();
        store.purge_ai_data(&work.id).unwrap();
        assert_eq!(
            store
                .record_triage_classification(&before, classification, "codex", 1)
                .unwrap(),
            None
        );
        let after = store.triage_snapshot(&work.id, &thread).unwrap().unwrap();
        assert!(
            store
                .record_triage_classification(&after, classification, "codex", 2)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn purging_removes_one_accounts_ai_data_and_keeps_consent() {
        let store = Store::open_in_memory().unwrap();
        let work = account("work");
        let home = account("home");
        store.upsert_account(&work).unwrap();
        store.testing_seed_legacy_account(&home).unwrap();
        let enabled = crate::ai_policy::AiFeatureSettings {
            enabled: true,
            harness_override: None,
        };
        store
            .set_ai_feature_settings(&work.id, AiFeature::Summary, &enabled)
            .unwrap();
        for id in [&work.id, &home.id] {
            store
                .record_ai_task(id, &entry(1, AiFeature::Summary))
                .unwrap();
            store
                .record_ai_task(id, &entry(2, AiFeature::Triage))
                .unwrap();
            for (n, thread) in ["t1", "t2"].into_iter().enumerate() {
                store
                    .conn
                    .execute(
                        "INSERT INTO ai_thread_summaries
                     (account_id, thread_id, context_hash, harness_id, generated_unix, summary_json)
                     VALUES (?1, ?2, zeroblob(32), 'codex', 1, '{}')",
                        params![id.as_str(), thread],
                    )
                    .unwrap();
                store
                    .conn
                    .execute(
                        "INSERT INTO triage_suggestions
                     (account_id, thread_id, message_set_hash, category, priority,
                      needs_reply, harness, created_unix)
                     VALUES (?1, ?2, zeroblob(32), 'work', 'normal', 0, 'codex', ?3)",
                        params![id.as_str(), thread, n as i64],
                    )
                    .unwrap();
            }
        }
        let revision = |id: &AccountId| -> Vec<u8> {
            store
                .conn
                .query_row(
                    "SELECT revision FROM ai_summary_purge WHERE account_id = ?1",
                    [id.as_str()],
                    |row| row.get(0),
                )
                .unwrap()
        };
        let before = revision(&work.id);

        let purged = store.purge_ai_data(&work.id).unwrap();
        assert_eq!(
            purged,
            AiPurge {
                summaries: 2,
                triage_suggestions: 2,
                ledger_entries: 2,
                remote_embedding_runs: 0,
            }
        );
        assert_eq!(purged.total(), 6);
        // A summary that was running when the user purged must not be saved.
        assert_ne!(revision(&work.id), before);
        assert!(store.ai_task_ledger(&work.id, 10).unwrap().is_empty());
        let count = |table: &str, id: &AccountId| -> i64 {
            store
                .conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE account_id = ?1"),
                    [id.as_str()],
                    |row| row.get(0),
                )
                .unwrap()
        };
        assert_eq!(count("ai_thread_summaries", &work.id), 0);
        assert_eq!(count("triage_suggestions", &work.id), 0);
        assert_eq!(count("ai_thread_summaries", &home.id), 2);
        assert_eq!(count("triage_suggestions", &home.id), 2);
        assert_eq!(store.ai_task_ledger(&home.id, 10).unwrap().len(), 2);
        assert_eq!(
            store
                .ai_feature_settings(&work.id, AiFeature::Summary)
                .unwrap(),
            enabled
        );
        assert_eq!(store.purge_ai_data(&work.id).unwrap().total(), 0);
    }
}
