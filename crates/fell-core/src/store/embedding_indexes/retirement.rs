//! Remove replaced indexes in short transactions after the replacement is complete.

use rusqlite::{Connection, OptionalExtension, params};

use crate::Result;
use crate::store::begin_immediate;

const RETIRE_PAGE: i64 = 128;

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS embedding_index_retirements (
    index_id INTEGER PRIMARY KEY REFERENCES embedding_index_keys(id) ON DELETE CASCADE
);
"#;

pub(crate) fn queue_retired_indexes(conn: &Connection, index_id: i64) -> Result<()> {
    // The full-mailbox coverage check only needs a read lock. Carry its
    // observation into the write transaction if no other writer committed.
    let version = data_version(conn)?;
    let complete: bool = conn
        .prepare_cached(
            "SELECT EXISTS (
            SELECT 1 FROM embedding_index_selection s
            JOIN embedding_index_keys old ON old.account_id = s.account_id AND old.id != s.target_id
            WHERE s.target_id = ?1 AND s.active_id = ?1
              AND NOT EXISTS (SELECT 1 FROM embedding_index_retirements r WHERE r.index_id = old.id)
              AND NOT EXISTS (
                SELECT 1 FROM messages m WHERE m.account_id = s.account_id
                  AND NOT EXISTS (SELECT 1 FROM embedding_index_messages e
                                  WHERE e.index_id = ?1 AND e.message_id = m.message_id)
              )
         )",
        )?
        .query_row([index_id], |row| row.get(0))?;
    if !complete {
        return Ok(());
    }
    let tx = begin_immediate(conn)?;
    if data_version(&tx)? != version {
        return Ok(());
    }
    tx.execute(
        "INSERT OR IGNORE INTO embedding_index_retirements (index_id)
         SELECT old.id FROM embedding_index_selection s
         JOIN embedding_index_keys old ON old.account_id = s.account_id AND old.id != s.target_id
         WHERE s.target_id = ?1 AND s.active_id = ?1",
        [index_id],
    )?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn purge_retired_embedding_page(conn: &Connection) -> Result<bool> {
    let Some(index_id) = conn
        .prepare_cached(
            "SELECT index_id FROM embedding_index_retirements r
         WHERE NOT EXISTS (SELECT 1 FROM embedding_index_selection s
                           WHERE s.target_id = r.index_id OR s.active_id = r.index_id)
         ORDER BY index_id LIMIT 1",
        )?
        .query_row([], |row| row.get::<_, i64>(0))
        .optional()?
    else {
        return Ok(false);
    };
    let tx = begin_immediate(conn)?;
    // Selection can change after the read. The selection transaction clears
    // the marker when a user chooses the key again, and its remaining rows
    // can then be reused by the new build.
    let eligible: bool = tx
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM embedding_index_retirements WHERE index_id = ?1)
             AND NOT EXISTS (SELECT 1 FROM embedding_index_selection
                             WHERE target_id = ?1 OR active_id = ?1)",
        )?
        .query_row([index_id], |row| row.get(0))?;
    if !eligible {
        return Ok(false);
    }
    let deleted = tx
        .prepare_cached(
            "DELETE FROM embedding_index_messages WHERE index_id = ?1 AND message_id IN (
            SELECT message_id FROM embedding_index_messages WHERE index_id = ?1
            ORDER BY message_id LIMIT ?2
         )",
        )?
        .execute(params![index_id, RETIRE_PAGE])?;
    if deleted < RETIRE_PAGE as usize {
        // Only metadata and the bounded change log remain at this point.
        tx.execute("DELETE FROM embedding_index_keys WHERE id = ?1", [index_id])?;
    }
    tx.commit()?;
    Ok(true)
}

fn data_version(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("PRAGMA data_version", [], |row| row.get(0))?)
}
