use rusqlite::params;

use crate::{AccountConfig, AccountId, Result, Store};

use super::{
    ENTRY_COLS, OutboxEntry, UNCONFIRMED_FOLLOW_ON, UNCONFIRMED_SERVER_UNDO,
    UNIDENTIFIED_SPLIT_MOVE, enabled, generation, now_unix, select_entries,
};

#[derive(Debug, Default)]
pub struct HeldResend {
    pub queued: Vec<i64>,
    pub unconfirmed: usize,
}

pub(crate) enum DependentMove {
    Queued,
    Unconfirmed,
    Unchanged,
}

impl Store {
    pub fn held_write_count(&self, account: &AccountId) -> Result<usize> {
        count(self.connection(), account, "state = 'held'")
    }

    pub fn queued_write_count(&self, account: &AccountId) -> Result<usize> {
        count(self.connection(), account, "state = 'pending'")
    }

    /// Drop parked writes without performing a server operation. Release the
    /// local folder changes in reverse order, preserving other folder actions.
    pub fn discard_held_writes(&self, account: &AccountId) -> Result<usize> {
        let tx = crate::store::immediate_transaction(self.connection())?;
        let rows = held(self, account)?;
        tx.execute(
            "DELETE FROM server_outbox WHERE account_id = ?1 AND state = 'held'",
            [account.as_str()],
        )?;
        for row in rows.iter().rev().filter(|row| {
            row.kind == super::OutboxKind::Move && row.error != UNIDENTIFIED_SPLIT_MOVE
        }) {
            crate::store::copies::discard_held_move(&tx, account, row)?;
        }
        tx.commit()?;
        Ok(rows.len())
    }
}

fn count(conn: &rusqlite::Connection, account: &AccountId, predicate: &str) -> Result<usize> {
    if !crate::store::copies::table_exists(conn, "server_outbox")? {
        return Ok(0);
    }
    Ok(conn.query_row(
        &format!("SELECT COUNT(*) FROM server_outbox WHERE account_id = ?1 AND {predicate}"),
        [account.as_str()],
        |row| row.get::<_, i64>(0),
    )? as usize)
}

pub(crate) fn held(store: &Store, account: &AccountId) -> Result<Vec<OutboxEntry>> {
    select_entries(
        store.connection(),
        &format!(
            "SELECT {ENTRY_COLS} FROM server_outbox
        WHERE account_id = ?1 AND state = 'held' ORDER BY id"
        ),
        account,
    )
}

pub(crate) fn stamp_mailbox_epochs(
    conn: &rusqlite::Connection,
    account: &AccountId,
    cursor: Option<&crate::SyncCursor>,
) -> Result<()> {
    for (mailbox, checkpoint) in crate::imap::decode_cursor(cursor) {
        conn.execute(
            "UPDATE server_outbox SET
                 held_source_epoch = CASE WHEN source_mailbox = ?2 THEN ?3 ELSE held_source_epoch END,
                 held_target_epoch = CASE WHEN target_mailbox = ?2 THEN ?3 ELSE held_target_epoch END
             WHERE account_id = ?1 AND state = 'pending' AND (source_mailbox = ?2 OR target_mailbox = ?2)",
            params![account.as_str(), mailbox, checkpoint.uidvalidity],
        )?;
    }
    Ok(())
}

pub(crate) fn can_resume(store: &Store, config: &AccountConfig) -> Result<bool> {
    Ok(store.connection().query_row(
        "SELECT EXISTS(SELECT 1 FROM server_outbox WHERE account_id = ?1
            AND state = 'held' AND held_endpoint = ?2 AND held_server IS NOT NULL
            AND held_server = COALESCE((SELECT value FROM meta WHERE key = 'imap:server:' || ?1), held_server)
            AND held_from = 'pending'
            AND (uidvalidity IS NOT NULL OR target_uidvalidity > 0 OR held_source_epoch IS NOT NULL OR held_target_epoch IS NOT NULL)
            AND (?3 OR kind = 'unflag_trash'))",
        params![config.id, config.imap_endpoint_key(), config.write_back], |row| row.get(0),
    )?)
}

pub(crate) fn resume_epochs(
    store: &Store,
    row: &OutboxEntry,
) -> Result<(Option<u32>, Option<u32>)> {
    Ok(store.connection().query_row(
        "SELECT COALESCE(uidvalidity, held_source_epoch), COALESCE(NULLIF(target_uidvalidity, 0), held_target_epoch)
         FROM server_outbox WHERE id = ?1",
        [row.id], |row| Ok((row.get(0)?, row.get(1)?)),
    )?)
}

pub(crate) fn resumable(
    store: &Store,
    config: &AccountConfig,
    server: &str,
) -> Result<Vec<OutboxEntry>> {
    let conn = store.connection();
    let ids = {
        let mut stmt = conn.prepare(
            "SELECT id FROM server_outbox WHERE account_id = ?1 AND state = 'held'
              AND held_endpoint = ?2 AND held_server = ?3 AND held_from = 'pending'
              AND (?4 OR kind = 'unflag_trash') ORDER BY id",
        )?;
        stmt.query_map(
            params![
                config.id,
                config.imap_endpoint_key(),
                server,
                config.write_back
            ],
            |row| row.get::<_, i64>(0),
        )?
        .collect::<rusqlite::Result<std::collections::HashSet<_>>>()?
    };
    let mut rows = held(store, &AccountId(config.id.clone()))?;
    rows.retain(|row| ids.contains(&row.id));
    Ok(rows)
}

pub(crate) fn resume_verified(
    store: &Store,
    config: &AccountConfig,
    server: &str,
    row: &OutboxEntry,
    valid: bool,
) -> Result<()> {
    let account = AccountId(config.id.clone());
    let tx = crate::store::immediate_transaction(store.connection())?;
    if !crate::store::matches_imap_connection(&tx, config)? {
        return Ok(());
    }
    let new_state =
        if valid && (enabled(&tx, &account)? || row.kind == super::OutboxKind::UnflagTrash) {
            "pending"
        } else {
            "held"
        };
    tx.execute(
        "UPDATE server_outbox SET state = ?4, held_from = NULL, retry_unix = 0, generation = ?5,
             held_source_epoch = NULL, held_target_epoch = NULL
         WHERE account_id = ?1 AND id = ?2 AND held_server = ?3 AND state = 'held' AND held_from = 'pending'
           AND held_server = (SELECT value FROM meta WHERE key = 'imap:server:' || ?1)",
        params![config.id, row.id, server, new_state, generation(&tx, &account)?],
    )?;
    tx.commit()?;
    Ok(())
}

/// An unsent, unbound follow-on can use a placement produced by a replayed
/// parent. Keep it held while the parent or destination can still become
/// available. A held undo must never use a previous server's COPYUID.
pub(crate) fn requeue_dependent_move(
    store: &Store,
    config: &AccountConfig,
    row: &OutboxEntry,
    target: Option<&str>,
) -> Result<DependentMove> {
    let account = AccountId(config.id.clone());
    let tx = crate::store::immediate_transaction(store.connection())?;
    if !crate::store::matches_imap_connection(&tx, config)? || !enabled(&tx, &account)? {
        return Ok(DependentMove::Unchanged);
    }
    let generation = generation(&tx, &account)?;
    let changed = tx.execute(
        "UPDATE server_outbox AS child
         SET state = 'pending', generation = ?3, target_mailbox = ?4,
             source_mailbox = NULL, uidvalidity = NULL,
             held_endpoint = NULL, held_server = NULL, held_from = NULL,
             held_source_epoch = NULL, held_target_epoch = NULL,
             attempts = 0, retry_unix = 0, error = '', settled_unix = NULL,
             trash_purge_action_id = NULL
         WHERE child.id = ?1 AND child.account_id = ?2 AND child.state = 'held'
           AND child.kind = 'move' AND NOT child.sent AND child.uid IS NULL
           AND child.action_id IS NOT NULL AND child.reverses = 0 AND child.error != ?5
           AND NOT EXISTS (
               SELECT 1 FROM server_outbox AS undo
               WHERE undo.account_id = child.account_id AND undo.kind = 'move' AND undo.reverses = child.id
           )
           AND EXISTS (
               SELECT 1 FROM server_outbox AS parent
               WHERE parent.id = child.follows_move AND parent.id < child.id
                 AND parent.account_id = child.account_id AND parent.message_id = child.message_id
                 AND parent.kind = 'move' AND parent.generation = ?3 AND parent.error != ?5
                 AND (parent.state = 'pending' OR (parent.state = 'done' AND parent.move_placement_verified))
                 AND parent.target_folder = child.source_folder AND parent.target_mailbox != ?4
           )",
        params![
            row.id,
            config.id,
            generation,
            target,
            UNIDENTIFIED_SPLIT_MOVE
        ],
    )?;
    let notice = if row.reverses.is_some() {
        UNCONFIRMED_SERVER_UNDO
    } else {
        UNCONFIRMED_FOLLOW_ON
    };
    let outcome = if changed != 0 {
        DependentMove::Queued
    } else if tx.execute(
        "UPDATE server_outbox AS child SET state = 'dropped', error = ?3, settled_unix = ?4
         WHERE child.id = ?1 AND child.account_id = ?2 AND child.state = 'held' AND child.kind = 'move'
           AND (child.follows_move IS NOT NULL OR child.reverses != 0) AND child.error != ?5
           AND NOT (
             NOT child.sent AND child.uid IS NULL AND child.action_id IS NOT NULL AND child.reverses = 0
             AND EXISTS (
                SELECT 1 FROM server_outbox AS parent
                WHERE parent.id = child.follows_move AND parent.id < child.id
                  AND parent.account_id = child.account_id AND parent.message_id = child.message_id
                  AND parent.kind = 'move' AND parent.target_folder = child.source_folder
                  AND parent.error != ?5
                  AND (parent.state = 'held' OR (parent.generation = ?6 AND (
                      parent.state = 'pending' OR (parent.state = 'done' AND parent.move_placement_verified)
                  )))
             )
           )",
        params![
            row.id,
            config.id,
            notice,
            now_unix(),
            UNIDENTIFIED_SPLIT_MOVE,
            generation
        ],
    )? != 0
    {
        if let Some(forward) = row.reverses {
            // The original MOVE may have reached the old server. Retiring
            // its undo must also retire any held forward write.
            tx.execute(
                "UPDATE server_outbox SET state = 'dropped', settled_unix = ?3,
                     error = 'move undone before resend'
                 WHERE account_id = ?1 AND id = ?2 AND kind = 'move' AND state = 'held'",
                params![config.id, forward, now_unix()],
            )?;
        }
        super::keep_notice_subject(&tx, row.id)?;
        DependentMove::Unconfirmed
    } else {
        DependentMove::Unchanged
    };
    tx.commit()?;
    Ok(outcome)
}

pub(crate) fn requeue(
    store: &Store,
    config: &AccountConfig,
    row: &OutboxEntry,
    source: (&str, u32, u32),
    target_mailbox: Option<&str>,
    verified_message_id: &str,
) -> Result<bool> {
    let account = AccountId(config.id.clone());
    let (mailbox, validity, uid) = source;
    let tx = crate::store::immediate_transaction(store.connection())?;
    if !crate::store::matches_imap_connection(&tx, config)? || !enabled(&tx, &account)? {
        return Ok(false);
    }
    let changed = tx.execute(
        "UPDATE server_outbox SET state = 'pending', held_endpoint = NULL, held_server = NULL, held_from = NULL,
             held_source_epoch = NULL, held_target_epoch = NULL,
             source_mailbox = ?3, uidvalidity = ?4, uid = ?5, target_mailbox = ?6, generation = ?7,
             placed_uidvalidity = NULL, placed_uid = NULL, attempts = 0, retry_unix = 0, error = '',
             settled_unix = NULL, sent = 0, target_uidvalidity = 0, target_uidnext = 0, move_recovery_end = NULL,
             flag_base = NULL, flag_modseq = NULL, flag_superseded = 0, reverses = 0,
             keyword_parent = NULL, trash_purge_action_id = NULL,
             source_message_id = CASE WHEN kind = 'move' THEN ?8 ELSE source_message_id END
         WHERE account_id = ?1 AND id = ?2 AND state = 'held' AND error != ?9
           AND CASE WHEN kind = 'move' THEN coalesce(source_message_id, message_id) ELSE message_id END = ?8
           AND NOT (kind = 'move' AND EXISTS (
               SELECT 1 FROM server_outbox AS undo
               WHERE undo.account_id = ?1 AND undo.kind = 'move' AND undo.reverses = server_outbox.id
           ))
           AND NOT EXISTS (SELECT 1 FROM server_outbox o WHERE o.account_id = ?1 AND o.state = 'pending'
             AND o.source_mailbox = ?3 AND o.uidvalidity = ?4 AND o.uid = ?5 AND o.kind = server_outbox.kind
             AND (o.kind != 'keyword' OR o.target_folder = server_outbox.target_folder))",
        params![
            config.id, row.id, mailbox, validity, uid, target_mailbox, generation(&tx, &account)?,
            verified_message_id, UNIDENTIFIED_SPLIT_MOVE
        ],
    )?;
    tx.commit()?;
    Ok(changed != 0)
}
