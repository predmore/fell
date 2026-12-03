//! Persistent consent and daily reservations for background triage.

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::ai_policy::AiFeature;
use crate::folders::FolderRole;
use crate::store::{
    begin_immediate, listed_folder_roles, untriaged_folder_thread, untriaged_folder_threads,
};
use crate::{AccountId, Error, Result, Store, ThreadId};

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

pub(crate) fn disable_triage_batch(conn: &Connection, account: &AccountId) -> Result<()> {
    conn.execute(
        "UPDATE triage_batch_settings SET enabled_since = NULL WHERE account_id = ?1",
        [account.as_str()],
    )?;
    Ok(())
}

fn thread_digest(thread: &ThreadId) -> [u8; 32] {
    Sha256::digest(thread.as_str().as_bytes()).into()
}

fn inbox_name(conn: &Connection, account: &AccountId) -> Result<String> {
    let roles = listed_folder_roles(conn, account)?.unwrap_or_default();
    Ok(roles.name(FolderRole::Inbox).to_owned())
}

/// Crossing back over midnight keeps the newer day's budget. A date more
/// than one day ahead might come from a bad system clock.
fn quota_day(conn: &Connection, account: &AccountId, observed_day: i64) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT coalesce(max(utc_day), ?2) FROM triage_batch_reservations
         WHERE account_id = ?1 AND utc_day BETWEEN ?2 AND ?3",
        params![account.as_str(), observed_day, observed_day + 1],
        |row| row.get(0),
    )?)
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
        if settings.enabled
            && !self
                .ai_feature_settings(account, AiFeature::Triage)?
                .enabled
        {
            return Err(Error::Invalid(
                "Enable AI triage to use background triage".into(),
            ));
        }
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
    /// A reservation spends budget even if the task fails or is cancelled.
    /// Each thread can be reserved once per account and UTC quota day.
    /// The runner must start reserved tasks within the UTC day of this call.
    pub fn reserve_triage_batch(
        &self,
        account: &AccountId,
        now_unix: i64,
    ) -> Result<Vec<ThreadId>> {
        let read = self.connection().unchecked_transaction()?;
        let Some((since, daily_limit)) = self.active_triage_batch(account)? else {
            return Ok(Vec::new());
        };
        // Either clock reading could be wrong. A reservation cannot expand
        // the user's opt-in to earlier mail on the strength of a clock change.
        if since > now_unix {
            if since.saturating_sub(now_unix) > SECONDS_PER_DAY {
                return Err(Error::Invalid(
                    "Background triage opt-in is dated ahead of the system clock".into(),
                ));
            }
            return Ok(Vec::new());
        }
        let observed_day = now_unix.div_euclid(SECONDS_PER_DAY);
        let day = quota_day(&read, account, observed_day)?;
        let reserved = read
            .prepare_cached(
                "SELECT thread_digest FROM triage_batch_reservations
                 WHERE account_id = ?1 AND utc_day = ?2",
            )?
            .query_map(params![account.as_str(), day], |row| {
                row.get::<_, Vec<u8>>(0)
            })?
            .collect::<rusqlite::Result<HashSet<_>>>()?;
        let limit = BATCH_SIZE.min(daily_limit.saturating_sub(reserved.len()));
        let threads = if limit == 0 {
            Vec::new()
        } else {
            untriaged_folder_threads(
                &read,
                account,
                &inbox_name(&read, account)?,
                since,
                limit + reserved.len(),
            )?
            .into_iter()
            .filter(|thread| !reserved.contains(thread_digest(thread).as_slice()))
            .take(limit)
            .collect()
        };
        read.commit()?;
        if threads.is_empty() {
            return Ok(threads);
        }
        self.commit_triage_batch(account, observed_day, since, threads)
    }

    fn active_triage_batch(&self, account: &AccountId) -> Result<Option<(i64, usize)>> {
        let settings = self
            .connection()
            .query_row(
                "SELECT enabled_since, daily_limit FROM triage_batch_settings
                 WHERE account_id = ?1 AND enabled_since IS NOT NULL",
                [account.as_str()],
                |row| Ok((row.get(0)?, row.get::<_, u32>(1)? as usize)),
            )
            .optional()?;
        if settings.is_some()
            && !self
                .ai_feature_settings(account, AiFeature::Triage)?
                .enabled
        {
            return Ok(None);
        }
        Ok(settings)
    }

    fn commit_triage_batch(
        &self,
        account: &AccountId,
        observed_day: i64,
        since: i64,
        candidates: Vec<ThreadId>,
    ) -> Result<Vec<ThreadId>> {
        let tx = begin_immediate(self.connection())?;
        let Some((current_since, daily_limit)) = self.active_triage_batch(account)? else {
            return Ok(Vec::new());
        };
        if since != current_since {
            return Ok(Vec::new());
        }
        let day = quota_day(&tx, account, observed_day)?;
        let spent = tx.query_row(
            "SELECT count(*) FROM triage_batch_reservations WHERE account_id = ?1 AND utc_day = ?2",
            params![account.as_str(), day],
            |row| row.get::<_, u32>(0),
        )? as usize;
        let limit = BATCH_SIZE.min(daily_limit.saturating_sub(spent));
        let inbox = inbox_name(&tx, account)?;
        let mut threads = Vec::new();
        for thread in candidates {
            if threads.len() == limit {
                break;
            }
            if !untriaged_folder_thread(&tx, account, &inbox, since, &thread)? {
                continue;
            }
            let written = tx.execute(
                "INSERT INTO triage_batch_reservations (account_id, utc_day, thread_digest)
                 VALUES (?1, ?2, ?3) ON CONFLICT(account_id, utc_day, thread_digest) DO NOTHING",
                params![account.as_str(), day, thread_digest(&thread).as_slice()],
            )?;
            if written == 1 {
                threads.push(thread);
            }
        }
        if !threads.is_empty() {
            // Preserve yesterday's budget across a small backward step.
            tx.execute(
                "DELETE FROM triage_batch_reservations
                 WHERE account_id = ?1 AND (utc_day < ?2 OR utc_day > ?3)",
                params![account.as_str(), day - 1, day + 1],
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
            ("changed", "INBOX", 106, true),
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
        assert!(
            store
                .set_triage_batch_settings(&account, settings, 100)
                .is_err()
        );
        assert!(
            store
                .reserve_triage_batch(&account, 110)
                .unwrap()
                .is_empty()
        );
        allow_triage(&store, &account, true);
        store
            .set_triage_batch_settings(&account, settings, 100)
            .unwrap();
        store
            .set_triage_batch_settings(&account, settings, 110)
            .unwrap();
        assert_eq!(store.triage_batch_settings(&account).unwrap(), settings);
        assert_eq!(store.triage_batch_settings(&other).unwrap(), defaults);
        store.connection().execute(
            "UPDATE messages SET unread = 0 WHERE account_id = 'work' AND message_id = 'changed'",
            [],
        ).unwrap();
        message(&store, &account, "new", "INBOX", 110, true);
        assert_eq!(
            store.reserve_triage_batch(&account, 110).unwrap(),
            [ThreadId("new".into()), ThreadId("eligible".into())]
        );
        assert!(
            store
                .reserve_triage_batch(&account, 110)
                .unwrap()
                .is_empty()
        );

        allow_triage(&store, &account, false);
        assert_eq!(store.triage_batch_settings(&account).unwrap(), defaults);
        message(&store, &account, "second", "INBOX", 112, true);
        assert!(
            store
                .reserve_triage_batch(&account, 112)
                .unwrap()
                .is_empty()
        );
        allow_triage(&store, &account, true);
        assert!(!store.triage_batch_settings(&account).unwrap().enabled);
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
        assert_eq!(
            store
                .reserve_triage_batch(&account, before_midnight)
                .unwrap(),
            second
        );
        assert!(
            store
                .reserve_triage_batch(&account, SECONDS_PER_DAY)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .reserve_triage_batch(&account, 400 * SECONDS_PER_DAY)
                .unwrap(),
            first
        );
        assert_eq!(
            peer.reserve_triage_batch(&account, SECONDS_PER_DAY)
                .unwrap(),
            first
        );
    }

    #[test]
    fn a_midnight_clock_rollback_does_not_open_an_unused_previous_day_budget() {
        let store = Store::open_in_memory().unwrap();
        let account = seed_account(&store, "work");
        allow_triage(&store, &account, true);
        store
            .set_triage_batch_settings(
                &account,
                TriageBatchSettings {
                    enabled: true,
                    daily_limit: 1,
                },
                100,
            )
            .unwrap();
        message(&store, &account, "latest", "INBOX", 102, true);
        message(&store, &account, "older", "INBOX", 101, true);

        assert_eq!(
            store
                .reserve_triage_batch(&account, SECONDS_PER_DAY)
                .unwrap(),
            [ThreadId("latest".into())]
        );
        assert!(
            store
                .reserve_triage_batch(&account, SECONDS_PER_DAY - 1)
                .unwrap()
                .is_empty()
        );
        // A candidate selected before midnight might reach the write
        // transaction after another connection uses the new day's budget.
        assert!(
            store
                .commit_triage_batch(&account, 0, 100, vec![ThreadId("older".into())])
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .reserve_triage_batch(&account, 2 * SECONDS_PER_DAY)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn a_clock_rollback_cannot_extend_consent_to_older_unread_mail() {
        let store = Store::open_in_memory().unwrap();
        let account = seed_account(&store, "work");
        allow_triage(&store, &account, true);
        let opted_in = 30 * SECONDS_PER_DAY;
        store
            .set_triage_batch_settings(
                &account,
                TriageBatchSettings {
                    enabled: true,
                    ..Default::default()
                },
                opted_in,
            )
            .unwrap();

        message(
            &store,
            &account,
            "backlog",
            "INBOX",
            5 * SECONDS_PER_DAY,
            true,
        );
        assert_eq!(
            store.reserve_triage_batch(&account, opted_in - 60).unwrap(),
            []
        );
        assert!(matches!(
            store.reserve_triage_batch(&account, 0),
            Err(Error::Invalid(_))
        ));
        assert_eq!(
            store.active_triage_batch(&account).unwrap(),
            Some((opted_in, 100))
        );
        message(&store, &account, "new", "INBOX", opted_in + 1, true);
        assert_eq!(
            store.reserve_triage_batch(&account, opted_in + 2).unwrap(),
            [ThreadId("new".into())]
        );
    }

    #[test]
    fn reserving_candidates_rechecks_current_mail_proposals_and_quota() {
        let store = Store::open_in_memory().unwrap();
        let account = seed_account(&store, "work");
        allow_triage(&store, &account, true);
        store
            .set_triage_batch_settings(
                &account,
                TriageBatchSettings {
                    enabled: true,
                    daily_limit: 2,
                },
                100,
            )
            .unwrap();
        for id in ["read", "moved", "proposed", "claimed", "fresh", "over-cap"] {
            message(&store, &account, id, "INBOX", 101, true);
        }
        let claimed = ThreadId("claimed".into());
        assert_eq!(
            store
                .commit_triage_batch(&account, 0, 100, vec![claimed.clone()])
                .unwrap(),
            [claimed]
        );
        let snapshot = store
            .triage_snapshot(&account, &ThreadId("proposed".into()))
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
                102,
            )
            .unwrap();
        store.connection().execute_batch(
            "UPDATE messages SET unread = 0 WHERE account_id = 'work' AND message_id = 'read';
             UPDATE messages SET folders = 'Archive' WHERE account_id = 'work' AND message_id = 'moved';",
        ).unwrap();

        let candidates = ["read", "moved", "proposed", "claimed", "fresh", "over-cap"]
            .into_iter()
            .map(|id| ThreadId(id.into()))
            .collect();
        assert_eq!(
            store
                .commit_triage_batch(&account, 0, 100, candidates)
                .unwrap(),
            [ThreadId("fresh".into())]
        );
    }
}
