use rusqlite::{Connection, params};

use super::{EmbeddingIndexKey, begin_immediate};
use crate::{AccountId, Result};

const SCHEMA: &str = r#"
CREATE TABLE embedding_mailbox_progress (
    account_id TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
    total INTEGER NOT NULL CHECK (total >= 0)
) WITHOUT ROWID;

CREATE TABLE embedding_index_progress (
    index_id INTEGER PRIMARY KEY REFERENCES embedding_index_keys(id) ON DELETE CASCADE,
    indexed INTEGER NOT NULL CHECK (indexed >= 0),
    problem INTEGER CHECK (problem IN (1, 2, 3))
);

INSERT INTO embedding_mailbox_progress (account_id, total)
SELECT account_id, (SELECT count(*) FROM messages m WHERE m.account_id = k.account_id)
FROM (SELECT DISTINCT account_id FROM embedding_index_keys) k;

INSERT INTO embedding_index_progress (index_id, indexed)
SELECT id, (SELECT count(*) FROM embedding_index_messages WHERE index_id = k.id)
FROM embedding_index_keys k;

CREATE TRIGGER embedding_progress_register AFTER INSERT ON embedding_index_keys
BEGIN
    INSERT INTO embedding_mailbox_progress (account_id, total)
    SELECT new.account_id, (SELECT count(*) FROM messages WHERE account_id = new.account_id)
    WHERE NOT EXISTS (SELECT 1 FROM embedding_mailbox_progress WHERE account_id = new.account_id);
    INSERT INTO embedding_index_progress (index_id, indexed) VALUES (new.id, 0);
END;

CREATE TRIGGER embedding_progress_purge AFTER DELETE ON embedding_index_keys
BEGIN
    DELETE FROM embedding_mailbox_progress WHERE account_id = old.account_id
    AND NOT EXISTS (SELECT 1 FROM embedding_index_keys WHERE account_id = old.account_id);
END;

CREATE TRIGGER embedding_progress_message_insert AFTER INSERT ON messages
BEGIN
    UPDATE embedding_mailbox_progress SET total = total + 1 WHERE account_id = new.account_id;
END;

CREATE TRIGGER embedding_progress_message_delete AFTER DELETE ON messages
BEGIN
    UPDATE embedding_mailbox_progress SET total = total - 1 WHERE account_id = old.account_id;
    -- The cascade runs the indexed-row delete trigger before this one,
    -- even with recursive_triggers disabled.
    -- Only a pending inference failure expires when the build is complete.
    UPDATE embedding_index_progress SET problem = NULL
    WHERE problem = 3 AND indexed = (SELECT total FROM embedding_mailbox_progress
                                     WHERE account_id = old.account_id)
      AND index_id IN (SELECT id FROM embedding_index_keys WHERE account_id = old.account_id);
END;

CREATE TRIGGER embedding_progress_index_insert AFTER INSERT ON embedding_index_messages
BEGIN
    UPDATE embedding_index_progress
    SET indexed = indexed + 1,
        problem = CASE WHEN problem = 3
                            AND indexed + 1 = (SELECT total FROM embedding_mailbox_progress
                                               WHERE account_id = new.account_id)
                       THEN NULL ELSE problem END
    WHERE index_id = new.index_id;
END;

CREATE TRIGGER embedding_progress_index_delete AFTER DELETE ON embedding_index_messages
BEGIN
    UPDATE embedding_index_progress SET indexed = indexed - 1 WHERE index_id = old.index_id;
END;
"#;

pub(crate) fn ensure_progress(conn: &Connection) -> Result<()> {
    fn installed(conn: &Connection) -> rusqlite::Result<bool> {
        conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'embedding_index_progress')",
            [],
            |row| row.get(0),
        )
    }
    if !installed(conn)? {
        // Other connections may still be writing through the old schema.
        // Seed counts and install their triggers under the same write lock.
        let tx = begin_immediate(conn)?;
        if !installed(&tx)? {
            tx.execute_batch(SCHEMA)?;
        }
        tx.commit()?;
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddingIndexState {
    Building,
    Ready,
    Paused,
    Error,
}

/// A fixed problem code safe to share with Settings or MCP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum EmbeddingIndexProblem {
    ProviderUnavailable = 1,
    ModelLoadFailed = 2,
    InferenceFailed = 3,
}

impl EmbeddingIndexProblem {
    pub(crate) fn read(row: &rusqlite::Row<'_>, column: usize) -> rusqlite::Result<Option<Self>> {
        Ok(match row.get(column)? {
            None => None,
            Some(1) => Some(Self::ProviderUnavailable),
            Some(2) => Some(Self::ModelLoadFailed),
            Some(3) => Some(Self::InferenceFailed),
            Some(code) => return Err(rusqlite::Error::IntegralValueOutOfRange(column, code)),
        })
    }
}

/// Progress for the selected provider. An authorized previous key can remain
/// active while the selected key builds, pauses or encounters an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddingIndexStatus {
    pub active_key: Option<EmbeddingIndexKey>,
    pub building_key: Option<EmbeddingIndexKey>,
    pub indexed: u64,
    pub total: u64,
    pub state: EmbeddingIndexState,
    pub last_error: Option<EmbeddingIndexProblem>,
}

pub(super) fn progress(
    conn: &Connection,
    account: &AccountId,
    index_id: i64,
) -> Result<(u64, u64, Option<EmbeddingIndexProblem>)> {
    Ok(conn
        .prepare_cached(
            "SELECT p.indexed, m.total, p.problem FROM embedding_index_progress p
             JOIN embedding_mailbox_progress m ON m.account_id = ?2 WHERE p.index_id = ?1",
        )?
        .query_row(params![index_id, account.as_str()], |row| {
            // Both columns have nonnegative constraints.
            Ok((
                row.get::<_, i64>(0)? as u64,
                row.get::<_, i64>(1)? as u64,
                EmbeddingIndexProblem::read(row, 2)?,
            ))
        })?)
}

/// Update only the exact key still selected when the work finishes.
pub(crate) fn set_build_problem(
    conn: &Connection,
    index_id: i64,
    problem: Option<EmbeddingIndexProblem>,
) -> Result<()> {
    conn.prepare_cached(
        "UPDATE embedding_index_progress SET problem = ?2
         WHERE index_id = ?1 AND problem IS NOT ?2
           AND EXISTS (SELECT 1 FROM embedding_index_selection WHERE target_id = ?1)",
    )?
    .execute(params![index_id, problem.map(|problem| problem as i64)])?;
    Ok(())
}
