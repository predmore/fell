//! Selected local indexes use the same body input and model as the legacy
//! index until passage ranking is enabled. Import matching vectors first.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use std::{collections::HashMap, num::NonZeroU32};

use rusqlite::{Connection, OptionalExtension, params};

use super::{
    BodyEmbedder, EMBEDDING_MODEL, EmbedderId, INDEX_BATCH, MAX_EMBED_FAILURES, MINILM_L6_V2_INT8,
    MailKey, ModelError, body_hash, dequeue_message, encode_vector, message_body,
    record_embed_failure,
};
use crate::store::begin_immediate;
use crate::store::embedding_indexes::{PROMOTION_WINDOW, queue_retired_indexes, set_build_problem};
use crate::{
    AccountId, EmbeddingIndexKey, EmbeddingIndexProblem, ProviderId, ProviderKind, Result, Store,
};

const IMPORT_PAGE: NonZeroU32 = NonZeroU32::new(128).unwrap();
const MAX_BATCH_BODY_BYTES: usize = 8 * 1024 * 1024;
const RECENT_RETRY_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct Worker {
    scans: HashMap<i64, Scan>,
    last_target: Option<i64>,
}

#[derive(Default)]
struct Scan {
    before: Option<MailKey>,
    version: Option<i64>,
    recent_version: Option<i64>,
    recent: Option<RecentScan>,
    idle_version: Option<i64>,
    had_failures: bool,
    retry_after: Option<Instant>,
}

struct RecentScan {
    version: i64,
    before: Option<MailKey>,
}

pub(super) fn wants_local_model(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM accounts)
             OR EXISTS (
                SELECT 1 FROM accounts a
                LEFT JOIN embedding_index_managed m ON m.account_id = a.id
                LEFT JOIN embedding_index_selection s ON s.account_id = a.id
                LEFT JOIN embedding_index_keys k ON k.id = s.target_id AND k.account_id = a.id
                WHERE m.account_id IS NULL OR k.provider_kind = 'local'
             )",
        [],
        |row| row.get(0),
    )?)
}

pub(super) fn targets_without_load_error(conn: &Connection) -> Result<Vec<i64>> {
    let mut select = conn.prepare_cached(
        "SELECT k.id FROM embedding_index_selection s
         JOIN embedding_index_keys k ON k.id = s.target_id AND k.account_id = s.account_id
         JOIN embedding_index_progress p ON p.index_id = k.id
         WHERE k.provider_kind = 'local' AND p.problem IS NOT ?1",
    )?;
    let ids = select.query_map([EmbeddingIndexProblem::ModelLoadFailed as i64], |row| {
        row.get(0)
    })?;
    Ok(ids.collect::<rusqlite::Result<_>>()?)
}

impl Worker {
    #[cfg(test)]
    pub(super) fn testing_make_retries_due(&mut self) {
        for scan in self.scans.values_mut() {
            if let Some(retry_after) = &mut scan.retry_after {
                *retry_after = Instant::now();
            }
        }
    }

    pub(super) fn step(
        &mut self,
        conn: &Connection,
        embedder: &dyn BodyEmbedder,
        stop: &AtomicBool,
    ) -> Result<bool> {
        let identity = embedder.id();
        let dims = i64::try_from(embedder.dims())
            .map_err(|_| crate::Error::Invalid("invalid local embedding dimensions".into()))?;
        let mut select = conn.prepare_cached(
            "SELECT k.id, k.account_id, s.active_id IS NOT k.id,
                i.index_id IS NULL OR i.before_date IS NOT NULL,
                ?4 AND k.model = ?1 AND k.revision = ?2 AND k.dims = ?3, p.problem
         FROM embedding_index_selection s
         JOIN embedding_index_keys k ON k.id = s.target_id AND k.account_id = s.account_id
         JOIN embedding_index_progress p ON p.index_id = k.id
         LEFT JOIN embedding_legacy_import i ON i.index_id = k.id
         WHERE k.provider_kind = 'local'
         ORDER BY k.id",
        )?;
        let mut targets = select
            .query_map(
                params![
                    identity.model,
                    identity.version,
                    dims,
                    identity.model != EMBEDDING_MODEL
                ],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, bool>(2)?,
                        row.get::<_, bool>(3)?,
                        row.get::<_, bool>(4)?,
                        EmbeddingIndexProblem::read(row, 5)?,
                    ))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(select);

        self.scans.retain(|id, _| {
            targets
                .iter()
                .any(|(target, _, _, _, can_build, _)| id == target && *can_build)
        });
        let next = self
            .last_target
            .map_or(0, |last| targets.partition_point(|(id, ..)| *id <= last));
        targets.rotate_left(next);

        for (index_id, account, needs_promotion, needs_import, can_build, problem) in targets {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if !can_build {
                if problem != Some(EmbeddingIndexProblem::ProviderUnavailable) {
                    set_build_problem(
                        conn,
                        index_id,
                        Some(EmbeddingIndexProblem::ProviderUnavailable),
                    )?;
                }
                continue;
            }
            if matches!(
                problem,
                Some(
                    EmbeddingIndexProblem::ProviderUnavailable
                        | EmbeddingIndexProblem::ModelLoadFailed
                )
            ) {
                set_build_problem(conn, index_id, None)?;
            }
            let account = AccountId(account);
            let (progressed, check_promotion) = if needs_import {
                let key = local_key(&account, embedder);
                let import = Store::import_legacy_embedding_batch_on(conn, &key, IMPORT_PAGE)?;
                (import.examined > 0 || import.finished, true)
            } else {
                self.scans
                    .entry(index_id)
                    .or_default()
                    .index_missing(conn, index_id, &account, embedder, dims, stop)?
            };
            if needs_promotion
                && check_promotion
                && let Err(err) =
                    Store::promote_embedding_index_on(conn, &local_key(&account, embedder))
            {
                if let Some(scan) = self.scans.get_mut(&index_id) {
                    scan.idle_version = None;
                }
                return Err(err);
            }
            if check_promotion
                && let Some(scan) = self.scans.get_mut(&index_id)
                && scan.idle_version.is_some()
                && let Err(err) = queue_retired_indexes(conn, index_id)
            {
                scan.idle_version = None;
                return Err(err);
            }
            if progressed {
                self.last_target = Some(index_id);
                return Ok(true);
            }
        }
        Ok(false)
    }
}

pub(super) fn local_key(account: &AccountId, embedder: &dyn BodyEmbedder) -> EmbeddingIndexKey {
    let id = embedder.id();
    EmbeddingIndexKey {
        account: account.clone(),
        provider: ProviderId {
            kind: ProviderKind::Local,
            model: id.model.into(),
            revision: id.version.into(),
            dims: embedder.dims(),
        },
    }
}

impl Scan {
    fn index_missing(
        &mut self,
        conn: &Connection,
        index_id: i64,
        account: &AccountId,
        embedder: &dyn BodyEmbedder,
        dims: i64,
        stop: &AtomicBool,
    ) -> Result<(bool, bool)> {
        let version = conn.query_row("PRAGMA data_version", [], |row| row.get(0))?;
        if self.idle_version == Some(version) {
            return Ok((false, false));
        }
        let start_version = *self.version.get_or_insert(version);
        let mut candidates = Vec::new();
        if self.retry_after.is_some_and(|at| at <= Instant::now()) {
            candidates = recent_failures(conn, index_id, account, embedder.id())?;
            self.retry_after =
                (!candidates.is_empty()).then(|| Instant::now() + RECENT_RETRY_INTERVAL);
        }
        let retrying = !candidates.is_empty();
        if !retrying
            && let Some(before) = self.before
            && (self.recent.is_some() || self.recent_version.unwrap_or(start_version) != version)
        {
            let scan = self.recent.get_or_insert(RecentScan {
                version,
                before: None,
            });
            candidates = recent_page(conn, index_id, account, before, scan.before, embedder.id())?;
            if candidates.is_empty() {
                self.recent_version = Some(scan.version);
                self.recent = None;
            }
        }
        if candidates.is_empty() {
            candidates = missing_page(conn, index_id, account, self.before)?;
        }
        if candidates.is_empty() {
            // Sync may have added work above the cursor. Start again if writes
            // landed during this pass. Failed inputs are retried after a pause.
            let changed = self.before.is_some() && start_version != version;
            let retry = self.had_failures;
            *self = Self {
                idle_version: (!changed && !retry).then_some(version),
                ..Self::default()
            };
            return Ok((changed && !retry, true));
        }

        let mut prepared = Vec::with_capacity(candidates.len());
        let mut body_bytes = 0usize;
        let mut last = None;
        let mut probe_passed = None;
        for (key, message) in candidates {
            if stop.load(Ordering::Relaxed) {
                return Ok((false, false));
            }
            // An existing message always has at least its snippet. Absence
            // here means the row disappeared after the candidate read.
            let Some(body) = message_body(conn, account.as_str(), &message)? else {
                last = Some(key);
                continue;
            };
            if !prepared.is_empty() && body_bytes.saturating_add(body.len()) > MAX_BATCH_BODY_BYTES
            {
                break;
            }
            body_bytes = body_bytes.saturating_add(body.len());
            let hash = body_hash(&body);
            let result = prepare_vector(
                conn,
                account,
                &message,
                &body,
                &hash,
                embedder,
                &mut probe_passed,
            )?;
            prepared.push(Prepared {
                message,
                body,
                hash,
                result,
            });
            last = Some(key);
        }
        if stop.load(Ordering::Relaxed) {
            return Ok((false, false));
        }
        // A bad input stays pending. A probe distinguishes a page of bad
        // inputs from a model outage, and blank inputs give no health signal.
        let inferred = prepared.iter().any(|row| {
            !row.body.trim().is_empty() && matches!(row.result, PreparedVector::Indexed(_))
        });
        let health = if inferred {
            Some(true)
        } else if prepared
            .iter()
            .any(|row| matches!(row.result, PreparedVector::Retry))
        {
            Some(*probe_passed.get_or_insert_with(|| healthy(embedder)))
        } else {
            None
        };
        if stop.load(Ordering::Relaxed) {
            return Ok((false, false));
        }
        let tx = begin_immediate(conn)?;
        let mut wrote = false;
        let mut failed = false;
        for row in prepared {
            match store_row(&tx, index_id, account, row, dims, embedder.id())? {
                Some(true) => wrote = true,
                Some(false) => failed = true,
                None => {}
            }
        }
        match health {
            Some(true) if wrote || failed => set_build_problem(&tx, index_id, None)?,
            Some(false) if failed => {
                set_build_problem(&tx, index_id, Some(EmbeddingIndexProblem::InferenceFailed))?;
            }
            _ => {}
        }
        tx.commit()?;
        self.had_failures |= failed;
        if retrying {
            self.retry_after = Some(Instant::now() + RECENT_RETRY_INTERVAL);
        } else if failed {
            self.retry_after
                .get_or_insert_with(|| Instant::now() + RECENT_RETRY_INTERVAL);
        }
        if !retrying && let Some(last) = last {
            if let Some(scan) = self.recent.as_mut() {
                scan.before = Some(last);
            } else {
                self.before = Some(last);
            }
        }
        Ok((wrote, wrote))
    }
}

fn recent_failures(
    conn: &Connection,
    index_id: i64,
    account: &AccountId,
    embedder: EmbedderId,
) -> Result<Vec<(MailKey, String)>> {
    let mut select = conn.prepare_cached(
        "SELECT m.date_unix, m.rowid, m.message_id FROM (
             SELECT date_unix, rowid, message_id FROM messages WHERE account_id = ?1
             ORDER BY date_unix DESC, rowid DESC LIMIT ?6
         ) m
         JOIN embedding_queue q ON q.account_id = ?1 AND q.message_id = m.message_id
         WHERE q.failures > 0 AND q.failed_model = ?4 AND q.failed_version = ?5
           AND NOT EXISTS (SELECT 1 FROM embedding_index_messages e
                           WHERE e.index_id = ?2 AND e.message_id = m.message_id)
         ORDER BY m.date_unix DESC, m.rowid DESC LIMIT ?3",
    )?;
    let rows = select.query_map(
        params![
            account.as_str(),
            index_id,
            INDEX_BATCH as i64,
            embedder.model,
            embedder.version,
            PROMOTION_WINDOW
        ],
        read_candidate,
    )?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub(super) fn missing_page(
    conn: &Connection,
    index_id: i64,
    account: &AccountId,
    before: Option<MailKey>,
) -> Result<Vec<(MailKey, String)>> {
    let bound = if before.is_some() {
        "AND (m.date_unix, m.rowid) < (?4, ?5)"
    } else {
        ""
    };
    let sql = format!(
        "SELECT m.date_unix, m.rowid, m.message_id
         FROM messages m
         WHERE m.account_id = ?1 {bound}
           AND NOT EXISTS (SELECT 1 FROM embedding_index_messages e
                           WHERE e.index_id = ?2 AND e.message_id = m.message_id)
         ORDER BY m.date_unix DESC, m.rowid DESC LIMIT ?3"
    );
    let mut select = conn.prepare_cached(&sql)?;
    let rows = match before {
        Some(key) => select.query_map(
            params![
                account.as_str(),
                index_id,
                INDEX_BATCH as i64,
                key.date_unix,
                key.rowid
            ],
            read_candidate,
        )?,
        None => select.query_map(
            params![account.as_str(), index_id, INDEX_BATCH as i64],
            read_candidate,
        )?,
    };
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn recent_page(
    conn: &Connection,
    index_id: i64,
    account: &AccountId,
    after: MailKey,
    before: Option<MailKey>,
    embedder: EmbedderId,
) -> Result<Vec<(MailKey, String)>> {
    // A sync commit can add messages anywhere above the historical cursor.
    // Give that range its own cursor so each page continues below the last.
    // Failed bodies wait for the next pass, even if sync keeps writing.
    let bound = if before.is_some() {
        "AND (m.date_unix, m.rowid) < (?8, ?9)"
    } else {
        ""
    };
    let sql = format!(
        "SELECT m.date_unix, m.rowid, m.message_id FROM messages m
         WHERE m.account_id = ?1 AND (m.date_unix, m.rowid) > (?4, ?5) {bound}
           AND NOT EXISTS (SELECT 1 FROM embedding_index_messages e
                           WHERE e.index_id = ?2 AND e.message_id = m.message_id)
           AND NOT EXISTS (SELECT 1 FROM embedding_queue q
                           WHERE q.account_id = ?1 AND q.message_id = m.message_id
                             AND q.failures > 0 AND q.failed_model = ?6 AND q.failed_version = ?7)
         ORDER BY m.date_unix DESC, m.rowid DESC LIMIT ?3",
    );
    let mut select = conn.prepare_cached(&sql)?;
    let rows = match before {
        Some(key) => select.query_map(
            params![
                account.as_str(),
                index_id,
                INDEX_BATCH as i64,
                after.date_unix,
                after.rowid,
                embedder.model,
                embedder.version,
                key.date_unix,
                key.rowid,
            ],
            read_candidate,
        )?,
        None => select.query_map(
            params![
                account.as_str(),
                index_id,
                INDEX_BATCH as i64,
                after.date_unix,
                after.rowid,
                embedder.model,
                embedder.version,
            ],
            read_candidate,
        )?,
    };
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn read_candidate(row: &rusqlite::Row<'_>) -> rusqlite::Result<(MailKey, String)> {
    Ok((
        MailKey {
            date_unix: row.get(0)?,
            rowid: row.get(1)?,
        },
        row.get(2)?,
    ))
}

struct Prepared {
    message: String,
    body: String,
    hash: String,
    result: PreparedVector,
}

enum PreparedVector {
    Indexed(Option<Vec<u8>>),
    Retry,
}

fn prepare_vector(
    conn: &Connection,
    account: &AccountId,
    message: &str,
    body: &str,
    hash: &str,
    embedder: &dyn BodyEmbedder,
    probe_passed: &mut Option<bool>,
) -> Result<PreparedVector> {
    if body.trim().is_empty() {
        return Ok(PreparedVector::Indexed(None));
    }
    match embedder.embed(body) {
        Ok(values) if valid(&values, embedder.dims()) => {
            let vector = values
                .iter()
                .any(|value| *value != 0.0)
                .then(|| encode_vector(&values));
            return Ok(PreparedVector::Indexed(vector));
        }
        Ok(_) | Err(ModelError::Inference(_)) => {}
        Err(_) => return Ok(PreparedVector::Retry),
    }
    let id = embedder.id();
    let failures: Option<i64> = conn
        .prepare_cached(
            "SELECT failures FROM embedding_queue WHERE account_id = ?1 AND message_id = ?2
         AND failed_model = ?3 AND failed_version = ?4 AND failed_hash = ?5",
        )?
        .query_row(
            params![account.as_str(), message, id.model, id.version, hash],
            |row| row.get(0),
        )
        .optional()?;
    // Only skip after bounded retries and a successful local model probe.
    if failures.unwrap_or(0) >= MAX_EMBED_FAILURES - 1
        && *probe_passed.get_or_insert_with(|| healthy(embedder))
    {
        Ok(PreparedVector::Indexed(None))
    } else {
        Ok(PreparedVector::Retry)
    }
}

fn valid(values: &[f32], dims: usize) -> bool {
    values.len() == dims && values.iter().all(|value| value.is_finite())
}

fn healthy(embedder: &dyn BodyEmbedder) -> bool {
    // Exercise the full local token window alongside failed inputs.
    let text = "mail ".repeat(MINILM_L6_V2_INT8.max_tokens);
    embedder.embed(&text).is_ok_and(|values| {
        valid(&values, embedder.dims()) && values.iter().any(|value| *value != 0.0)
    })
}

// Some reports whether a current row was indexed or left pending for retry.
// None means the input no longer belongs to the build.
fn store_row(
    conn: &Connection,
    index_id: i64,
    account: &AccountId,
    row: Prepared,
    dims: i64,
    id: EmbedderId,
) -> Result<Option<bool>> {
    let Prepared {
        message,
        body,
        hash,
        result,
    } = row;
    // Check the numeric key and source again after inference. A previous
    // build, or the same provider registered again after a purge, cannot
    // inherit this result. Existing completions win over this computation.
    let current: bool = conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM embedding_index_selection s
         JOIN messages m ON m.account_id = s.account_id
         WHERE s.account_id = ?1 AND s.target_id = ?2 AND m.message_id = ?3
           AND COALESCE(m.body_text, m.snippet) = ?4
           AND NOT EXISTS (SELECT 1 FROM embedding_index_messages e
                           WHERE e.index_id = ?2 AND e.message_id = ?3))",
        )?
        .query_row(params![account.as_str(), index_id, message, body], |row| {
            row.get(0)
        })?;
    if !current {
        return Ok(None);
    }
    let PreparedVector::Indexed(vector) = result else {
        record_embed_failure(conn, account.as_str(), &message, &hash, id)?;
        return Ok(Some(false));
    };
    conn.prepare_cached(
        "INSERT INTO embedding_index_messages (index_id, account_id, message_id, input_hash)
         VALUES (?1, ?2, ?3, 'body:' || ?4)",
    )?
    .execute(params![index_id, account.as_str(), message, hash])?;
    if let Some(vector) = vector {
        conn.prepare_cached(
            "INSERT INTO embedding_index_passages (index_id, message_id, ordinal, dims, vector)
                 VALUES (?1, ?2, 0, ?3, ?4)",
        )?
        .execute(params![index_id, message, dims, vector])?;
    }
    dequeue_message(conn, account.as_str(), &message)?;
    Ok(Some(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catch_up_pages_newer_work_outside_the_top_two_thousand() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE messages (account_id TEXT, date_unix INTEGER, message_id TEXT);
             CREATE TABLE embedding_index_messages (index_id INTEGER, message_id TEXT);
             CREATE TABLE embedding_queue (account_id TEXT, message_id TEXT, failures INTEGER,
                                           failed_model TEXT, failed_version TEXT);
             WITH RECURSIVE numbers(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM numbers WHERE n < 2042)
             INSERT INTO messages SELECT 'a', n, printf('m%d', n) FROM numbers;
             INSERT INTO embedding_index_messages SELECT 1, message_id FROM messages WHERE date_unix > 40;
             INSERT INTO embedding_queue VALUES ('a', 'm39', 1, 'test', '1');",
        ).unwrap();
        let account = AccountId("a".into());
        let model = EmbedderId {
            model: "test",
            version: "1",
        };
        let after = MailKey {
            date_unix: 1,
            rowid: 1,
        };
        let first = recent_page(&conn, 1, &account, after, None, model).unwrap();
        assert_eq!(first.len(), INDEX_BATCH);
        assert_eq!(first[0].1, "m40");
        assert_eq!(first[1].1, "m38");

        let last = first.last().unwrap().0;
        let second = recent_page(&conn, 1, &account, after, Some(last), model).unwrap();
        assert_eq!(second.len(), 6);
        assert_eq!(second.last().unwrap().1, "m2");
    }
}
