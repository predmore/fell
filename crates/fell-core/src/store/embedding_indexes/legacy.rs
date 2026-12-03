use std::num::NonZeroU32;

use rusqlite::{OptionalExtension, params};

use super::{EmbeddingIndexKey, Store, decode_vector, immediate_transaction};
use crate::{EMBEDDING_MODEL, ProviderKind, Result};

const MAX_LEGACY_BATCH: u32 = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegacyEmbeddingImport {
    pub examined: u32,
    pub imported: u32,
    /// True when this selection has no more legacy import work. Check again
    /// whenever the selected key changes.
    pub finished: bool,
}

impl Store {
    /// Copy one page of vectors from the old single-vector index. The
    /// selected local key must match the legacy model, width and revision.
    /// Each call examines at most 128 messages and records its position in
    /// the same transaction as the imported rows.
    pub fn import_legacy_embedding_batch(
        &self,
        key: &EmbeddingIndexKey,
        limit: NonZeroU32,
    ) -> Result<LegacyEmbeddingImport> {
        Self::import_legacy_embedding_batch_on(&self.conn, key, limit)
    }

    pub(crate) fn import_legacy_embedding_batch_on(
        conn: &rusqlite::Connection,
        key: &EmbeddingIndexKey,
        limit: NonZeroU32,
    ) -> Result<LegacyEmbeddingImport> {
        let complete = LegacyEmbeddingImport {
            examined: 0,
            imported: 0,
            finished: true,
        };
        if key.provider.kind != ProviderKind::Local || key.provider.model == EMBEDDING_MODEL {
            return Ok(complete);
        }
        let dims = key.dims()?;
        let tx = immediate_transaction(conn)?;
        let Some(index_id) = tx
            .query_row(
                "SELECT k.id FROM embedding_index_selection s
             JOIN embedding_index_keys k ON k.id = s.target_id AND k.account_id = s.account_id
             WHERE s.account_id = ?1 AND k.provider_kind = 'local' AND k.model = ?2
               AND k.dims = ?3 AND k.revision = ?4",
                params![
                    key.account.as_str(),
                    key.provider.model,
                    dims,
                    key.provider.revision
                ],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
        else {
            return Ok(complete);
        };
        let cursor: Option<(Option<i64>, Option<i64>)> = tx
            .query_row(
                "SELECT before_date, before_rowid FROM embedding_legacy_import WHERE index_id = ?1",
                [index_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let (before_date, before_rowid) = match cursor {
            Some((None, None)) => return Ok(complete),
            Some(cursor) => cursor,
            None => (None, None),
        };

        let limit = limit.get().min(MAX_LEGACY_BATCH);
        // Give later pages a range predicate so SQLite can seek to the
        // saved date, even if none of the newest messages had a vector.
        let bound = if before_date.is_some() {
            "AND (m.date_unix, m.rowid) < (?2, ?3)"
        } else {
            ""
        };
        let sql = format!(
            "SELECT m.date_unix, m.rowid, m.message_id, e.body_hash, e.vector
             FROM messages m
             LEFT JOIN message_embeddings e
                ON e.account_id = m.account_id AND e.message_id = m.message_id
               AND e.model = ?5 AND e.model_version = ?6 AND e.dims = ?7
               AND typeof(e.vector) = 'blob' AND length(e.vector) = ?8
             WHERE m.account_id = ?1 {bound}
             ORDER BY m.date_unix DESC, m.rowid DESC LIMIT ?4"
        );
        let mut examined = 0;
        let mut last = (None::<i64>, None::<i64>);
        let mut candidates = Vec::new();
        {
            let mut select = tx.prepare_cached(&sql)?;
            let mut rows = select.query(params![
                key.account.as_str(),
                before_date,
                before_rowid,
                i64::from(limit),
                key.provider.model,
                key.provider.revision,
                dims,
                dims * 4,
            ])?;
            while let Some(row) = rows.next()? {
                examined += 1;
                last = (row.get(0)?, row.get(1)?);
                if let Some(hash) = row.get::<_, Option<String>>(3)? {
                    let blob = row.get::<_, Vec<u8>>(4)?;
                    let values = decode_vector(dims, &blob)?;
                    if values.iter().all(|value| value.is_finite())
                        && values.iter().any(|value| *value != 0.0)
                    {
                        candidates.push((row.get::<_, String>(2)?, hash, blob));
                    }
                }
            }
        }

        let mut imported = 0;
        {
            let mut insert_message = tx.prepare_cached(
                "INSERT INTO embedding_index_messages (index_id, account_id, message_id, input_hash)
                 VALUES (?1, ?2, ?3, 'legacy:' || ?4)
                 ON CONFLICT (index_id, message_id) DO NOTHING",
            )?;
            let mut insert_passage = tx.prepare_cached(
                "INSERT INTO embedding_index_passages (index_id, message_id, ordinal, dims, vector)
                 VALUES (?1, ?2, 0, ?3, ?4)",
            )?;
            for (message, hash, blob) in candidates {
                if insert_message.execute(params![index_id, key.account.as_str(), message, hash])?
                    != 0
                {
                    insert_passage.execute(params![index_id, message, dims, blob])?;
                    imported += 1;
                }
            }
        }
        let finished = examined < limit;
        let (next_date, next_rowid) = if finished { (None, None) } else { last };
        tx.execute(
            "INSERT INTO embedding_legacy_import (index_id, before_date, before_rowid)
             VALUES (?1, ?2, ?3) ON CONFLICT (index_id) DO UPDATE SET
                before_date = excluded.before_date, before_rowid = excluded.before_rowid",
            params![index_id, next_date, next_rowid],
        )?;
        tx.commit()?;
        Ok(LegacyEmbeddingImport {
            examined,
            imported,
            finished,
        })
    }
}
