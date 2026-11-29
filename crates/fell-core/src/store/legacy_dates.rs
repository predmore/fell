//! Recover the date source of mail already collapsed before it was recorded.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params};

use crate::backend::{FetchedCopyDate, MailBackend};
use crate::{AccountId, MessageId, RemoteId, Result};

use super::Store;

const SCAN_ROWS: i64 = 2_048;
const JOB_BATCH: i64 = 256;
const COPY_BATCH: usize = 512;
const RETRY_SECONDS: i64 = 5 * 60;

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS legacy_date_scan_v1 (
    account_id TEXT PRIMARY KEY,
    cursor INTEGER NOT NULL,
    FOREIGN KEY (account_id) REFERENCES accounts(id) ON DELETE CASCADE
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS legacy_date_pending (
    account_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    retry_after INTEGER NOT NULL DEFAULT 0,
    unchecked_attempts INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (account_id, message_id),
    FOREIGN KEY (account_id, message_id) REFERENCES messages(account_id, message_id) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS legacy_date_retry
    ON legacy_date_pending (account_id, retry_after, message_id);

CREATE TABLE IF NOT EXISTS legacy_date_evidence (
    account_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    mailbox TEXT NOT NULL,
    uidvalidity INTEGER NOT NULL,
    uid INTEGER NOT NULL,
    header INTEGER,
    arrival INTEGER NOT NULL,
    is_list INTEGER NOT NULL,
    PRIMARY KEY (account_id, message_id, mailbox, uidvalidity, uid),
    FOREIGN KEY (account_id, message_id)
        REFERENCES legacy_date_pending(account_id, message_id) ON DELETE CASCADE
) WITHOUT ROWID;
";

// Copies of a list echo may have different dates with different owners.
const ELIGIBLE: &str = "
    m.date_unix > 0 AND m.date_from_arrival IS NULL
    AND (m.list_id IS NULL OR m.list_id = '')
    AND NOT EXISTS (
        SELECT 1 FROM message_aliases a
        WHERE a.account_id = m.account_id AND a.canonical_message_id = m.message_id
    )";

const MULTIPLE_COPIES: &str = "
    EXISTS (SELECT 1 FROM message_copies c
            WHERE c.account_id = m.account_id AND c.message_id = m.message_id
            LIMIT 1 OFFSET 1)";

/// A second physical copy can arrive after the initial scan has passed
/// this row. Keep the cached date until the repair checks both originals.
pub(super) fn queue_earlier_arrival(
    conn: &Connection,
    account: &AccountId,
    message: &MessageId,
    arrival: i64,
) -> Result<()> {
    if !(1..=crate::latest_mail_date()).contains(&arrival) {
        return Ok(());
    }
    conn.prepare_cached(&format!(
        "INSERT INTO legacy_date_pending (account_id, message_id)
         SELECT m.account_id, m.message_id FROM messages m
         WHERE m.account_id = ?1 AND m.message_id = ?2 AND m.date_unix > ?3
           AND {ELIGIBLE} AND {MULTIPLE_COPIES}
         ON CONFLICT(account_id, message_id) DO NOTHING"
    ))?
    .execute(params![account.as_str(), message.as_str(), arrival])?;
    Ok(())
}

impl Store {
    pub(crate) fn repair_legacy_copy_dates(
        &self,
        account: &AccountId,
        backend: &dyn MailBackend,
    ) -> Result<bool> {
        if crate::is_demo_account(account) {
            return Ok(false);
        }
        self.queue_legacy_copy_dates(account)?;
        let now = crate::outbox::now_unix();
        let jobs = due_jobs(&self.conn, account, now)?;
        if jobs.is_empty() {
            return Ok(false);
        }
        let requested = copies_to_check(&self.conn, account, &jobs)?;
        let mut checked = Vec::new();
        let completed = if requested.is_empty() {
            Vec::new()
        } else {
            let copies: Vec<_> = requested.keys().cloned().collect();
            // Keep verified responses from partial fetches. Only completed
            // passes spend the budget for copies that returned no evidence.
            backend
                .fetch_copy_dates(&copies, &mut |batch| checked.extend(batch))
                .unwrap_or_default()
        };
        self.finish_legacy_copy_dates(account, &jobs, &requested, checked, now, completed)
    }

    fn queue_legacy_copy_dates(&self, account: &AccountId) -> Result<()> {
        let cursor = |conn: &Connection| {
            conn.prepare_cached("SELECT cursor FROM legacy_date_scan_v1 WHERE account_id = ?1")?
                .query_row([account.as_str()], |row| row.get::<_, i64>(0))
                .optional()
                .map(|value| value.unwrap_or(0))
        };
        if cursor(&self.conn)? < 0 {
            return Ok(());
        }
        let tx = self.begin_sync_write()?;
        let after = cursor(&tx)?;
        if after < 0 {
            return Ok(());
        }
        // Select by rowid before filtering. Even a very sparse set of legacy
        // dates scans at most SCAN_ROWS messages in this pass.
        let next: i64 = tx
            .prepare_cached(
                "SELECT COALESCE(MAX(rowid), -1) FROM (
                     SELECT rowid FROM messages WHERE rowid > ?1 ORDER BY rowid LIMIT ?2
                 )",
            )?
            .query_row(params![after, SCAN_ROWS], |row| row.get(0))?;
        if next >= 0 {
            tx.prepare_cached(&format!(
                "INSERT INTO legacy_date_pending (account_id, message_id)
                 SELECT m.account_id, m.message_id FROM messages m NOT INDEXED
                 WHERE m.rowid > ?2 AND m.rowid <= ?3 AND m.account_id = ?1
                   AND {ELIGIBLE} AND {MULTIPLE_COPIES}
                 ON CONFLICT(account_id, message_id) DO NOTHING"
            ))?
            .execute(params![account.as_str(), after, next])?;
        }
        tx.prepare_cached(
            "INSERT INTO legacy_date_scan_v1 VALUES (?1, ?2)
             ON CONFLICT(account_id) DO UPDATE SET cursor = excluded.cursor",
        )?
        .execute(params![account.as_str(), next])?;
        tx.commit()
    }

    fn finish_legacy_copy_dates(
        &self,
        account: &AccountId,
        jobs: &[String],
        requested: &HashMap<RemoteId, &str>,
        checked: Vec<FetchedCopyDate>,
        now: i64,
        completed: Vec<RemoteId>,
    ) -> Result<bool> {
        let tx = self.begin_sync_write()?;
        let attempted: HashSet<_> = requested.values().copied().collect();
        let completed: HashSet<_> = completed.into_iter().collect();
        let incomplete: HashSet<_> = requested
            .iter()
            .filter_map(|(copy, &message)| (!completed.contains(copy)).then_some(message))
            .collect();
        let mut progressed = HashSet::new();
        for answer in checked {
            let Some(&message) = requested.get(&answer.remote_id) else {
                continue;
            };
            if save_evidence(&tx, account, message, answer)? {
                progressed.insert(message);
            }
        }

        let latest = crate::latest_mail_date();
        let mut changed = false;
        for message in jobs {
            match verified_date(&tx, account, message, latest)? {
                Decision::Apply { date, from_arrival } => {
                    changed |= tx
                        .prepare_cached(
                            "UPDATE messages SET date_unix = ?3, date_from_arrival = ?4
                         WHERE account_id = ?1 AND message_id = ?2 AND date_unix IS NOT ?3",
                        )?
                        .execute(params![account.as_str(), message, date, from_arrival])?
                        != 0;
                    // The cached timestamp can already be correct. Still
                    // remember its source for the next linked copy.
                    tx.prepare_cached(
                        "UPDATE messages SET date_from_arrival = ?3
                         WHERE account_id = ?1 AND message_id = ?2 AND date_from_arrival IS NULL",
                    )?
                    .execute(params![
                        account.as_str(),
                        message,
                        from_arrival
                    ])?;
                }
                // A job outside the copy budget keeps its turn for the
                // next pass while the jobs that were attempted back off.
                Decision::Wait if !attempted.contains(message.as_str()) => continue,
                Decision::Wait => {
                    let message = message.as_str();
                    let attempts: i64 = tx
                        .prepare_cached(
                            "UPDATE legacy_date_pending SET retry_after = ?3,
                           unchecked_attempts = CASE WHEN ?4 THEN 0
                                                    ELSE unchecked_attempts + ?5 END
                         WHERE account_id = ?1 AND message_id = ?2
                         RETURNING unchecked_attempts",
                        )?
                        .query_row(
                            params![
                                account.as_str(),
                                message,
                                now.saturating_add(RETRY_SECONDS),
                                progressed.contains(message),
                                !incomplete.contains(message)
                            ],
                            |row| row.get(0),
                        )
                        .optional()?
                        .unwrap_or_default();
                    if attempts < super::dates::MAX_UNCHECKED_ATTEMPTS {
                        continue;
                    }
                }
                Decision::Skip => {}
            }
            tx.prepare_cached(
                "DELETE FROM legacy_date_pending WHERE account_id = ?1 AND message_id = ?2",
            )?
            .execute(params![account.as_str(), message])?;
        }
        if changed {
            self.rethread_written(&tx, account)?;
        }
        tx.commit()?;
        Ok(changed)
    }
}

fn due_jobs(conn: &Connection, account: &AccountId, now: i64) -> Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT message_id FROM legacy_date_pending
         WHERE account_id = ?1 AND retry_after <= ?2
         ORDER BY retry_after, message_id LIMIT ?3",
    )?;
    Ok(stmt
        .query_map(params![account.as_str(), now, JOB_BATCH], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn copies_to_check<'a>(
    conn: &Connection,
    account: &AccountId,
    jobs: &'a [String],
) -> Result<HashMap<RemoteId, &'a str>> {
    let mut requested = HashMap::new();
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT c.mailbox, c.uidvalidity, c.uid FROM message_copies c
         JOIN messages m USING (account_id, message_id)
         LEFT JOIN legacy_date_evidence e USING (account_id, message_id, mailbox, uidvalidity, uid)
         WHERE m.account_id = ?1 AND m.message_id = ?2 AND {ELIGIBLE} AND e.uid IS NULL
         LIMIT ?3"
    ))?;
    for message in jobs {
        let remaining = COPY_BATCH.saturating_sub(requested.len());
        if remaining == 0 {
            break;
        }
        let mut rows = stmt.query(params![account.as_str(), message, remaining as i64])?;
        while let Some(row) = rows.next()? {
            let mailbox: String = row.get(0)?;
            let validity: u32 = row.get(1)?;
            let uid: u32 = row.get(2)?;
            requested.insert(
                RemoteId(format!("imap:{validity}:{uid}:{mailbox}")),
                message.as_str(),
            );
        }
    }
    Ok(requested)
}

fn save_evidence(
    conn: &Connection,
    account: &AccountId,
    message: &str,
    answer: FetchedCopyDate,
) -> Result<bool> {
    let Some(copy) = crate::imap::parse_remote_id(&answer.remote_id.0) else {
        return Ok(false);
    };
    Ok(conn
        .prepare_cached(
            "INSERT INTO legacy_date_evidence
         SELECT c.account_id, c.message_id, c.mailbox, c.uidvalidity, c.uid, ?6, ?7, ?8
         FROM message_copies c JOIN legacy_date_pending p USING (account_id, message_id)
         WHERE c.account_id = ?1 AND c.message_id = ?2
           AND c.mailbox = ?3 AND c.uidvalidity = ?4 AND c.uid = ?5
         ON CONFLICT(account_id, message_id, mailbox, uidvalidity, uid) DO NOTHING",
        )?
        .execute(params![
            account.as_str(),
            message,
            copy.mailbox,
            copy.uidvalidity,
            copy.uid,
            answer.header,
            answer.arrival,
            answer.is_list
        ])?
        != 0)
}

enum Decision {
    Apply { date: i64, from_arrival: bool },
    Wait,
    Skip,
}

fn verified_date(
    conn: &Connection,
    account: &AccountId,
    message: &str,
    latest: i64,
) -> Result<Decision> {
    let evidence = conn.prepare_cached(&format!(
        "SELECT count(c.uid), count(e.uid), coalesce(max(e.is_list), 0),
                max(CASE WHEN e.header = m.date_unix AND e.header BETWEEN 1 AND ?3 THEN e.header END),
                min(CASE WHEN e.header BETWEEN 1 AND ?3 THEN e.header END),
                min(CASE WHEN e.arrival BETWEEN 1 AND ?3 THEN e.arrival END)
         FROM messages m LEFT JOIN message_copies c USING (account_id, message_id)
         LEFT JOIN legacy_date_evidence e USING (account_id, message_id, mailbox, uidvalidity, uid)
         WHERE m.account_id = ?1 AND m.message_id = ?2 AND {ELIGIBLE}
         GROUP BY m.rowid"
    ))?.query_row(params![account.as_str(), message, latest], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, bool>(2)?,
            row.get::<_, Option<i64>>(3)?, row.get::<_, Option<i64>>(4)?,
            row.get::<_, Option<i64>>(5)?))
    }).optional()?;
    let Some((copies, checked, is_list, cached_header, header, arrival)) = evidence else {
        return Ok(Decision::Skip);
    };
    if copies < 2 || is_list {
        return Ok(Decision::Skip);
    }
    if copies != checked {
        return Ok(Decision::Wait);
    }
    Ok(if let Some(date) = cached_header.or(header) {
        Decision::Apply {
            date,
            from_arrival: false,
        }
    } else if let Some(date) = arrival {
        Decision::Apply {
            date,
            from_arrival: true,
        }
    } else {
        Decision::Skip
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unattempted_legacy_date_jobs_keep_their_turn_after_partial_fetch() {
        let store = Store::open_in_memory().unwrap();
        let account = AccountId("test".into());
        store
            .conn
            .execute_batch(
                "INSERT INTO accounts (id, display_name, email, backend_kind)
             VALUES ('test', 'Test', 'test@example.test', 'imap');
             INSERT INTO messages (
                 account_id, message_id, remote_id, thread_id, references_header,
                 from_email, subject, date_unix, snippet
             ) VALUES ('test', 'first', '', 'first', '', '', '', 200, ''),
                      ('test', 'next', '', 'next', '', '', '', 200, '');
             INSERT INTO message_copies (account_id, mailbox, uidvalidity, uid, message_id, folder)
             VALUES ('test', 'INBOX', 1, 1, 'first', 'INBOX'),
                    ('test', 'Archive', 1, 1, 'first', 'Archive'),
                    ('test', 'INBOX', 1, 2, 'next', 'INBOX'),
                    ('test', 'Archive', 1, 2, 'next', 'Archive');
             INSERT INTO legacy_date_pending (account_id, message_id)
             VALUES ('test', 'first'), ('test', 'next');",
            )
            .unwrap();
        let now = 500;
        let jobs = due_jobs(&store.conn, &account, now).unwrap();
        let requested = HashMap::from([(RemoteId("imap:1:1:INBOX".into()), "first")]);
        assert!(
            !store
                .finish_legacy_copy_dates(&account, &jobs, &requested, Vec::new(), now, Vec::new())
                .unwrap()
        );
        assert_eq!(due_jobs(&store.conn, &account, now + 1).unwrap(), ["next"]);
        let attempts: i64 = store
            .conn
            .query_row(
                "SELECT unchecked_attempts FROM legacy_date_pending WHERE message_id = 'first'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(attempts, 0);
    }
}
