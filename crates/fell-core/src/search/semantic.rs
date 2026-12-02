//! The semantic half of hybrid search.
//!
//! Search embeds the query only with a real sentence model, never with the
//! `local-hash-v1` placeholder. When no model is installed this module is
//! [`State::Off`] from the start and search is exactly keyword search.
//!
//! The vectors the indexer stored for that model are kept in memory as one
//! packed int8 matrix, one row per message with a scale per row (384 bytes
//! plus 4 for a MiniLM row, so about 39 MB at 100k messages). A query is a
//! brute-force dot product over the rows of one account. The matrix is loaded
//! once per store, in one read transaction, and then follows the index
//! through bounded SQLite change logs. Each matrix reads the entries past
//! the last one it applied in its own log. A search that falls further behind
//! reloads the matrix.
//!
//! Everything here reads. In WAL mode a read never waits for a writer, so
//! search does not block on the indexer or sync.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags, OptionalExtension, ToSql, params};

use crate::embed::{CHANGES_KEPT, EmbedderId, EmbedderSource, SendEmbedder};
use crate::store::embedding_indexes::{SearchSelection, search_selection};
use crate::{AccountId, ProviderKind, Result};

/// Cosine similarity below which a message is not related to the query.
/// Unrelated mail scores about 0 to 0.2 with all-MiniLM-L6-v2.
pub(crate) const MIN_SIMILARITY: f32 = 0.3;
/// Threads the semantic side brings to the fusion.
pub(crate) const SEMANTIC_THREADS: usize = 50;
/// How long a model that is installed but did not load stays off before a
/// search tries it again.
const RETRY_LOAD: Duration = Duration::from_secs(60);

/// Query model and vector matrix for one store.
pub(crate) struct Semantic {
    source: EmbedderSource,
    state: State,
    /// Tests: [`Semantic::warm`] was called, whatever it then did.
    #[cfg(any(test, feature = "test-utils"))]
    pub(crate) warm_asked: bool,
}

enum State {
    /// A model is installed. Nothing is loaded until a search or a warm-up.
    Unstarted,
    /// Loading on a background thread.
    Warming(JoinHandle<State>),
    Loaded(Box<Loaded>),
    /// No model is installed, or the installed one is the placeholder.
    Off,
    /// The files are there but did not load. Tried again after [`RETRY_LOAD`].
    Failed(Instant),
}

struct Loaded {
    embedder: SendEmbedder,
    index: Option<VectorIndex>,
}

/// What a search needs: the query model and the matrix of its vectors.
pub(crate) struct Ready<'a> {
    embedder: &'a dyn crate::BodyEmbedder,
    pub(crate) index: &'a VectorIndex,
}

impl Semantic {
    pub(crate) fn new(source: EmbedderSource) -> Self {
        // A stat, not a hash. The hash is checked when the model is loaded.
        let state = if source.may_be_semantic() {
            State::Unstarted
        } else {
            State::Off
        };
        Self {
            source,
            state,
            #[cfg(any(test, feature = "test-utils"))]
            warm_asked: false,
        }
    }

    /// Start loading the model and the matrix on a background thread with
    /// its own read-only connection, so the first search does not wait for
    /// it. Does nothing when there is no model or it is already loading.
    pub(crate) fn warm(&mut self, path: Option<&Path>) {
        #[cfg(any(test, feature = "test-utils"))]
        {
            self.warm_asked = true;
        }
        let (State::Unstarted, Some(path)) = (&self.state, path) else {
            return;
        };
        let source = self.source.clone();
        let path = path.to_path_buf();
        let spawned = std::thread::Builder::new()
            .name("fell-search-warm".into())
            .spawn(move || match open_reader(&path) {
                Ok(conn) => warm(&source, &conn).unwrap_or(State::Unstarted),
                Err(_) => State::Unstarted,
            });
        if let Ok(handle) = spawned {
            self.state = State::Warming(handle);
        }
    }

    /// Join the warm-up or load the model before opening a search snapshot.
    /// An account without a searchable index can fall back immediately.
    pub(crate) fn prepare_model(&mut self, conn: &Connection, account: &AccountId) {
        loop {
            match &self.state {
                State::Loaded(_) | State::Off => return,
                State::Failed(at) if at.elapsed() < RETRY_LOAD => return,
                _ => {}
            }
            if !can_load_local(conn, account) {
                return;
            }
            self.state = match std::mem::replace(&mut self.state, State::Off) {
                State::Warming(handle) => handle
                    .join()
                    .unwrap_or_else(|_| State::Failed(Instant::now())),
                _ => load_model(&self.source),
            };
        }
    }

    /// Recheck the selection and refresh the matrix in the search snapshot.
    pub(crate) fn ready(&mut self, conn: &Connection, account: &AccountId) -> Option<Ready<'_>> {
        let State::Loaded(loaded) = &mut self.state else {
            return None;
        };
        let selection = search_selection(conn, account).ok()?;
        // A failed index read leaves search keyword only. The next call
        // retries without advancing the change-log cursor.
        let index = loaded.index_for(conn, account, selection).ok()??;
        index.refresh(conn).ok()?;
        Some(Ready {
            embedder: loaded.embedder.as_ref(),
            index: loaded.index.as_ref()?,
        })
    }
}

impl Semantic {
    /// Search with `embedder` from now on, over the vectors it stored.
    #[cfg(any(test, feature = "test-utils"))]
    pub(crate) fn use_embedder(&mut self, embedder: SendEmbedder, conn: &Connection) -> Result<()> {
        let index = VectorIndex::load(conn, embedder.id(), embedder.dims())?;
        self.state = State::Loaded(Box::new(Loaded {
            embedder,
            index: Some(index),
        }));
        Ok(())
    }

    /// Tests: rows, matrix bytes, and key bytes of the loaded matrix.
    #[cfg(test)]
    pub(crate) fn sizes(
        &mut self,
        conn: &Connection,
        account: &AccountId,
    ) -> Option<(usize, usize, usize)> {
        self.prepare_model(conn, account);
        let ready = self.ready(conn, account)?;
        Some((
            ready.index.len(),
            ready.index.matrix_bytes(),
            ready.index.key_bytes(),
        ))
    }
}

pub(crate) fn open_reader(path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_secs(1))?;
    Ok(conn)
}

fn can_load_local(conn: &Connection, account: &AccountId) -> bool {
    match search_selection(conn, account) {
        Ok(SearchSelection::Legacy) => true,
        Ok(SearchSelection::Active(_, provider)) => provider.kind == ProviderKind::Local,
        _ => false,
    }
}

fn warm(source: &EmbedderSource, conn: &Connection) -> Result<State> {
    let accounts = {
        let mut accounts = conn.prepare("SELECT id FROM accounts ORDER BY id")?;
        accounts
            .query_map([], |row| row.get(0).map(AccountId))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    if !accounts.iter().any(|account| can_load_local(conn, account)) {
        return Ok(State::Unstarted);
    }
    let mut state = load_model(source);
    if let State::Loaded(loaded) = &mut state {
        // The model can take a while to load. Start the read snapshot after
        // that and recheck the selection before loading its vectors.
        let snapshot = Snapshot::begin(conn)?;
        for account in &accounts {
            let selection = search_selection(conn, account)?;
            if loaded.index_for(conn, account, selection)?.is_some() {
                break;
            }
        }
        snapshot.commit()?;
    }
    Ok(state)
}

fn load_model(source: &EmbedderSource) -> State {
    match source.load_semantic() {
        Ok(Some(embedder)) => State::Loaded(Box::new(Loaded {
            embedder,
            index: None,
        })),
        Ok(None) => State::Off,
        Err(_) => State::Failed(Instant::now()),
    }
}

impl Loaded {
    fn index_for(
        &mut self,
        conn: &Connection,
        account: &AccountId,
        selection: SearchSelection,
    ) -> Result<Option<&mut VectorIndex>> {
        let id = self.embedder.id();
        let dims = self.embedder.dims();
        let source = match selection {
            SearchSelection::Legacy => VectorSource::Legacy(id),
            SearchSelection::Active(index_id, provider)
                if provider.kind == ProviderKind::Local
                    && provider.model == id.model
                    && provider.revision == id.version
                    && provider.dims == dims =>
            {
                VectorSource::Keyed(index_id, account.clone())
            }
            _ => {
                if self
                    .index
                    .as_ref()
                    .is_some_and(|index| match &index.source {
                        VectorSource::Legacy(_) => {
                            // Legacy shares one matrix across accounts. Keep
                            // it warm while another account still has rows.
                            index.account_slot(account.as_str()).is_some_and(|slot| {
                                let owned = index.rows[slot].len();
                                owned > 0 && owned == index.len()
                            })
                        }
                        VectorSource::Keyed(_, owner) => owner == account,
                    })
                {
                    self.index = None;
                }
                return Ok(None);
            }
        };
        if self
            .index
            .as_ref()
            .is_none_or(|index| index.source != source)
        {
            self.index = None;
            self.index = Some(VectorIndex::load_from(conn, source, dims)?);
        }
        Ok(self.index.as_mut())
    }
}

impl Ready<'_> {
    /// The query's vector, or `None` when the model gave none (an error, or
    /// text with no word pieces).
    pub(crate) fn embed_query(&self, text: &str) -> Option<Vec<f32>> {
        let values = self.embedder.embed(text).ok()?;
        (values.len() == self.index.dims && values.iter().any(|value| *value != 0.0))
            .then_some(values)
    }
}

/// A read transaction of its own, or nothing when the connection is already
/// in one (a search holds one from the refresh to the last hit it reads).
/// Deferred: it never asks for the write lock.
pub(crate) struct Snapshot<'conn>(Option<rusqlite::Transaction<'conn>>);

impl<'conn> Snapshot<'conn> {
    pub(crate) fn begin(conn: &'conn Connection) -> Result<Self> {
        Ok(Self(if conn.is_autocommit() {
            Some(conn.unchecked_transaction()?)
        } else {
            None
        }))
    }

    pub(crate) fn commit(self) -> Result<()> {
        if let Some(tx) = self.0 {
            tx.commit()?;
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq)]
enum VectorSource {
    Legacy(EmbedderId),
    Keyed(i64, AccountId),
}

impl VectorSource {
    /// Legacy queries bind model and version. Keyed queries bind the
    /// numeric key and account instead. Both bind dimensions next.
    fn bindings(&self) -> [&dyn ToSql; 2] {
        match self {
            Self::Legacy(id) => [&id.model, &id.version],
            Self::Keyed(id, account) => [id, &account.0],
        }
    }

    fn log_bounds(&self, conn: &Connection) -> Result<(Option<i64>, Option<i64>)> {
        // Separate subqueries let SQLite seek to the ends of each log.
        let bounds = |row: &rusqlite::Row<'_>| Ok((row.get(0)?, row.get(1)?));
        Ok(match self {
            Self::Legacy(_) => conn
                .prepare_cached(
                    "SELECT (SELECT MIN(seq) FROM embedding_changes),
                        (SELECT MAX(seq) FROM embedding_changes)",
                )?
                .query_row([], bounds)?,
            Self::Keyed(id, _) => conn
                .prepare_cached(
                    "SELECT (SELECT MIN(seq) FROM embedding_index_changes WHERE index_id = ?1),
                        (SELECT MAX(seq) FROM embedding_index_changes WHERE index_id = ?1)",
                )?
                .query_row([id], bounds)?,
        })
    }

    fn changed_messages(
        &self,
        conn: &Connection,
        seen: i64,
        last: i64,
    ) -> Result<Vec<(String, String)>> {
        let message = |row: &rusqlite::Row<'_>| Ok((row.get(0)?, row.get(1)?));
        let changed = match self {
            Self::Legacy(_) => conn
                .prepare_cached(
                    "SELECT DISTINCT account_id, message_id FROM embedding_changes
                 WHERE seq > ?1 AND seq <= ?2",
                )?
                .query_map(params![seen, last], message)?
                .collect::<rusqlite::Result<_>>()?,
            Self::Keyed(id, account) => conn
                .prepare_cached(
                    "SELECT DISTINCT ?4, message_id FROM embedding_index_changes
                 WHERE index_id = ?3 AND seq > ?1 AND seq <= ?2",
                )?
                .query_map(params![seen, last, id, account.as_str()], message)?
                .collect::<rusqlite::Result<_>>()?,
        };
        Ok(changed)
    }
}

/// Every stored vector of one index, as int8 rows.
pub(crate) struct VectorIndex {
    source: VectorSource,
    dims: usize,
    /// The last change-log entry applied from this source.
    seen: i64,
    /// `rows × dims` codes, row after row.
    codes: Vec<i8>,
    /// Per row: multiply a code dot product by this to get the cosine.
    scales: Vec<f32>,
    /// Per row: index into `accounts`.
    owners: Vec<u32>,
    /// Per row: the message id.
    keys: Vec<Arc<str>>,
    accounts: Vec<String>,
    /// Per account: message id to row.
    rows: Vec<HashMap<Arc<str>, u32>>,
}

impl VectorIndex {
    /// Every row `id` stored with `dims` values, read in one snapshot: the
    /// caller's transaction when it is in one, else its own. An embedder
    /// with no dimensions is an error.
    #[cfg(any(test, feature = "test-utils"))]
    pub(crate) fn load(conn: &Connection, id: EmbedderId, dims: usize) -> Result<Self> {
        Self::load_from(conn, VectorSource::Legacy(id), dims)
    }

    fn load_from(conn: &Connection, source: VectorSource, dims: usize) -> Result<Self> {
        if dims == 0 {
            return Err(crate::Error::Invalid("embedder has no dimensions".into()));
        }
        let tx = Snapshot::begin(conn)?;
        let mut index = Self {
            source,
            dims,
            seen: 0,
            codes: Vec::new(),
            scales: Vec::new(),
            owners: Vec::new(),
            keys: Vec::new(),
            accounts: Vec::new(),
            rows: Vec::new(),
        };
        index.seen = index.source.log_bounds(conn)?.1.unwrap_or(0);
        let (count_sql, rows_sql) = match index.source {
            VectorSource::Legacy(_) => (
                "SELECT COUNT(*) FROM message_embeddings
                 WHERE model = ?1 AND model_version = ?2 AND dims = ?3",
                "SELECT account_id, message_id, vector FROM message_embeddings
                 WHERE model = ?1 AND model_version = ?2 AND dims = ?3
                   AND length(vector) = ?3 * 4",
            ),
            VectorSource::Keyed(_, _) => (
                "SELECT COUNT(*) FROM embedding_index_passages
                 WHERE index_id = ?1 AND ordinal = 0 AND dims = ?3",
                "SELECT ?2, message_id, vector FROM embedding_index_passages
                 WHERE index_id = ?1 AND ordinal = 0 AND dims = ?3",
            ),
        };
        let [first, second] = index.source.bindings();
        let count: i64 =
            conn.query_row(count_sql, params![first, second, index.dims_i64()], |row| {
                row.get(0)
            })?;
        let count = usize::try_from(count).unwrap_or(0);
        index.codes.reserve_exact(count * dims);
        index.scales.reserve_exact(count);
        index.owners.reserve_exact(count);
        index.keys.reserve_exact(count);
        {
            let mut stmt = conn.prepare(rows_sql)?;
            let mut rows = stmt.query(params![first, second, index.dims_i64()])?;
            while let Some(row) = rows.next()? {
                let account: String = row.get(0)?;
                let message: String = row.get(1)?;
                let blob = row.get_ref(2)?.as_blob().map_err(rusqlite::Error::from)?;
                index.upsert(&account, &message, blob);
            }
        }
        tx.commit()?;
        Ok(index)
    }

    fn dims_i64(&self) -> i64 {
        i64::try_from(self.dims).unwrap_or(i64::MAX)
    }

    pub(crate) fn len(&self) -> usize {
        self.keys.len()
    }

    /// Bytes held by the matrix itself: codes and scales.
    #[cfg(test)]
    pub(crate) fn matrix_bytes(&self) -> usize {
        self.codes.capacity() + self.scales.capacity() * std::mem::size_of::<f32>()
    }

    /// Bytes held by everything else: row owners, message ids, and the
    /// lookup from id to row (estimated from the table capacity).
    #[cfg(test)]
    pub(crate) fn key_bytes(&self) -> usize {
        let ids: usize = self
            .keys
            .iter()
            .map(|key| key.len() + 2 * std::mem::size_of::<usize>())
            .sum();
        let slots: usize = self
            .rows
            .iter()
            .map(|rows| rows.capacity() * (std::mem::size_of::<(Arc<str>, u32)>() + 1))
            .sum();
        self.owners.capacity() * 4
            + self.keys.capacity() * std::mem::size_of::<Arc<str>>()
            + ids
            + slots
    }

    /// Apply the log entries written since the last call. Reads one
    /// snapshot, so an entry pruned meanwhile cannot be skipped. Inside the
    /// caller's transaction that is the caller's snapshot, so a search scans
    /// exactly the vectors of the rows it then reads.
    pub(crate) fn refresh(&mut self, conn: &Connection) -> Result<()> {
        let tx = Snapshot::begin(conn)?;
        let (first, last) = self.source.log_bounds(conn)?;
        let last = last.unwrap_or(0);
        if last == self.seen {
            return Ok(());
        }
        let pruned = first.is_some_and(|first| first > self.seen + 1);
        if last < self.seen || pruned || last - self.seen > CHANGES_KEPT {
            drop(tx);
            *self = Self::load_from(conn, self.source.clone(), self.dims)?;
            return Ok(());
        }
        let changed = self.source.changed_messages(conn, self.seen, last)?;
        let sql = match self.source {
            VectorSource::Legacy(_) => {
                "SELECT vector FROM message_embeddings
                 WHERE model = ?1 AND model_version = ?2 AND dims = ?3
                   AND account_id = ?4 AND message_id = ?5 AND length(vector) = ?3 * 4"
            }
            VectorSource::Keyed(_, _) => {
                "SELECT vector FROM embedding_index_passages
                 WHERE index_id = ?1 AND ?2 = ?4 AND dims = ?3
                   AND message_id = ?5 AND ordinal = 0"
            }
        };
        let mut vector = conn.prepare(sql)?;
        for (account, message) in changed {
            let [first, second] = self.source.bindings();
            let blob: Option<Vec<u8>> = vector
                .query_row(
                    params![first, second, self.dims_i64(), account, message],
                    |row| row.get(0),
                )
                .optional()?;
            match blob {
                Some(blob) => self.upsert(&account, &message, &blob),
                None => self.remove(&account, &message),
            }
        }
        drop(vector);
        tx.commit()?;
        self.seen = last;
        Ok(())
    }

    fn account_slot(&self, account: &str) -> Option<usize> {
        self.accounts.iter().position(|known| known == account)
    }

    /// Store `blob` (`dims` little-endian `f32`s) as the row for this
    /// message. A zero or non-finite vector is no row: it is like nothing.
    fn upsert(&mut self, account: &str, message: &str, blob: &[u8]) {
        let Some((codes, scale)) = quantize_blob(blob, self.dims) else {
            self.remove(account, message);
            return;
        };
        let slot = match self.account_slot(account) {
            Some(slot) => slot,
            None => {
                self.accounts.push(account.to_string());
                self.rows.push(HashMap::new());
                self.accounts.len() - 1
            }
        };
        if let Some(&row) = self.rows[slot].get(message) {
            let start = row as usize * self.dims;
            self.codes[start..start + self.dims].copy_from_slice(&codes);
            self.scales[row as usize] = scale;
            return;
        }
        let Ok(row) = u32::try_from(self.keys.len()) else {
            return;
        };
        let key: Arc<str> = Arc::from(message);
        self.codes.extend_from_slice(&codes);
        self.scales.push(scale);
        self.owners.push(slot as u32);
        self.keys.push(Arc::clone(&key));
        self.rows[slot].insert(key, row);
    }

    /// Drop this message's row. The last row moves into its place.
    fn remove(&mut self, account: &str, message: &str) {
        let Some(slot) = self.account_slot(account) else {
            return;
        };
        let Some(row) = self.rows[slot].remove(message) else {
            return;
        };
        let row = row as usize;
        let last = self.keys.len() - 1;
        if row != last {
            let (head, tail) = self.codes.split_at_mut(last * self.dims);
            head[row * self.dims..(row + 1) * self.dims].copy_from_slice(&tail[..self.dims]);
            let owner = self.owners[last] as usize;
            if let Some(moved) = self.rows[owner].get_mut(&self.keys[last]) {
                *moved = row as u32;
            }
        }
        self.codes.truncate(last * self.dims);
        self.scales.swap_remove(row);
        self.owners.swap_remove(row);
        self.keys.swap_remove(row);
    }

    /// Mark the rows of `messages` in `account`. Rows of other accounts and
    /// ids with no row stay unmarked.
    pub(crate) fn rows_of<'a>(
        &self,
        account: &str,
        messages: impl IntoIterator<Item = &'a str>,
    ) -> Vec<bool> {
        let mut allowed = vec![false; self.len()];
        if let Some(slot) = self.account_slot(account) {
            for message in messages {
                if let Some(&row) = self.rows[slot].get(message) {
                    allowed[row as usize] = true;
                }
            }
        }
        allowed
    }

    /// Yield related messages from highest score down. The caller can stop
    /// once it has enough distinct threads. The heap keeps only the score
    /// and row index, and a candidate never needs to be scored twice.
    pub(crate) fn nearest(
        &self,
        account: &str,
        query: &[f32],
        allowed: Option<&[bool]>,
    ) -> Nearest<'_> {
        let mut candidates = Vec::new();
        // `load` refuses zero dimensions, and `chunks_exact(0)` would panic.
        if let (Some(slot), false) = (self.account_slot(account), self.dims == 0)
            && let Some((query, query_scale)) = quantize(query.iter().copied(), self.dims)
        {
            let slot = slot as u32;
            for (row, codes) in self.codes.chunks_exact(self.dims).enumerate() {
                if self.owners[row] != slot || allowed.is_some_and(|allowed| !allowed[row]) {
                    continue;
                }
                let score = dot(&query, codes) as f32 * self.scales[row] * query_scale;
                if score >= MIN_SIMILARITY {
                    candidates.push(Scored(score, row as u32));
                }
            }
        }
        Nearest {
            candidates: BinaryHeap::from(candidates),
            keys: &self.keys,
        }
    }
}

pub(crate) struct Nearest<'a> {
    candidates: BinaryHeap<Scored>,
    keys: &'a [Arc<str>],
}

impl Nearest<'_> {
    pub(crate) fn is_empty(&self) -> bool {
        self.candidates.is_empty()
    }

    pub(crate) fn retain_allowed(&mut self, allowed: &[bool]) {
        self.candidates
            .retain(|candidate| allowed[candidate.1 as usize]);
    }
}

impl<'a> Iterator for Nearest<'a> {
    type Item = (&'a str, f32);

    fn next(&mut self) -> Option<Self::Item> {
        let Scored(score, row) = self.candidates.pop()?;
        Some((self.keys[row as usize].as_ref(), score))
    }
}

/// A score and its row. Higher scores order later; ties go to the lower row.
#[derive(Clone, Copy, PartialEq)]
struct Scored(f32, u32);

impl Eq for Scored {}

impl PartialOrd for Scored {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Scored {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0).then(other.1.cmp(&self.1))
    }
}

fn quantize_blob(blob: &[u8], dims: usize) -> Option<(Vec<i8>, f32)> {
    let (chunks, rest) = blob.as_chunks::<4>();
    if !rest.is_empty() || chunks.len() != dims {
        return None;
    }
    quantize(chunks.iter().map(|bytes| f32::from_le_bytes(*bytes)), dims)
}

/// Symmetric int8 codes for `values`, and the scale that turns a dot product
/// of two code rows back into a cosine. `None` for a zero or non-finite vector.
fn quantize(values: impl Iterator<Item = f32> + Clone, dims: usize) -> Option<(Vec<i8>, f32)> {
    let mut max_abs = 0f32;
    let mut norm = 0f32;
    for value in values.clone() {
        if !value.is_finite() {
            return None;
        }
        max_abs = max_abs.max(value.abs());
        norm += value * value;
    }
    let norm = norm.sqrt();
    if max_abs == 0.0 || norm == 0.0 {
        return None;
    }
    let step = max_abs / 127.0;
    let mut codes = Vec::with_capacity(dims);
    codes.extend(values.map(|value| (value / step).round().clamp(-127.0, 127.0) as i8));
    Some((codes, step / norm))
}

/// Integer dot product. Plain enough for the compiler to vectorise.
fn dot(left: &[i8], right: &[i8]) -> i32 {
    left.iter()
        .zip(right)
        .map(|(a, b)| i32::from(*a) * i32::from(*b))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_off_search_preserves_an_unjoined_warm_up() {
        let store = crate::Store::open_in_memory().unwrap();
        let account = AccountId("off".into());
        store
            .upsert_account(&crate::Account {
                id: account.clone(),
                display_name: "Off".into(),
                email: "off@example.test".into(),
                backend_kind: crate::BackendKind::Imap,
            })
            .unwrap();
        store.select_embedding_index(&account, None, None).unwrap();
        let mut semantic = Semantic::new(EmbedderSource::from_env());
        semantic.state = State::Warming(std::thread::spawn(|| State::Off));

        semantic.prepare_model(&store.conn, &account);
        assert!(semantic.ready(&store.conn, &account).is_none());
        let State::Warming(warm_up) = semantic.state else {
            panic!("keyword search discarded the warm-up");
        };
        assert!(matches!(warm_up.join().unwrap(), State::Off));
    }

    #[test]
    fn an_unavailable_provider_preserves_another_accounts_matrix() {
        let conn = Connection::open_in_memory().unwrap();
        let account = AccountId("a".into());
        let other = AccountId("b".into());
        let model = crate::LocalHashV1;
        let remote = || {
            SearchSelection::Active(
                2,
                crate::ProviderId {
                    kind: ProviderKind::Remote,
                    model: "remote".into(),
                    dims: 2,
                    revision: "1".into(),
                },
            )
        };
        for source in [
            VectorSource::Legacy(crate::BodyEmbedder::id(&model)),
            VectorSource::Keyed(1, account.clone()),
        ] {
            let legacy = matches!(source, VectorSource::Legacy(_));
            let mut matrix = index(2);
            matrix.source = source;
            matrix.upsert(account.as_str(), "m@test", &blob(&[1.0, 0.0]));
            let mut loaded = Loaded {
                embedder: Box::new(model),
                index: Some(matrix),
            };

            assert!(loaded.index_for(&conn, &other, remote()).unwrap().is_none());
            assert_eq!(loaded.index.as_ref().unwrap().len(), 1);
            if legacy {
                loaded.index.as_mut().unwrap().upsert(
                    other.as_str(),
                    "other@test",
                    &blob(&[1.0, 0.0]),
                );
                assert!(
                    loaded
                        .index_for(&conn, &other, SearchSelection::Off)
                        .unwrap()
                        .is_none()
                );
                assert_eq!(loaded.index.as_ref().unwrap().len(), 2);
                loaded
                    .index
                    .as_mut()
                    .unwrap()
                    .remove(other.as_str(), "other@test");
            }
            assert!(
                loaded
                    .index_for(&conn, &account, remote())
                    .unwrap()
                    .is_none()
            );
            assert!(loaded.index.is_none());
        }
    }

    fn blob(values: &[f32]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    fn index(dims: usize) -> VectorIndex {
        VectorIndex {
            source: VectorSource::Legacy(EmbedderId {
                model: "t",
                version: "1",
            }),
            dims,
            seen: 0,
            codes: Vec::new(),
            scales: Vec::new(),
            owners: Vec::new(),
            keys: Vec::new(),
            accounts: Vec::new(),
            rows: Vec::new(),
        }
    }

    #[test]
    fn int8_rows_keep_the_cosine_order() {
        let mut index = index(3);
        index.upsert("a", "near", &blob(&[0.9, 0.1, 0.0]));
        index.upsert("a", "far", &blob(&[0.0, 0.2, 0.9]));
        index.upsert("a", "mid", &blob(&[0.6, 0.6, 0.0]));
        index.upsert("b", "other", &blob(&[1.0, 0.0, 0.0]));
        let found: Vec<_> = index.nearest("a", &[1.0, 0.0, 0.0], None).collect();
        let names: Vec<_> = found.iter().map(|(key, _)| *key).collect();
        // `far` is below the similarity floor; `other` is another account.
        assert_eq!(names, ["near", "mid"]);
        let near = 0.9 / (0.81f32 + 0.01).sqrt();
        assert!((found[0].1 - near).abs() < 0.01, "{found:?}");
    }

    #[test]
    fn removing_a_row_moves_the_last_one_into_its_place() {
        let mut index = index(2);
        index.upsert("a", "x", &blob(&[1.0, 0.0]));
        index.upsert("a", "y", &blob(&[0.0, 1.0]));
        index.upsert("a", "z", &blob(&[0.7, 0.7]));
        index.remove("a", "x");
        assert_eq!(index.len(), 2);
        let found = index.nearest("a", &[0.7, 0.7], None).next().unwrap();
        assert_eq!(found.0, "z");
        let allowed = index.rows_of("a", ["y"]);
        let mut found = index.nearest("a", &[0.0, 1.0], Some(&allowed));
        assert_eq!(found.next().unwrap().0, "y");
        assert!(found.next().is_none());
        drop(found);
        // A rewrite replaces the row in place, and a zero vector drops it.
        index.upsert("a", "y", &blob(&[1.0, 0.0]));
        assert_eq!(index.len(), 2);
        assert_eq!(index.nearest("a", &[1.0, 0.0], None).next().unwrap().0, "y");
        index.upsert("a", "y", &blob(&[0.0, 0.0]));
        assert_eq!(index.len(), 1);
    }

    #[test]
    fn the_scan_yields_the_best_rows_first() {
        let mut index = index(2);
        for step in 0..50 {
            let angle = step as f32 / 100.0;
            index.upsert("a", &format!("m{step}"), &blob(&[angle.cos(), angle.sin()]));
        }
        let names: Vec<_> = index
            .nearest("a", &[1.0, 0.0], None)
            .take(5)
            .map(|(key, _)| key)
            .collect();
        assert_eq!(names, ["m0", "m1", "m2", "m3", "m4"]);
    }
}
