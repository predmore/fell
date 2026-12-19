//! Remote indexes: build an account's remote key through a provider the
//! application supplies, and only while the account consents to its host and
//! model.
//!
//! `fell-core` has no network code. The application installs a
//! [`RemoteEmbeddingSource`], which knows each account's remote
//! configuration and opens providers. The indexer asks it to open one only
//! for an account with a stored [`RemoteConsent`], checks the opened
//! provider's host and model against that consent, and checks the consent
//! again before every request. While a request is in flight a watcher reads
//! the consent every [`WATCH_INTERVAL`] and cancels the call when it changes.
//! Results that arrive after that are discarded.
//!
//! The remote index stores one vector per message body under the remote
//! key, as local indexes do until passage ranking lands. Each run of sends
//! is recorded in the remote ledger as counts only.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, params};

use super::{AfterBatch, INDEX_BATCH, MAX_EMBED_FAILURES, MailKey, body_hash, dequeue_message};
use crate::remote_embeddings::{insert_run, remote_consent};
use crate::store::begin_immediate;
use crate::store::embedding_indexes::{
    active_key_on, key_id_on, queue_retired_indexes, select_on, set_build_problem,
};
use crate::{
    AccountId, EmbedError, EmbeddingIndexKey, EmbeddingIndexProblem, EmbeddingProvider, Passage,
    ProviderKind, RemoteConfig, RemoteConsent, RemoteEmbeddingRun, RemoteRunOutcome, Result, Store,
};

/// How often a watcher rereads the consent while a request is in flight.
const WATCH_INTERVAL: Duration = Duration::from_millis(100);
/// Total passage text in one request.
const MAX_BATCH_TEXT_BYTES: usize = 4 * 1024 * 1024;
/// A ledger row covers at most this much activity.
const MAX_RUN: Duration = Duration::from_secs(60 * 60);
const RETRY_MIN: Duration = if cfg!(test) {
    Duration::from_millis(20)
} else {
    Duration::from_secs(5)
};
const RETRY_MAX: Duration = if cfg!(test) {
    Duration::from_millis(200)
} else {
    Duration::from_secs(15 * 60)
};
/// Before trying messages that failed earlier in a pass again.
const FAILED_RETRY: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(60)
};

/// Supplies remote embedding providers to the background indexer.
///
/// Both methods run on the indexer thread. Install one with
/// [`set_remote_embedding_source`].
pub trait RemoteEmbeddingSource: Send + Sync {
    /// The remote endpoint for `account` while its embedding mode is remote,
    /// otherwise `None`. With `None`, nothing is sent for the account.
    fn remote_config(&self, account: &AccountId) -> Option<RemoteConfig>;

    /// Open a provider for `config`. The indexer calls this only while
    /// `consent` is stored for the account. The implementation must refuse,
    /// before any request, a configuration whose host, model or plain HTTP
    /// use `consent` does not cover. Give up early once `cancel` is set.
    fn open(
        &self,
        account: &AccountId,
        config: &RemoteConfig,
        consent: &RemoteConsent,
        cancel: &AtomicBool,
    ) -> std::result::Result<OpenedRemote, EmbedError>;
}

/// A provider for one remote endpoint and what it connects to.
pub struct OpenedRemote {
    pub provider: Arc<dyn EmbeddingProvider>,
    /// The host and any non-default port, as consent names it.
    pub host: String,
    /// Whether requests go over plain HTTP.
    pub plain_http: bool,
}

static SOURCE: RwLock<Option<Arc<dyn RemoteEmbeddingSource>>> = RwLock::new(None);

/// Install the application's remote source, or remove it with `None`.
/// Without a source, remote indexes are neither built nor changed.
pub fn set_remote_embedding_source(source: Option<Arc<dyn RemoteEmbeddingSource>>) {
    *SOURCE.write().unwrap_or_else(|poison| poison.into_inner()) = source;
}

#[cfg(test)]
thread_local! {
    static TEST_SOURCE: std::cell::RefCell<Option<Arc<dyn RemoteEmbeddingSource>>> =
        const { std::cell::RefCell::new(None) };
}

/// Indexers spawned next on this thread use `source`. Tests never read the
/// process-wide source.
#[cfg(test)]
pub(crate) fn testing_remote_source(source: Option<Arc<dyn RemoteEmbeddingSource>>) {
    TEST_SOURCE.with(|cell| *cell.borrow_mut() = source);
}

/// Where an indexer finds its remote source.
#[derive(Clone)]
pub(crate) struct RemoteSlot {
    #[cfg(test)]
    fixed: Option<Arc<dyn RemoteEmbeddingSource>>,
}

impl std::fmt::Debug for RemoteSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteSlot").finish_non_exhaustive()
    }
}

impl RemoteSlot {
    pub(crate) fn from_env() -> Self {
        Self {
            #[cfg(test)]
            fixed: TEST_SOURCE.with(|cell| cell.borrow().clone()),
        }
    }

    fn get(&self) -> Option<Arc<dyn RemoteEmbeddingSource>> {
        #[cfg(test)]
        {
            self.fixed.clone()
        }
        #[cfg(not(test))]
        {
            SOURCE
                .read()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone()
        }
    }
}

struct Opened {
    provider: Arc<dyn EmbeddingProvider>,
    host: String,
    key: EmbeddingIndexKey,
    index_id: i64,
}

struct Run {
    started: Instant,
    started_unix: i64,
    host: String,
    messages: u64,
    passages: u64,
    bytes: u64,
}

struct Tracked {
    consent: RemoteConsent,
    config: RemoteConfig,
    opened: Option<Opened>,
    run: Option<Run>,
    before: Option<MailKey>,
    pass_version: Option<i64>,
    idle_version: Option<i64>,
    had_failures: bool,
    /// Send one message per request down to this key, to isolate an input
    /// the provider rejected inside a batch.
    single_until: Option<MailKey>,
    failures: HashMap<String, (String, i64)>,
    wait_until: Option<Instant>,
    backoff: Duration,
}

impl Tracked {
    fn new(consent: RemoteConsent, config: RemoteConfig) -> Self {
        Self {
            consent,
            config,
            opened: None,
            run: None,
            before: None,
            pass_version: None,
            idle_version: None,
            had_failures: false,
            single_until: None,
            failures: HashMap::new(),
            wait_until: None,
            backoff: RETRY_MIN,
        }
    }

    fn wait(&mut self, at_least: Option<Duration>) {
        let delay = at_least.unwrap_or(self.backoff).clamp(RETRY_MIN, RETRY_MAX);
        self.wait_until = Some(Instant::now() + delay);
        self.backoff = self.backoff.saturating_mul(2).min(RETRY_MAX);
    }

    fn restart_pass(&mut self) {
        self.before = None;
        self.pass_version = None;
        self.single_until = None;
        self.had_failures = false;
    }
}

/// Builds every consenting account's remote key on the indexer thread.
pub(super) struct RemoteWorker {
    path: PathBuf,
    slot: RemoteSlot,
    accounts: HashMap<AccountId, Tracked>,
    watch: Option<Connection>,
    last: Option<AccountId>,
}

enum Batch {
    /// Vectors were written or messages completed.
    Wrote,
    /// Nothing to do for this account now.
    Idle,
    /// The provider failed; wait before the next try.
    Wait,
    /// The account stopped sending.
    Stopped,
}

impl RemoteWorker {
    pub(super) fn new(path: &Path, slot: RemoteSlot) -> Self {
        Self {
            path: path.to_path_buf(),
            slot,
            accounts: HashMap::new(),
            watch: None,
            last: None,
        }
    }

    /// Do one unit of remote work. Without an installed source this does
    /// nothing at all.
    pub(super) fn step(&mut self, conn: &Connection, stop: &AtomicBool) -> AfterBatch {
        // Without a source, leave the pace to the local side.
        let Some(source) = self.slot.get() else {
            return AfterBatch::Wait(super::IDLE_MAX);
        };
        match self.step_with(conn, source.as_ref(), stop) {
            Ok(kind) => kind,
            Err(_) => AfterBatch::Retry,
        }
    }

    /// Record the open runs as stopped. Called when the indexer stops.
    pub(super) fn finish(&mut self, conn: &Connection) {
        let ids: Vec<AccountId> = self.accounts.keys().cloned().collect();
        for id in ids {
            self.close(conn, &id, RemoteRunOutcome::Stopped);
        }
    }

    fn step_with(
        &mut self,
        conn: &Connection,
        source: &dyn RemoteEmbeddingSource,
        stop: &AtomicBool,
    ) -> Result<AfterBatch> {
        let consents = all_consents(conn)?;
        fall_back_without_consent(conn)?;

        let gone: Vec<AccountId> = self
            .accounts
            .iter()
            .filter(|(id, tracked)| {
                consents
                    .iter()
                    .all(|(account, consent)| account != *id || *consent != tracked.consent)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in gone {
            self.close(conn, &id, RemoteRunOutcome::Stopped);
            self.accounts.remove(&id);
        }

        let mut order: Vec<(AccountId, RemoteConsent)> = consents;
        if let Some(last) = &self.last {
            let next = order.partition_point(|(id, _)| id.as_str() <= last.as_str());
            order.rotate_left(next);
        }
        let mut wait: Option<Duration> = None;
        for (account, consent) in order {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let Some(config) = source.remote_config(&account) else {
                if self.accounts.contains_key(&account) {
                    self.close(conn, &account, RemoteRunOutcome::Stopped);
                    self.accounts.remove(&account);
                }
                continue;
            };
            let tracked = self
                .accounts
                .entry(account.clone())
                .or_insert_with(|| Tracked::new(consent.clone(), config.clone()));
            if tracked.config != config {
                self.close(conn, &account, RemoteRunOutcome::Stopped);
                self.accounts
                    .insert(account.clone(), Tracked::new(consent, config));
            }
            let tracked = self.accounts.get(&account).expect("tracked above");
            if let Some(at) = tracked.wait_until {
                let now = Instant::now();
                if at > now {
                    let left = at - now;
                    wait = Some(wait.map_or(left, |wait| wait.min(left)));
                    continue;
                }
            }
            if tracked.opened.is_none() && !self.open(conn, source, &account, stop)? {
                if let Some(at) = self.accounts.get(&account).and_then(|t| t.wait_until) {
                    let left = at.saturating_duration_since(Instant::now());
                    wait = Some(wait.map_or(left, |wait| wait.min(left)));
                }
                continue;
            }
            match self.build(conn, &account, stop)? {
                Batch::Wrote => {
                    self.last = Some(account);
                    return Ok(AfterBatch::Progress);
                }
                Batch::Stopped => {
                    self.accounts.remove(&account);
                    return Ok(AfterBatch::Progress);
                }
                Batch::Idle | Batch::Wait => {}
            }
            if let Some(at) = self.accounts.get(&account).and_then(|t| t.wait_until) {
                let left = at.saturating_duration_since(Instant::now());
                wait = Some(wait.map_or(left, |wait| wait.min(left)));
            }
        }
        Ok(wait.map_or(AfterBatch::Idle, AfterBatch::Wait))
    }

    /// Open the account's provider and select its key. Returns whether the
    /// account is ready to build.
    fn open(
        &mut self,
        conn: &Connection,
        source: &dyn RemoteEmbeddingSource,
        account: &AccountId,
        stop: &AtomicBool,
    ) -> Result<bool> {
        let tracked = self.accounts.get(account).expect("tracked");
        let (config, consent) = (tracked.config.clone(), tracked.consent.clone());
        let opened = self
            .watching(account, &consent, stop, |cancel| {
                source.open(account, &config, &consent, cancel)
            })
            .unwrap_or(Err(EmbedError::Retryable { retry_after: None }));
        let tracked = self.accounts.get_mut(account).expect("tracked");
        let opened = match opened {
            Ok(opened) => opened,
            Err(error) => {
                set_remote_target_problem(conn, account)?;
                tracked.wait(match error {
                    EmbedError::Retryable { retry_after } => retry_after,
                    _ => None,
                });
                return Ok(false);
            }
        };
        let identity = opened.provider.identity();
        if identity.kind != ProviderKind::Remote
            || identity.dims == 0
            || !consent.covers(&opened.host, &identity.model, opened.plain_http)
            || remote_consent(conn, account)?.as_ref() != Some(&consent)
        {
            // Not what the account agreed to. Drop it without a request.
            tracked.wait(Some(RETRY_MAX));
            return Ok(false);
        }
        let active = active_key_on(conn, account)?;
        let authorized = active.filter(|active| {
            active.provider.kind == ProviderKind::Local || active.provider == identity
        });
        select_on(
            conn,
            account,
            Some(&identity),
            authorized.as_ref().map(|key| &key.provider),
        )?;
        let key = EmbeddingIndexKey {
            account: account.clone(),
            provider: identity,
        };
        let Some(index_id) = key_id_on(conn, &key)? else {
            return Ok(false);
        };
        tracked.opened = Some(Opened {
            provider: opened.provider,
            host: opened.host,
            key,
            index_id,
        });
        tracked.backoff = RETRY_MIN;
        tracked.wait_until = None;
        tracked.restart_pass();
        tracked.idle_version = None;
        Ok(true)
    }

    fn build(
        &mut self,
        conn: &Connection,
        account: &AccountId,
        stop: &AtomicBool,
    ) -> Result<Batch> {
        if !self.ensure_watch() {
            if let Some(tracked) = self.accounts.get_mut(account) {
                tracked.wait(None);
            }
            return Ok(Batch::Wait);
        }
        let version: i64 = conn.query_row("PRAGMA data_version", [], |row| row.get(0))?;
        let tracked = self.accounts.get_mut(account).expect("tracked");
        let Some(opened) = tracked.opened.as_ref() else {
            return Ok(Batch::Idle);
        };
        let index_id = opened.index_id;
        if tracked.idle_version == Some(version) {
            return Ok(Batch::Idle);
        }
        // Another writer may have moved the selection, for example to local.
        if !targets(conn, account, index_id)? {
            self.close(conn, account, RemoteRunOutcome::Stopped);
            return Ok(Batch::Stopped);
        }
        let start_version = *tracked.pass_version.get_or_insert(version);
        let page = super::keyed::missing_page(conn, index_id, account, tracked.before)?;
        if page.is_empty() {
            let changed = tracked.before.is_some() && start_version != version;
            let failed = tracked.had_failures;
            tracked.restart_pass();
            if failed {
                tracked.wait(Some(FAILED_RETRY));
                tracked.backoff = RETRY_MIN;
            } else if !changed {
                tracked.idle_version = Some(version);
            }
            // Retire older keys only after a clean, complete pass.
            if !failed && !changed {
                queue_retired_indexes(conn, index_id)?;
            }
            if !changed {
                self.end_run(conn, account, RemoteRunOutcome::Completed);
            }
            return Ok(if changed { Batch::Wrote } else { Batch::Idle });
        }

        let limits = opened.provider.limits();
        let single = tracked.single_until.is_some();
        let max_batch = if single {
            1
        } else {
            limits.max_batch.clamp(1, INDEX_BATCH)
        };
        let mut batch: Vec<Candidate> = Vec::new();
        let mut empty: Vec<Candidate> = Vec::new();
        let mut bytes = 0usize;
        let mut last = None;
        for (key, message) in page {
            let Some((body, input)) =
                input_text(conn, account, &message, limits.max_chars_per_input)?
            else {
                last = Some(key);
                continue;
            };
            let candidate = Candidate {
                hash: body_hash(&body),
                message,
                body,
                input,
            };
            if candidate.input.trim().is_empty() {
                empty.push(candidate);
                last = Some(key);
                continue;
            }
            if !batch.is_empty()
                && (batch.len() >= max_batch
                    || bytes.saturating_add(candidate.input.len()) > MAX_BATCH_TEXT_BYTES)
            {
                break;
            }
            bytes = bytes.saturating_add(candidate.input.len());
            batch.push(candidate);
            last = Some(key);
        }

        let mut wrote = write_rows(conn, account, index_id, &empty, None)?;
        let mut outcome = Batch::Idle;
        if !batch.is_empty() {
            // The account may have withdrawn since the last check.
            if remote_consent(conn, account)?.as_ref() != Some(&tracked.consent) {
                self.close(conn, account, RemoteRunOutcome::Stopped);
                return Ok(Batch::Stopped);
            }
            let provider = Arc::clone(&opened.provider);
            let host = opened.host.clone();
            let consent = tracked.consent.clone();
            let run = tracked.run.get_or_insert_with(|| Run {
                started: Instant::now(),
                started_unix: unix_now(),
                host,
                messages: 0,
                passages: 0,
                bytes: 0,
            });
            run.passages += batch.len() as u64;
            run.bytes += bytes as u64;
            let passages: Vec<Passage<'_>> = batch
                .iter()
                .map(|candidate| Passage {
                    text: &candidate.input,
                })
                .collect();
            let result = self
                .watching(account, &consent, stop, |cancel| {
                    provider.embed_batch_until(&passages, cancel)
                })
                .unwrap_or(Err(EmbedError::Retryable { retry_after: None }));
            drop(passages);
            // Results that arrive after a withdrawal or a stop are dropped.
            if stop.load(Ordering::Relaxed)
                || remote_consent(conn, account)?.as_ref() != Some(&consent)
            {
                self.close(conn, account, RemoteRunOutcome::Stopped);
                return Ok(Batch::Stopped);
            }
            let tracked = self.accounts.get_mut(account).expect("tracked");
            let dims = provider.identity().dims;
            match result {
                Ok(vectors)
                    if vectors.len() == batch.len()
                        && vectors
                            .iter()
                            .all(|v| v.len() == dims && v.iter().all(|x| x.is_finite())) =>
                {
                    let written = write_rows(conn, account, index_id, &batch, Some(&vectors))?;
                    if let Some(run) = tracked.run.as_mut() {
                        run.messages += written as u64;
                    }
                    wrote += written;
                    tracked.backoff = RETRY_MIN;
                    set_build_problem(conn, index_id, None)?;
                }
                Err(EmbedError::Rejected { .. }) if batch.len() > 1 => {
                    // Try this page one message at a time.
                    tracked.single_until = last;
                    return Ok(Batch::Wrote);
                }
                Err(EmbedError::Rejected { .. }) => {
                    let candidate = &batch[0];
                    let entry = tracked
                        .failures
                        .entry(candidate.message.clone())
                        .or_insert_with(|| (candidate.hash.clone(), 0));
                    if entry.0 != candidate.hash {
                        *entry = (candidate.hash.clone(), 0);
                    }
                    entry.1 += 1;
                    if entry.1 >= MAX_EMBED_FAILURES {
                        // Give up on this input: complete it with no passages.
                        tracked.failures.remove(&candidate.message);
                        wrote += write_rows(conn, account, index_id, &batch, None)?;
                    } else {
                        tracked.had_failures = true;
                    }
                }
                Err(EmbedError::Retryable { retry_after }) => {
                    tracked.wait(retry_after);
                    return Ok(Batch::Wait);
                }
                Ok(_)
                | Err(EmbedError::Fatal { .. } | EmbedError::Unavailable | EmbedError::Invalid) => {
                    set_build_problem(
                        conn,
                        index_id,
                        Some(EmbeddingIndexProblem::ProviderUnavailable),
                    )?;
                    self.end_run(conn, account, RemoteRunOutcome::Failed);
                    let tracked = self.accounts.get_mut(account).expect("tracked");
                    tracked.opened = None;
                    tracked.wait(None);
                    return Ok(Batch::Wait);
                }
            }
            outcome = Batch::Wrote;
        }

        let tracked = self.accounts.get_mut(account).expect("tracked");
        if let Some(last) = last {
            tracked.before = Some(last);
            if tracked
                .single_until
                .is_some_and(|until| (last.date_unix, last.rowid) <= (until.date_unix, until.rowid))
            {
                tracked.single_until = None;
            }
        }
        if wrote > 0 {
            Store::promote_embedding_index_on(conn, &tracked.opened.as_ref().expect("open").key)?;
            outcome = Batch::Wrote;
        }
        if tracked
            .run
            .as_ref()
            .is_some_and(|run| run.started.elapsed() >= MAX_RUN)
        {
            self.end_run(conn, account, RemoteRunOutcome::Completed);
        }
        Ok(outcome)
    }

    /// Run `call` while a watcher cancels it once the account's consent
    /// changes or the indexer stops.
    /// Open the watcher's connection. Without it nothing is sent, since a
    /// withdrawal could not cancel a request in flight.
    fn ensure_watch(&mut self) -> bool {
        if self.watch.is_none() {
            self.watch = Connection::open(&self.path).ok();
            if let Some(watch) = &self.watch {
                let _ = watch.busy_timeout(Duration::from_millis(50));
            }
        }
        self.watch.is_some()
    }

    /// Run `call` while a watcher cancels it once the account's consent
    /// changes or the indexer stops. `None` without a watcher connection.
    fn watching<T>(
        &mut self,
        account: &AccountId,
        consent: &RemoteConsent,
        stop: &AtomicBool,
        call: impl FnOnce(&AtomicBool) -> T,
    ) -> Option<T> {
        if !self.ensure_watch() {
            return None;
        }
        let watch = self.watch.as_mut()?;
        let cancel = AtomicBool::new(false);
        let done = AtomicBool::new(false);
        let (cancel_flag, done_flag) = (&cancel, &done);
        Some(thread::scope(|scope| {
            let watcher = scope.spawn(move || {
                while !done_flag.load(Ordering::Relaxed) {
                    // A consent that cannot be read counts as withdrawn.
                    let withdrawn = !remote_consent(&*watch, account)
                        .is_ok_and(|current| current.as_ref() == Some(consent));
                    if withdrawn || stop.load(Ordering::Relaxed) {
                        cancel_flag.store(true, Ordering::Relaxed);
                        return;
                    }
                    thread::park_timeout(WATCH_INTERVAL);
                }
            });
            // Release the watcher as soon as the call returns or panics.
            let _done = Done(&done, watcher.thread().clone());
            call(&cancel)
        }))
    }

    fn end_run(&mut self, conn: &Connection, account: &AccountId, outcome: RemoteRunOutcome) {
        let Some(tracked) = self.accounts.get_mut(account) else {
            return;
        };
        let Some(run) = tracked.run.take() else {
            return;
        };
        // A failed write loses one ledger row, never mail.
        let _ = begin_immediate(conn)
            .map_err(crate::Error::from)
            .and_then(|tx| {
                insert_run(
                    &tx,
                    account,
                    &RemoteEmbeddingRun {
                        started_unix: run.started_unix,
                        ended_unix: unix_now(),
                        host: run.host,
                        messages: run.messages,
                        passages: run.passages,
                        bytes: run.bytes,
                        outcome,
                    },
                )?;
                tx.commit().map_err(crate::Error::from)
            });
    }

    fn close(&mut self, conn: &Connection, account: &AccountId, outcome: RemoteRunOutcome) {
        self.end_run(conn, account, outcome);
        if let Some(tracked) = self.accounts.get_mut(account) {
            tracked.opened = None;
        }
    }
}

struct Done<'a>(&'a AtomicBool, thread::Thread);

impl Drop for Done<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
        self.1.unpark();
    }
}

struct Candidate {
    message: String,
    body: String,
    hash: String,
    input: String,
}

/// The stored body and the text sent for it, cut to the provider's limit.
fn input_text(
    conn: &Connection,
    account: &AccountId,
    message: &str,
    max_chars: usize,
) -> Result<Option<(String, String)>> {
    let Some(body) = super::message_body(conn, account.as_str(), message)? else {
        return Ok(None);
    };
    let end = body
        .char_indices()
        .nth(max_chars.max(1))
        .map_or(body.len(), |(at, _)| at);
    let input = body[..end].to_owned();
    Ok(Some((body, input)))
}

/// Write completed messages for the selected key. Returns how many were
/// written. A row is skipped if the key is no longer the target, the body
/// changed, or the message already has a result.
fn write_rows(
    conn: &Connection,
    account: &AccountId,
    index_id: i64,
    rows: &[Candidate],
    vectors: Option<&[Vec<f32>]>,
) -> Result<usize> {
    if rows.is_empty() {
        return Ok(0);
    }
    let tx = begin_immediate(conn)?;
    let mut written = 0;
    for (i, row) in rows.iter().enumerate() {
        let current: bool = tx
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM embedding_index_selection s
                 JOIN messages m ON m.account_id = s.account_id
                 WHERE s.account_id = ?1 AND s.target_id = ?2 AND m.message_id = ?3
                   AND COALESCE(m.body_text, m.snippet) = ?4
                   AND NOT EXISTS (SELECT 1 FROM embedding_index_messages e
                                   WHERE e.index_id = ?2 AND e.message_id = ?3))",
            )?
            .query_row(
                params![account.as_str(), index_id, row.message, row.body],
                |r| r.get(0),
            )?;
        if !current {
            continue;
        }
        tx.prepare_cached(
            "INSERT INTO embedding_index_messages (index_id, account_id, message_id, input_hash)
             VALUES (?1, ?2, ?3, 'body:' || ?4)",
        )?
        .execute(params![index_id, account.as_str(), row.message, row.hash])?;
        if let Some(vector) = vectors.map(|vectors| &vectors[i]) {
            tx.prepare_cached(
                "INSERT INTO embedding_index_passages (index_id, message_id, ordinal, dims, vector)
                 VALUES (?1, ?2, 0, ?3, ?4)",
            )?
            .execute(params![
                index_id,
                row.message,
                vector.len() as i64,
                super::encode_vector(vector)
            ])?;
        }
        dequeue_message(&tx, account.as_str(), &row.message)?;
        written += 1;
    }
    tx.commit()?;
    Ok(written)
}

fn all_consents(conn: &Connection) -> Result<Vec<(AccountId, RemoteConsent)>> {
    let mut select = conn.prepare_cached(
        "SELECT account_id, host, model, plain_http FROM embedding_remote_consent
         ORDER BY account_id",
    )?;
    let rows = select.query_map([], |row| {
        Ok((
            AccountId(row.get(0)?),
            RemoteConsent {
                host: row.get(1)?,
                model: row.get(2)?,
                plain_http: row.get(3)?,
            },
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Whether `index_id` is still the account's build target.
fn targets(conn: &Connection, account: &AccountId, index_id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM embedding_index_selection
             WHERE account_id = ?1 AND target_id = ?2)",
        )?
        .query_row(params![account.as_str(), index_id], |row| row.get(0))?)
}

/// An account without consent must not build or search a remote key. Keep a
/// local target or active key, otherwise fall back to keyword search.
fn fall_back_without_consent(conn: &Connection) -> Result<()> {
    let mut select = conn.prepare_cached(
        "SELECT s.account_id, t.provider_kind = 'local' FROM embedding_index_selection s
         JOIN embedding_index_keys t ON t.id = s.target_id
         LEFT JOIN embedding_index_keys a ON a.id = s.active_id
         WHERE (t.provider_kind = 'remote' OR a.provider_kind = 'remote')
           AND NOT EXISTS (SELECT 1 FROM embedding_remote_consent c
                           WHERE c.account_id = s.account_id)",
    )?;
    let accounts = select
        .query_map([], |row| {
            Ok((AccountId(row.get(0)?), row.get::<_, bool>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(select);
    for (account, target_is_local) in accounts {
        let active =
            active_key_on(conn, &account)?.filter(|key| key.provider.kind == ProviderKind::Local);
        let target = if target_is_local {
            selected_target(conn, &account)?
        } else if active.is_some() {
            active.clone()
        } else {
            // After a remote key took over, go back to the newest local
            // index still stored, which may only need new mail added.
            newest_local_key(conn, &account)?
        };
        select_on(
            conn,
            &account,
            target.as_ref().map(|key| &key.provider),
            active.as_ref().map(|key| &key.provider),
        )?;
        if active.is_none()
            && let Some(target) = &target
        {
            Store::promote_embedding_index_on(conn, target)?;
        }
    }
    Ok(())
}

fn newest_local_key(conn: &Connection, account: &AccountId) -> Result<Option<EmbeddingIndexKey>> {
    let id: Option<i64> = conn
        .prepare_cached(
            "SELECT id FROM embedding_index_keys
             WHERE account_id = ?1 AND provider_kind = 'local' ORDER BY id DESC LIMIT 1",
        )?
        .query_row([account.as_str()], |row| row.get(0))
        .map(Some)
        .or_else(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            error => Err(error),
        })?;
    id.map(|id| crate::store::embedding_indexes::key_by_id_on(conn, account, id))
        .transpose()
}

fn selected_target(conn: &Connection, account: &AccountId) -> Result<Option<EmbeddingIndexKey>> {
    crate::store::embedding_indexes::target_key_on(conn, account)
}

/// Pause the account's remote target, if it has one, after a failed open.
fn set_remote_target_problem(conn: &Connection, account: &AccountId) -> Result<()> {
    let target: Option<i64> = conn
        .prepare_cached(
            "SELECT k.id FROM embedding_index_selection s
             JOIN embedding_index_keys k ON k.id = s.target_id
             WHERE s.account_id = ?1 AND k.provider_kind = 'remote'",
        )?
        .query_row([account.as_str()], |row| row.get(0))
        .map(Some)
        .or_else(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            error => Err(error),
        })?;
    if let Some(index_id) = target {
        set_build_problem(
            conn,
            index_id,
            Some(EmbeddingIndexProblem::ProviderUnavailable),
        )?;
    }
    Ok(())
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::{Account, BackendKind, EmbeddingLimits, MessageId, ProviderId};

    const HOST: &str = "embed.example.test";
    const MODEL: &str = "fake-embed";

    #[derive(Default)]
    struct FakeProvider {
        /// Texts of every request, in order.
        calls: Mutex<Vec<Vec<String>>>,
        /// Hold each request until it is cancelled.
        block: AtomicBool,
        in_flight: AtomicBool,
        cancelled: AtomicUsize,
    }

    impl EmbeddingProvider for FakeProvider {
        fn identity(&self) -> ProviderId {
            ProviderId {
                kind: ProviderKind::Remote,
                model: MODEL.into(),
                dims: 2,
                revision: "endpoint-hash".into(),
            }
        }

        fn limits(&self) -> EmbeddingLimits {
            EmbeddingLimits {
                max_input_tokens: 512,
                max_batch: 2,
                max_chars_per_input: 1536,
            }
        }

        fn embed_batch(
            &self,
            passages: &[Passage<'_>],
        ) -> std::result::Result<Vec<Vec<f32>>, EmbedError> {
            self.embed_batch_until(passages, &AtomicBool::new(false))
        }

        fn embed_batch_until(
            &self,
            passages: &[Passage<'_>],
            cancel: &AtomicBool,
        ) -> std::result::Result<Vec<Vec<f32>>, EmbedError> {
            self.calls
                .lock()
                .unwrap()
                .push(passages.iter().map(|p| p.text.to_owned()).collect());
            if self.block.load(Ordering::Relaxed) {
                self.in_flight.store(true, Ordering::Relaxed);
                while !cancel.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(5));
                }
                self.in_flight.store(false, Ordering::Relaxed);
                self.cancelled.fetch_add(1, Ordering::Relaxed);
                return Err(EmbedError::Retryable { retry_after: None });
            }
            Ok(passages.iter().map(|_| vec![0.6, 0.8]).collect())
        }

        fn embed_query(&self, _: &str) -> std::result::Result<Vec<f32>, EmbedError> {
            Ok(vec![0.6, 0.8])
        }
    }

    struct FakeSource {
        config: Mutex<Option<RemoteConfig>>,
        /// The host the opened provider reports.
        host: Mutex<String>,
        opens: AtomicUsize,
        provider: Arc<FakeProvider>,
    }

    impl FakeSource {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                config: Mutex::new(Some(RemoteConfig::new(
                    format!("https://{HOST}/v1"),
                    MODEL.into(),
                ))),
                host: Mutex::new(HOST.into()),
                opens: AtomicUsize::new(0),
                provider: Arc::default(),
            })
        }

        fn sent(&self) -> Vec<Vec<String>> {
            self.provider.calls.lock().unwrap().clone()
        }
    }

    impl RemoteEmbeddingSource for FakeSource {
        fn remote_config(&self, _: &AccountId) -> Option<RemoteConfig> {
            self.config.lock().unwrap().clone()
        }

        fn open(
            &self,
            _: &AccountId,
            _: &RemoteConfig,
            _: &RemoteConsent,
            _: &AtomicBool,
        ) -> std::result::Result<OpenedRemote, EmbedError> {
            self.opens.fetch_add(1, Ordering::Relaxed);
            Ok(OpenedRemote {
                provider: Arc::clone(&self.provider) as Arc<dyn EmbeddingProvider>,
                host: self.host.lock().unwrap().clone(),
                plain_http: false,
            })
        }
    }

    fn work() -> AccountId {
        AccountId("work".into())
    }

    fn key() -> EmbeddingIndexKey {
        EmbeddingIndexKey {
            account: work(),
            provider: FakeProvider::default().identity(),
        }
    }

    fn consent(host: &str, model: &str) -> RemoteConsent {
        RemoteConsent {
            host: host.into(),
            model: model.into(),
            plain_http: false,
        }
    }

    fn add_message(store: &Store, id: &str, date: i64, body: &str) {
        store
            .conn
            .execute(
                "INSERT INTO messages (
                     account_id, message_id, remote_id, thread_id, references_header,
                     from_email, subject, date_unix, snippet, body_text, folders
                 ) VALUES ('work', ?1, ?1, ?1, '', 'sender@example.test', 'Subject', ?2, '', ?3,
                           'INBOX')",
                params![id, date, body],
            )
            .unwrap();
    }

    /// A mailbox at `path` with three messages and no consent, opened with
    /// `source` installed.
    fn mailbox(path: &Path, source: &Arc<FakeSource>) -> Store {
        testing_remote_source(Some(Arc::clone(source) as Arc<dyn RemoteEmbeddingSource>));
        let store = Store::open(path).unwrap();
        testing_remote_source(None);
        store
            .testing_seed_legacy_account(&Account {
                id: work(),
                display_name: "Work".into(),
                email: "work@example.test".into(),
                backend_kind: BackendKind::Bridge,
            })
            .unwrap();
        for (i, body) in [
            "first private body",
            "second private body",
            "third private body",
        ]
        .into_iter()
        .enumerate()
        {
            add_message(&store, &format!("m{i}@x"), 100 + i as i64, body);
        }
        store
    }

    fn reopen(path: &Path, source: &Arc<FakeSource>) -> Store {
        testing_remote_source(Some(Arc::clone(source) as Arc<dyn RemoteEmbeddingSource>));
        let store = Store::open_existing(path).unwrap();
        testing_remote_source(None);
        store
    }

    fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
        let start = Instant::now();
        while !ready() {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "timed out: {what}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn indexed(store: &Store, id: &str) -> Option<Vec<Vec<f32>>> {
        store
            .indexed_passages(&key(), &MessageId::new(id))
            .unwrap()
            .map(|indexed| indexed.vectors)
    }

    #[test]
    fn nothing_is_sent_without_consent_and_consent_starts_a_remote_build() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("mail.db");
        let source = FakeSource::new();
        let store = mailbox(&path, &source);
        thread::sleep(Duration::from_millis(300));
        assert_eq!(source.opens.load(Ordering::Relaxed), 0);
        assert!(source.sent().is_empty());
        store
            .grant_remote_embedding_consent(&work(), &consent(HOST, MODEL), 1)
            .unwrap();
        drop(store);

        let store = reopen(&path, &source);
        wait_until("remote index", || {
            (0..3).all(|i| indexed(&store, &format!("m{i}@x")).is_some())
        });
        assert_eq!(indexed(&store, "m0@x").unwrap(), vec![vec![0.6, 0.8]]);
        let sent: Vec<String> = source.sent().into_iter().flatten().collect();
        assert_eq!(sent.len(), 3);
        assert!(sent.contains(&"first private body".to_owned()));
        // Batches respect the provider's limit.
        assert!(source.sent().iter().all(|batch| batch.len() <= 2));
        wait_until("promotion", || {
            store.active_embedding_index(&work()).unwrap() == Some(key())
        });

        wait_until("ledger row", || {
            !store
                .remote_embedding_ledger(&work(), 10)
                .unwrap()
                .is_empty()
        });
        let run = &store.remote_embedding_ledger(&work(), 10).unwrap()[0];
        assert_eq!(run.host, HOST);
        assert_eq!(run.outcome, RemoteRunOutcome::Completed);
        assert_eq!((run.messages, run.passages), (3, 3));
        let bytes: usize = sent.iter().map(String::len).sum();
        assert_eq!(run.bytes, bytes as u64);
    }

    #[test]
    fn a_consent_for_another_host_or_model_sends_nothing() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("mail.db");
        let source = FakeSource::new();
        let store = mailbox(&path, &source);
        store
            .grant_remote_embedding_consent(&work(), &consent("other.example.test", MODEL), 1)
            .unwrap();
        drop(store);
        let store = reopen(&path, &source);
        wait_until("open attempt", || source.opens.load(Ordering::Relaxed) > 0);
        thread::sleep(Duration::from_millis(200));
        assert!(source.sent().is_empty());
        assert_eq!(store.active_embedding_index(&work()).unwrap(), None);

        store
            .grant_remote_embedding_consent(&work(), &consent(HOST, "other-model"), 2)
            .unwrap();
        drop(store);
        let opens = source.opens.load(Ordering::Relaxed);
        let store = reopen(&path, &source);
        wait_until("second open attempt", || {
            source.opens.load(Ordering::Relaxed) > opens
        });
        thread::sleep(Duration::from_millis(200));
        assert!(source.sent().is_empty());
        assert!(
            store
                .remote_embedding_ledger(&work(), 10)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_new_host_needs_fresh_consent() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("mail.db");
        let source = FakeSource::new();
        let store = mailbox(&path, &source);
        store
            .grant_remote_embedding_consent(&work(), &consent(HOST, MODEL), 1)
            .unwrap();
        drop(store);
        let store = reopen(&path, &source);
        wait_until("remote index", || indexed(&store, "m2@x").is_some());
        let before = source.sent().len();

        // The settings now point at another host; the stored consent does not cover it.
        *source.config.lock().unwrap() = Some(RemoteConfig::new(
            "https://new.example.test/v1".into(),
            MODEL.into(),
        ));
        *source.host.lock().unwrap() = "new.example.test".into();
        add_message(&store, "m3@x", 200, "fourth private body");
        // Reopen so the test does not wait out the indexer's idle backoff.
        drop(store);
        let store = reopen(&path, &source);
        wait_until("reopen attempt", || {
            source.opens.load(Ordering::Relaxed) >= 2
        });
        thread::sleep(Duration::from_millis(200));
        assert_eq!(source.sent().len(), before);
        assert!(indexed(&store, "m3@x").is_none());
    }

    #[test]
    fn withdrawing_consent_cancels_a_request_in_flight_and_discards_it() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("mail.db");
        let source = FakeSource::new();
        source.provider.block.store(true, Ordering::Relaxed);
        let store = mailbox(&path, &source);
        store
            .grant_remote_embedding_consent(&work(), &consent(HOST, MODEL), 1)
            .unwrap();
        drop(store);
        let store = reopen(&path, &source);
        wait_until("request in flight", || {
            source.provider.in_flight.load(Ordering::Relaxed)
        });
        assert!(store.withdraw_remote_embedding_consent(&work()).unwrap());
        wait_until("cancellation", || {
            source.provider.cancelled.load(Ordering::Relaxed) == 1
        });
        let sent = source.sent().len();
        wait_until("stopped run in the ledger", || {
            store
                .remote_embedding_ledger(&work(), 10)
                .unwrap()
                .first()
                .is_some_and(|run| run.outcome == RemoteRunOutcome::Stopped)
        });
        let run = &store.remote_embedding_ledger(&work(), 10).unwrap()[0];
        assert_eq!(run.messages, 0);
        assert!(run.passages > 0);
        wait_until("remote selection cleared", || {
            store.embedding_index_status(&work()).unwrap().is_none()
        });
        thread::sleep(Duration::from_millis(200));
        assert_eq!(source.sent().len(), sent);
        assert!((0..3).all(|i| indexed(&store, &format!("m{i}@x")).is_none()));
    }

    #[test]
    fn withdrawing_after_a_remote_takeover_restores_the_local_index() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("mail.db");
        let source = FakeSource::new();
        let store = mailbox(&path, &source);
        let local = EmbeddingIndexKey {
            account: work(),
            provider: ProviderId {
                kind: ProviderKind::Local,
                model: "local-test".into(),
                dims: 2,
                revision: "1".into(),
            },
        };
        store
            .select_embedding_index(&work(), Some(&local.provider), None)
            .unwrap();
        for (i, body) in [
            "first private body",
            "second private body",
            "third private body",
        ]
        .into_iter()
        .enumerate()
        {
            assert!(
                store
                    .replace_indexed_passages(
                        &local,
                        &MessageId::new(format!("m{i}@x")),
                        crate::EmbeddingInput {
                            subject: "Subject",
                            body,
                            hash: "h",
                        },
                        &[vec![1.0, 0.0]],
                    )
                    .unwrap()
            );
        }
        assert!(store.promote_embedding_index(&local).unwrap());
        store
            .grant_remote_embedding_consent(&work(), &consent(HOST, MODEL), 1)
            .unwrap();
        drop(store);
        let store = reopen(&path, &source);
        wait_until("remote takeover", || {
            store.active_embedding_index(&work()).unwrap() == Some(key())
        });
        store.withdraw_remote_embedding_consent(&work()).unwrap();
        wait_until("local index restored", || {
            store.active_embedding_index(&work()).unwrap() == Some(local.clone())
        });
    }

    #[test]
    fn without_a_source_remote_selections_are_left_alone() {
        let store = Store::open_in_memory().unwrap();
        let mut worker = RemoteWorker::new(Path::new(":memory:"), RemoteSlot { fixed: None });
        assert!(matches!(
            worker.step(&store.conn, &AtomicBool::new(false)),
            AfterBatch::Wait(super::super::IDLE_MAX)
        ));
    }
}
