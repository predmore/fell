//! Persistent consent and daily reservations for background triage.

use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::ai_policy::AiFeature;
use crate::folders::FolderRole;
use crate::store::begin_immediate;
use crate::{AccountId, Error, ListFilter, ListKey, ListSource, Result, Store, ThreadId};

const BATCH_SIZE: usize = 10;
const DEFAULT_DAILY_LIMIT: u32 = 100;
const SECONDS_PER_DAY: i64 = 86_400;

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS triage_batch_settings (
    account_id TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
    enabled_since INTEGER,
    daily_limit INTEGER NOT NULL CHECK (daily_limit > 0)
);
CREATE TABLE IF NOT EXISTS triage_batch_reservations (
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    utc_day INTEGER NOT NULL,
    thread_digest BLOB NOT NULL CHECK (length(thread_digest) = 32),
    PRIMARY KEY (account_id, utc_day, thread_digest)
) WITHOUT ROWID;
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TriageBatchSettings {
    pub enabled: bool,
    pub daily_limit: u32,
}

impl Default for TriageBatchSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            daily_limit: DEFAULT_DAILY_LIMIT,
        }
    }
}

impl Store {
    pub fn triage_batch_settings(&self, account: &AccountId) -> Result<TriageBatchSettings> {
        Ok(self
            .connection()
            .query_row(
                "SELECT enabled_since IS NOT NULL, daily_limit
                 FROM triage_batch_settings WHERE account_id = ?1",
                [account.as_str()],
                |row| {
                    Ok(TriageBatchSettings {
                        enabled: row.get(0)?,
                        daily_limit: row.get(1)?,
                    })
                },
            )
            .optional()?
            .unwrap_or_default())
    }

    pub fn set_triage_batch_settings(
        &self,
        account: &AccountId,
        settings: TriageBatchSettings,
        now_unix: i64,
    ) -> Result<()> {
        if settings.daily_limit == 0 {
            return Err(Error::Invalid("Triage daily limit must be positive".into()));
        }
        let tx = begin_immediate(self.connection())?;
        crate::agent::require_account(&tx, account)?;
        tx.execute(
            "INSERT INTO triage_batch_settings (account_id, enabled_since, daily_limit)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(account_id) DO UPDATE SET
                 enabled_since = CASE WHEN excluded.enabled_since IS NOT NULL THEN
                     coalesce(triage_batch_settings.enabled_since, excluded.enabled_since) END,
                 daily_limit = excluded.daily_limit",
            params![
                account.as_str(),
                settings.enabled.then_some(now_unix),
                settings.daily_limit
            ],
        )?;
        tx.commit()?;
        self.seal_private_files()
    }

    /// Reserve up to ten new unread Inbox threads for the account. The runner
    /// checks connectivity, power mode and the selected harness before claiming
    /// work, and rechecks consent before launching each task.
    ///
    /// A reservation spends budget for this UTC day even if the task fails or
    /// is cancelled. Each thread can be reserved once per account and UTC day.
    pub fn reserve_triage_batch(
        &self,
        account: &AccountId,
        now_unix: i64,
    ) -> Result<Vec<ThreadId>> {
        let tx = begin_immediate(self.connection())?;
        let settings = tx
            .query_row(
                "SELECT enabled_since, daily_limit FROM triage_batch_settings
                 WHERE account_id = ?1 AND enabled_since IS NOT NULL",
                [account.as_str()],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, u32>(1)?)),
            )
            .optional()?;
        let Some((since, daily_limit)) = settings else {
            return Ok(Vec::new());
        };
        if !self
            .ai_feature_settings(account, AiFeature::Triage)?
            .enabled
        {
            return Ok(Vec::new());
        }

        let day = now_unix.div_euclid(SECONDS_PER_DAY);
        let (latest_day, spent) = tx.query_row(
            "SELECT max(utc_day), count(*) FILTER (WHERE utc_day = ?2)
             FROM triage_batch_reservations WHERE account_id = ?1",
            params![account.as_str(), day],
            |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, u32>(1)?)),
        )?;
        let limit = BATCH_SIZE.min(daily_limit.saturating_sub(spent) as usize);
        if limit == 0 || latest_day.is_some_and(|latest| latest > day) {
            return Ok(Vec::new());
        }

        let roles = self.folder_roles(account)?;
        let source = ListSource::Folder(roles.name(FolderRole::Inbox));
        let filter = ListFilter {
            unread_only: true,
            since: Some(since),
        };
        let mut threads = Vec::with_capacity(limit);
        let mut after = None;
        while threads.len() < limit {
            let page = self.thread_list(account, source, &filter, after.as_ref(), 32)?;
            after = page.threads.last().map(ListKey::of);
            for row in page.threads {
                let thread = row.thread_id;
                let digest = Sha256::digest(thread.as_str().as_bytes());
                let inserted = tx.execute(
                    "INSERT INTO triage_batch_reservations (account_id, utc_day, thread_digest)
                     SELECT ?1, ?2, ?3 WHERE NOT EXISTS (
                         SELECT 1 FROM current_triage_suggestions
                         WHERE account_id = ?1 AND thread_id = ?4
                           AND (status = 'pending' OR details IS NOT NULL)
                     )
                     ON CONFLICT(account_id, utc_day, thread_digest) DO NOTHING",
                    params![account.as_str(), day, &digest[..], thread.as_str()],
                )?;
                if inserted == 1 {
                    threads.push(thread);
                    if threads.len() == limit {
                        break;
                    }
                }
            }
            if !page.more {
                break;
            }
        }
        if !threads.is_empty() && latest_day.is_some_and(|latest| latest < day) {
            tx.execute(
                "DELETE FROM triage_batch_reservations WHERE account_id = ?1 AND utc_day < ?2",
                params![account.as_str(), day],
            )?;
        }
        tx.commit()?;
        Ok(threads)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_policy::AiFeatureSettings;
    use crate::triage_suggestions::{TriageCategory, TriageClassification, TriagePriority};

    fn seed_account(store: &Store, name: &str) -> AccountId {
        store
            .connection()
            .execute(
                "INSERT INTO accounts VALUES (?1, ?1, ?1 || '@example.test', 'bridge')",
                [name],
            )
            .unwrap();
        AccountId(name.into())
    }

    fn allow_triage(store: &Store, account: &AccountId, enabled: bool) {
        store
            .set_ai_feature_settings(
                account,
                AiFeature::Triage,
                &AiFeatureSettings {
                    enabled,
                    ..Default::default()
                },
            )
            .unwrap();
    }

    fn message(
        store: &Store,
        account: &AccountId,
        id: &str,
        folder: &str,
        date: i64,
        unread: bool,
    ) {
        store
            .connection()
            .execute(
                "INSERT INTO messages (
                    account_id, message_id, remote_id, thread_id, references_header,
                    from_email, subject, date_unix, snippet, folders, unread
                 ) VALUES (?1, ?2, ?2, ?2, '', 'sender@example.test', 'Notes', ?3, '', ?4, ?5)",
                params![account.as_str(), id, date, folder, unread],
            )
            .unwrap();
    }

    #[test]
    fn background_triage_needs_both_consents_and_claims_only_new_unread_inbox_threads() {
        let store = Store::open_in_memory().unwrap();
        let account = seed_account(&store, "work");
        let other = seed_account(&store, "personal");
        let defaults = store.triage_batch_settings(&account).unwrap();
        assert!(!defaults.enabled);
        assert_eq!(defaults.daily_limit, 100);

        let settings = TriageBatchSettings {
            enabled: true,
            ..defaults
        };
        for (id, folder, date, unread) in [
            ("read", "INBOX", 109, false),
            ("archived", "Archive", 108, true),
            ("pending", "INBOX", 107, true),
            ("eligible", "INBOX", 102, true),
            ("old", "INBOX", 99, true),
        ] {
            message(&store, &account, id, folder, date, unread);
        }
        message(&store, &other, "foreign", "INBOX", 103, true);
        let snapshot = store
            .triage_snapshot(&account, &ThreadId("pending".into()))
            .unwrap()
            .unwrap();
        store
            .record_triage_classification(
                &snapshot,
                TriageClassification {
                    category: TriageCategory::Work,
                    priority: TriagePriority::Normal,
                    needs_reply: false,
                },
                "fixture",
                109,
            )
            .unwrap();

        allow_triage(&store, &account, true);
        assert!(
            store
                .reserve_triage_batch(&account, 110)
                .unwrap()
                .is_empty()
        );
        allow_triage(&store, &account, false);
        store
            .set_triage_batch_settings(&account, settings, 100)
            .unwrap();
        assert!(
            store
                .reserve_triage_batch(&account, 110)
                .unwrap()
                .is_empty()
        );
        allow_triage(&store, &account, true);
        store
            .set_triage_batch_settings(&account, settings, 110)
            .unwrap();
        assert_eq!(store.triage_batch_settings(&account).unwrap(), settings);
        assert_eq!(store.triage_batch_settings(&other).unwrap(), defaults);
        assert_eq!(
            store.reserve_triage_batch(&account, 110).unwrap(),
            [ThreadId("eligible".into())]
        );
        assert!(
            store
                .reserve_triage_batch(&account, 110)
                .unwrap()
                .is_empty()
        );

        store
            .set_triage_batch_settings(&account, defaults, 111)
            .unwrap();
        message(&store, &account, "second", "INBOX", 112, true);
        assert!(
            store
                .reserve_triage_batch(&account, 112)
                .unwrap()
                .is_empty()
        );
        store
            .set_triage_batch_settings(&account, settings, 113)
            .unwrap();
        assert!(
            store
                .reserve_triage_batch(&account, 113)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn reservations_share_the_utc_cap_across_connections_and_keep_the_batch_small() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("mail.db");
        let store = Store::open(&db).unwrap();
        let account = seed_account(&store, "work");
        allow_triage(&store, &account, true);
        store
            .set_triage_batch_settings(
                &account,
                TriageBatchSettings {
                    enabled: true,
                    daily_limit: 12,
                },
                100,
            )
            .unwrap();
        for n in 0..15 {
            message(
                &store,
                &account,
                &format!("thread-{n}"),
                "INBOX",
                101 + n,
                true,
            );
        }

        let peer = Store::open(&db).unwrap();
        let before_midnight = SECONDS_PER_DAY - 1;
        let first = store
            .reserve_triage_batch(&account, before_midnight)
            .unwrap();
        let second = peer
            .reserve_triage_batch(&account, before_midnight)
            .unwrap();
        assert_eq!(first.len(), 10);
        assert_eq!(second.len(), 2);
        assert!(second.iter().all(|thread| !first.contains(thread)));
        assert!(
            store
                .reserve_triage_batch(&account, before_midnight)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            peer.reserve_triage_batch(&account, SECONDS_PER_DAY)
                .unwrap(),
            first
        );
        assert!(
            store
                .reserve_triage_batch(&account, before_midnight)
                .unwrap()
                .is_empty()
        );
    }
}
