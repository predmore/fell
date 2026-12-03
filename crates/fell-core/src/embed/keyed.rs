//! Selected local indexes use the same body input and model as the legacy
//! index until passage ranking is enabled. Import matching vectors first.

use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::{Connection, OptionalExtension, params};

use super::{BodyEmbedder, EMBEDDING_MODEL, body_hash, encode_vector};
use crate::store::begin_immediate;
use crate::{AccountId, EmbeddingIndexKey, ProviderId, ProviderKind, Result, Store};

const IMPORT_PAGE: NonZeroU32 = NonZeroU32::new(128).unwrap();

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

pub(super) fn step(
    conn: &Connection,
    embedder: &dyn BodyEmbedder,
    stop: &AtomicBool,
) -> Result<bool> {
    let identity = embedder.id();
    if identity.model == EMBEDDING_MODEL {
        return Ok(false);
    }
    let dims = i64::try_from(embedder.dims())
        .map_err(|_| crate::Error::Invalid("invalid local embedding dimensions".into()))?;
    let mut select = conn.prepare_cached(
        "SELECT k.id, k.account_id, s.active_id IS NOT k.id,
                i.index_id IS NULL OR i.before_date IS NOT NULL
         FROM embedding_index_selection s
         JOIN embedding_index_keys k ON k.id = s.target_id AND k.account_id = s.account_id
         LEFT JOIN embedding_legacy_import i ON i.index_id = k.id
         WHERE k.provider_kind = 'local' AND k.model = ?1 AND k.revision = ?2 AND k.dims = ?3
         ORDER BY k.id",
    )?;
    let targets = select
        .query_map(params![identity.model, identity.version, dims], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, bool>(2)?,
                row.get::<_, bool>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(select);

    for (index_id, account, needs_promotion, needs_import) in targets {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let account = AccountId(account);
        let progressed = if needs_import {
            let key = local_key(&account, embedder);
            let import = Store::import_legacy_embedding_batch_on(conn, &key, IMPORT_PAGE)?;
            import.examined > 0 || import.finished
        } else {
            index_missing(conn, index_id, &account, embedder, dims, stop)?
        };
        if needs_promotion {
            Store::promote_embedding_index_on(conn, &local_key(&account, embedder))?;
        }
        if progressed {
            return Ok(true);
        }
    }
    Ok(false)
}

fn local_key(account: &AccountId, embedder: &dyn BodyEmbedder) -> EmbeddingIndexKey {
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

fn index_missing(
    conn: &Connection,
    index_id: i64,
    account: &AccountId,
    embedder: &dyn BodyEmbedder,
    dims: i64,
    stop: &AtomicBool,
) -> Result<bool> {
    // Fetch just one body. Inference runs after the statement closes and
    // before taking a write lock, even for very large messages.
    let message: Option<(String, String)> = conn
        .prepare_cached(
            "SELECT m.message_id, COALESCE(m.body_text, m.snippet)
         FROM messages m
         WHERE m.account_id = ?1
           AND NOT EXISTS (SELECT 1 FROM embedding_index_messages e
                           WHERE e.index_id = ?2 AND e.message_id = m.message_id)
         ORDER BY m.date_unix DESC, m.rowid DESC LIMIT 1",
        )?
        .query_row(params![account.as_str(), index_id], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    let Some((message, body)) = message else {
        return Ok(false);
    };
    let Ok(values) = embedder.embed(&body) else {
        return Ok(false);
    };
    if stop.load(Ordering::Relaxed)
        || values.len() != embedder.dims()
        || values.iter().any(|value| !value.is_finite())
    {
        return Ok(false);
    }
    let vector = values
        .iter()
        .any(|value| *value != 0.0)
        .then(|| encode_vector(&values));
    let hash = format!("body:{}", body_hash(&body));
    let tx = begin_immediate(conn)?;
    // Check the numeric key and source again after inference. A previous
    // build, or the same provider registered again after a purge, cannot
    // inherit this result. Existing completions win over this computation.
    let wrote = tx.execute(
        "INSERT INTO embedding_index_messages (index_id, account_id, message_id, input_hash)
         SELECT s.target_id, m.account_id, m.message_id, ?5
         FROM embedding_index_selection s JOIN messages m ON m.account_id = s.account_id
         WHERE s.account_id = ?1 AND s.target_id = ?2 AND m.message_id = ?3
           AND COALESCE(m.body_text, m.snippet) = ?4
         ON CONFLICT (index_id, message_id) DO NOTHING",
        params![account.as_str(), index_id, message, body, hash],
    )? != 0;
    if wrote {
        if let Some(vector) = vector {
            tx.execute(
                "INSERT INTO embedding_index_passages (index_id, message_id, ordinal, dims, vector)
                 VALUES (?1, ?2, 0, ?3, ?4)",
                params![index_id, message, dims, vector],
            )?;
        }
        super::dequeue_message(&tx, account.as_str(), &message)?;
    }
    tx.commit()?;
    Ok(wrote)
}
