use rusqlite::{Connection, OptionalExtension, params};

use super::status::progress;
use super::{
    EmbeddingIndexKey, EmbeddingIndexProblem, EmbeddingIndexState, EmbeddingIndexStatus, Store,
    immediate_transaction, register_index,
};
use crate::{AccountId, Error, ProviderId, ProviderKind, Result};

pub(crate) const PROMOTION_WINDOW: i64 = 2_000;

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS embedding_index_selection (
    account_id TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
    target_id INTEGER NOT NULL REFERENCES embedding_index_keys(id) ON DELETE CASCADE,
    active_id INTEGER REFERENCES embedding_index_keys(id) ON DELETE SET NULL
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS idx_embedding_selection_target
    ON embedding_index_selection(target_id);
CREATE INDEX IF NOT EXISTS idx_embedding_selection_active
    ON embedding_index_selection(active_id);

CREATE TABLE IF NOT EXISTS embedding_index_managed (
    account_id TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE
) WITHOUT ROWID;

INSERT OR IGNORE INTO embedding_index_managed (account_id)
SELECT account_id FROM embedding_index_selection;

CREATE TABLE IF NOT EXISTS embedding_index_changes (
    index_id INTEGER NOT NULL REFERENCES embedding_index_keys(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    message_id TEXT NOT NULL,
    PRIMARY KEY (index_id, seq)
) WITHOUT ROWID;
"#;

pub(crate) fn ensure_search_log(conn: &Connection) -> Result<()> {
    // Parent changes and their passage writes commit together. Each key
    // keeps its own log, even while inactive, for later reactivation.
    for (event, row) in [("INSERT", "new"), ("DELETE", "old")] {
        let keep = crate::embed::CHANGES_KEPT;
        conn.execute_batch(&format!(
            "CREATE TRIGGER IF NOT EXISTS embedding_index_changes_{event}
             AFTER {event} ON embedding_index_messages
             WHEN EXISTS (SELECT 1 FROM embedding_index_keys WHERE id = {row}.index_id)
             BEGIN
                 INSERT INTO embedding_index_changes (index_id, seq, message_id)
                 VALUES ({row}.index_id, 1 + COALESCE((SELECT MAX(seq) FROM embedding_index_changes
                         WHERE index_id = {row}.index_id), 0), {row}.message_id);
                 DELETE FROM embedding_index_changes
                 WHERE index_id = {row}.index_id AND seq <= (
                     SELECT MAX(seq) - {keep} FROM embedding_index_changes
                     WHERE index_id = {row}.index_id
                 );
             END;"
        ))?;
    }
    Ok(())
}

pub(crate) enum SearchSelection {
    Legacy,
    Off,
    Active(i64, ProviderId),
}

pub(crate) fn search_selection(conn: &Connection, account: &AccountId) -> Result<SearchSelection> {
    Ok(conn
        .prepare_cached(
            "SELECT k.provider_kind, k.model, k.dims, k.revision, k.id
             FROM embedding_index_managed m
             LEFT JOIN embedding_index_selection s ON s.account_id = m.account_id
             LEFT JOIN embedding_index_keys k ON k.id = s.active_id AND k.account_id = m.account_id
             WHERE m.account_id = ?1",
        )?
        .query_row([account.as_str()], |row| {
            match row.get::<_, Option<i64>>(4)? {
                Some(id) => Ok(SearchSelection::Active(
                    id,
                    read_key(row, account)?.provider,
                )),
                None => Ok(SearchSelection::Off),
            }
        })
        .optional()?
        .unwrap_or(SearchSelection::Legacy))
}

impl Store {
    /// Select the provider to build. To retain a different search key,
    /// pass the provider from `active_embedding_index` as `authorized_active`
    /// after checking its authorization. Pass it on each selection, including
    /// startup. Selecting `None` clears the search selection.
    pub fn select_embedding_index(
        &self,
        account: &AccountId,
        target: Option<&ProviderId>,
        authorized_active: Option<&ProviderId>,
    ) -> Result<()> {
        select_on(&self.conn, account, target, authorized_active)
    }

    /// Give search the current key without counting indexed messages.
    pub fn active_embedding_index(&self, account: &AccountId) -> Result<Option<EmbeddingIndexKey>> {
        active_key_on(&self.conn, account)
    }
}

/// [`Store::select_embedding_index`] on any connection.
pub(crate) fn select_on(
    conn: &Connection,
    account: &AccountId,
    target: Option<&ProviderId>,
    authorized_active: Option<&ProviderId>,
) -> Result<()> {
    let tx = immediate_transaction(conn)?;
    tx.execute(
        "INSERT OR IGNORE INTO embedding_index_managed (account_id)
             SELECT id FROM accounts WHERE id = ?1",
        [account.as_str()],
    )?;
    let Some(target) = target else {
        tx.execute(
            "DELETE FROM embedding_index_selection WHERE account_id = ?1",
            [account.as_str()],
        )?;
        tx.commit()?;
        return Ok(());
    };
    let target = EmbeddingIndexKey {
        account: account.clone(),
        provider: target.clone(),
    };
    register_index(&tx, &target)?;
    let target_id = key_id(&tx, &target)?
        .ok_or_else(|| Error::Invalid("embedding index key is missing".into()))?;
    tx.execute(
        "DELETE FROM embedding_index_retirements WHERE index_id = ?1",
        [target_id],
    )?;
    let allowed_id = match authorized_active {
        Some(provider) => key_id(
            &tx,
            &EmbeddingIndexKey {
                account: account.clone(),
                provider: provider.clone(),
            },
        )?,
        None => None,
    };
    tx.execute(
        "INSERT INTO embedding_index_selection (account_id, target_id)
             VALUES (?1, ?2)
             ON CONFLICT (account_id) DO UPDATE SET
                target_id = excluded.target_id,
                active_id = CASE WHEN active_id IN (excluded.target_id, ?3) THEN active_id END",
        params![account.as_str(), target_id, allowed_id],
    )?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn active_key_on(
    conn: &Connection,
    account: &AccountId,
) -> Result<Option<EmbeddingIndexKey>> {
    conn.query_row(
        "SELECT k.provider_kind, k.model, k.dims, k.revision
             FROM embedding_index_selection s
             JOIN embedding_index_keys k ON k.id = s.active_id AND k.account_id = s.account_id
             WHERE s.account_id = ?1",
        [account.as_str()],
        |row| read_key(row, account),
    )
    .optional()
    .map_err(Into::into)
}

/// The account's build target, if it has one.
pub(crate) fn target_key_on(
    conn: &Connection,
    account: &AccountId,
) -> Result<Option<EmbeddingIndexKey>> {
    match selected_ids(conn, account)? {
        Some((target_id, _)) => read_key_id(conn, account, target_id).map(Some),
        None => Ok(None),
    }
}

pub(crate) fn key_by_id_on(
    conn: &Connection,
    account: &AccountId,
    id: i64,
) -> Result<EmbeddingIndexKey> {
    read_key_id(conn, account, id)
}

pub(crate) fn key_id_on(conn: &Connection, key: &EmbeddingIndexKey) -> Result<Option<i64>> {
    key_id(conn, key)
}

impl Store {
    /// Report the target's progress and the active search key in one snapshot.
    /// An account without a selection has no status.
    pub fn embedding_index_status(
        &self,
        account: &AccountId,
    ) -> Result<Option<EmbeddingIndexStatus>> {
        let tx = self.conn.unchecked_transaction()?;
        let Some((target_id, active_id)) = selected_ids(&tx, account)? else {
            return Ok(None);
        };
        let active_key = active_id
            .map(|id| read_key_id(&tx, account, id))
            .transpose()?;
        let (indexed, total, last_error) = progress(&tx, account, target_id)?;
        let ready = active_id == Some(target_id) && indexed == total;
        let building_key = if ready {
            None
        } else {
            Some(read_key_id(&tx, account, target_id)?)
        };
        let state = match last_error {
            Some(EmbeddingIndexProblem::ProviderUnavailable) => EmbeddingIndexState::Paused,
            Some(_) => EmbeddingIndexState::Error,
            None if ready => EmbeddingIndexState::Ready,
            None => EmbeddingIndexState::Building,
        };
        tx.commit()?;
        Ok(Some(EmbeddingIndexStatus {
            active_key,
            building_key,
            indexed,
            total,
            state,
            last_error,
        }))
    }

    /// Promote a build after it covers at least 20 percent and all of the
    /// newest 2,000 messages. Returns true if this key is now active.
    pub fn promote_embedding_index(&self, key: &EmbeddingIndexKey) -> Result<bool> {
        Self::promote_embedding_index_on(&self.conn, key)
    }

    pub(crate) fn promote_embedding_index_on(
        conn: &Connection,
        key: &EmbeddingIndexKey,
    ) -> Result<bool> {
        let tx = immediate_transaction(conn)?;
        let Some((target_id, active_id)) = selected_ids(&tx, &key.account)? else {
            return Ok(false);
        };
        if key_id(&tx, key)? != Some(target_id) {
            return Ok(false);
        }
        if active_id == Some(target_id) {
            return Ok(true);
        }
        if !newest_complete(&tx, &key.account, target_id)? {
            return Ok(false);
        }
        let (indexed, total, _) = progress(&tx, &key.account, target_id)?;
        if indexed < total.div_ceil(5) {
            return Ok(false);
        }
        tx.execute(
            "UPDATE embedding_index_selection SET active_id = target_id WHERE account_id = ?1",
            [key.account.as_str()],
        )?;
        tx.commit()?;
        Ok(true)
    }
}

fn key_id(conn: &Connection, key: &EmbeddingIndexKey) -> Result<Option<i64>> {
    conn.query_row(
        "SELECT id FROM embedding_index_keys WHERE account_id = ?1 AND provider_kind = ?2
         AND model = ?3 AND dims = ?4 AND revision = ?5",
        params![
            key.account.as_str(),
            key.provider_kind(),
            key.provider.model,
            key.dims()?,
            key.provider.revision
        ],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

fn selected_ids(conn: &Connection, account: &AccountId) -> Result<Option<(i64, Option<i64>)>> {
    conn.prepare_cached(
        "SELECT target_id, active_id FROM embedding_index_selection WHERE account_id = ?1",
    )?
    .query_row([account.as_str()], |row| Ok((row.get(0)?, row.get(1)?)))
    .optional()
    .map_err(Into::into)
}

fn read_key_id(conn: &Connection, account: &AccountId, id: i64) -> Result<EmbeddingIndexKey> {
    conn.prepare_cached(
        "SELECT provider_kind, model, dims, revision FROM embedding_index_keys
         WHERE id = ?1 AND account_id = ?2",
    )?
    .query_row(params![id, account.as_str()], |row| read_key(row, account))
    .map_err(Into::into)
}

fn read_key(row: &rusqlite::Row<'_>, account: &AccountId) -> rusqlite::Result<EmbeddingIndexKey> {
    let kind = match row.get::<_, String>(0)?.as_str() {
        "local" => ProviderKind::Local,
        "remote" => ProviderKind::Remote,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    let dims: i64 = row.get(2)?;
    let dims =
        usize::try_from(dims).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(2, dims))?;
    Ok(EmbeddingIndexKey {
        account: account.clone(),
        provider: ProviderId {
            kind,
            model: row.get(1)?,
            dims,
            revision: row.get(3)?,
        },
    })
}

fn newest_complete(conn: &Connection, account: &AccountId, index_id: i64) -> Result<bool> {
    conn.query_row(
        "SELECT NOT EXISTS (
            SELECT 1 FROM (
                SELECT message_id FROM messages WHERE account_id = ?1
                ORDER BY date_unix DESC, rowid DESC LIMIT ?3
            ) newest
            WHERE NOT EXISTS (
                SELECT 1 FROM embedding_index_messages e
                WHERE e.index_id = ?2 AND e.message_id = newest.message_id
            )
         )",
        params![account.as_str(), index_id, PROMOTION_WINDOW],
        |row| row.get(0),
    )
    .map_err(Into::into)
}
