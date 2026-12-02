//! The server copies behind each row, so sync can take off what vanished.
//!
//! One message can live in several mailboxes (INBOX and All Mail, a Sent
//! copy, a list echo merged by fingerprint). Each copy is one row here, keyed
//! by mailbox, UIDVALIDITY, and UID, and points at the stored message it
//! joined. A removal drops copies and queues the folder they backed in
//! `copy_orphans`. [`settle`] runs at the end of a sync pass: a folder comes
//! off a row only when no copy of that row is left in it, and a row is deleted
//! only when it has no folder and no copy left. A server move adds the new
//! copy during the same pass, so the row (and its local state) stays.
//!
//! A folder a write-back move not yet settled is bringing the row into
//! stays too (see [`crate::outbox`]). Undo puts the row back in its folder
//! at once and clears what kept sync off it, while the server still has
//! the copy where the action moved it until the reverse move is sent.

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension, params};

use crate::Result;
use crate::account::AccountId;
use crate::backend::{FolderRemoval, RemovalKind, Settle};
use crate::folders::{FolderRole, FolderRoles};
use crate::message::{Message, MessageId};
use crate::search::{IndexedText, sync_terms, terms_for_indexed};

use super::{
    Arrival, canonical_id_on, delete_stored, find_stored, join_tokens, split_field,
    take_local_state,
};

const COPIES_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS message_copies (
    account_id TEXT NOT NULL,
    mailbox TEXT NOT NULL,
    uidvalidity INTEGER NOT NULL,
    uid INTEGER NOT NULL,
    message_id TEXT NOT NULL,
    folder TEXT NOT NULL,
    -- Big-endian u64, so SQLite orders the full unsigned MODSEQ range.
    modseq BLOB,
    seen INTEGER,
    flagged INTEGER,
    seen_handled INTEGER NOT NULL DEFAULT 0,
    keywords TEXT NOT NULL DEFAULT '',
    -- Server Message-ID, even when several deliveries back one store row.
    source_message_id TEXT,
    PRIMARY KEY (account_id, mailbox, uidvalidity, uid)
);

CREATE INDEX IF NOT EXISTS idx_message_copies_row ON message_copies(account_id, message_id);

CREATE TABLE IF NOT EXISTS message_keyword_labels (
    account_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    labels TEXT NOT NULL,
    PRIMARY KEY (account_id, message_id),
    FOREIGN KEY (account_id, message_id) REFERENCES messages(account_id, message_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS copy_orphans (
    account_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    folder TEXT NOT NULL,
    -- Only a removal with complete source IDs can settle on a partial pass.
    sources_known INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (account_id, message_id, folder)
);

CREATE TABLE IF NOT EXISTS copy_orphan_sources (
    account_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    folder TEXT NOT NULL,
    source_message_id TEXT NOT NULL,
    PRIMARY KEY (account_id, message_id, folder, source_message_id),
    FOREIGN KEY (account_id, message_id, folder) REFERENCES copy_orphans(account_id, message_id, folder)
        ON DELETE CASCADE
) WITHOUT ROWID;
";

/// Create the tables. The first time, record the one copy each row and alias
/// already names, so mail synced before this table existed can still go.
pub(super) fn ensure_copies(conn: &Connection) -> Result<()> {
    if has_flag_column(conn, "keywords")?
        && has_flag_column(conn, "source_message_id")?
        && super::bodies::has_column(conn, "copy_orphans", "sources_known")?
    {
        return conn.execute_batch(COPIES_SCHEMA).map_err(Into::into);
    }
    // One transaction: a large mailbox is not one commit per row, and a
    // crash before the end leaves no table, so the next open starts over.
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let existed = table_exists(&tx, "message_copies")?;
    tx.execute_batch(COPIES_SCHEMA)?;
    if !super::bodies::has_column(&tx, "copy_orphans", "sources_known")? {
        tx.execute_batch(
            "ALTER TABLE copy_orphans ADD COLUMN sources_known INTEGER NOT NULL DEFAULT 0",
        )?;
    }
    for (name, ty) in [
        ("modseq", "BLOB"),
        ("seen", "INTEGER"),
        ("flagged", "INTEGER"),
        ("seen_handled", "INTEGER NOT NULL DEFAULT 0"),
        ("keywords", "TEXT NOT NULL DEFAULT ''"),
        ("source_message_id", "TEXT"),
    ] {
        if !has_flag_column(&tx, name)? {
            tx.execute_batch(&format!(
                "ALTER TABLE message_copies ADD COLUMN {name} {ty}"
            ))?;
        }
    }
    if !existed {
        backfill(&tx)?;
    }
    tx.commit()?;
    Ok(())
}

fn has_flag_column(conn: &Connection, name: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('message_copies') WHERE name = ?1)",
        [name],
        |row| row.get(0),
    )?)
}

#[derive(Clone, Copy)]
pub(crate) struct CopyFlags {
    pub modseq: Option<u64>,
    pub seen: Option<bool>,
    pub flagged: Option<bool>,
}

pub(crate) enum FlagSource {
    Sync,
    Replay {
        seen_handled: bool,
        /// A successful conditional STORE preserves the other flag at this revision.
        before_store: Option<u64>,
    },
}

/// Record the values known at the observed revision. Sync still gets to apply
/// a Seen change first discovered while replaying a different flag.
pub(crate) fn observe_flags(
    conn: &Connection,
    account_id: &AccountId,
    copy: &crate::imap::RemoteCopy,
    flags: CopyFlags,
    source: FlagSource,
) -> Result<bool> {
    let (sync, seen_handled, before_store) = match source {
        FlagSource::Sync => (true, flags.seen.is_some(), None),
        FlagSource::Replay {
            seen_handled,
            before_store,
        } => (false, seen_handled, before_store),
    };
    let updated = conn
        .prepare_cached(
            "UPDATE message_copies SET modseq = COALESCE(?5, modseq),
                 seen = COALESCE(?6, CASE WHEN ?5 IS NULL OR modseq = ?5 OR modseq = ?8 THEN seen END),
                 flagged = COALESCE(?7, CASE WHEN ?5 IS NULL OR modseq = ?5 OR modseq = ?8 THEN flagged END),
                 seen_handled = CASE
                     WHEN ?9 THEN 1
                     WHEN ?6 = seen OR (?6 IS NULL AND (?5 IS NULL OR modseq = ?5 OR modseq = ?8))
                         THEN seen_handled
                     ELSE 0 END
             WHERE account_id = ?1 AND mailbox = ?2 AND uidvalidity = ?3 AND uid = ?4
               AND (?5 IS NULL OR modseq IS NULL OR modseq < ?5
                    OR (modseq = ?5 AND (NOT ?10 OR NOT seen_handled)))",
        )?
        .execute(params![
            account_id.as_str(),
            copy.mailbox,
            copy.uidvalidity,
            copy.uid,
            flags.modseq.map(u64::to_be_bytes),
            flags.seen,
            flags.flagged,
            before_store.map(u64::to_be_bytes),
            seen_handled,
            sync,
        ])?;
    Ok(updated != 0 || row_of(conn, account_id, copy)?.is_none())
}

fn backfill(conn: &Connection) -> Result<()> {
    let mut known = Vec::new();
    for sql in [
        "SELECT account_id, message_id, remote_id FROM messages",
        "SELECT account_id, canonical_message_id, remote_id FROM message_aliases",
    ] {
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            known.push(row?);
        }
    }
    for (account_id, message_id, remote_id) in known {
        let Some(copy) = crate::imap::parse_remote_id(&remote_id) else {
            continue;
        };
        conn.execute(
            "INSERT OR IGNORE INTO message_copies
                (account_id, mailbox, uidvalidity, uid, message_id, folder)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                account_id,
                copy.mailbox,
                copy.uidvalidity,
                copy.uid,
                message_id,
                copy.folder
            ],
        )?;
    }
    Ok(())
}

/// Note the server copy `message` arrived as, on the row it was written to.
pub(super) fn record(conn: &Connection, message: &Message) -> Result<()> {
    let Some(copy) = crate::imap::parse_remote_id(&message.remote_id.0) else {
        return Ok(());
    };
    let Some((stored, _)) = find_stored(conn, &message.account_id, &message.headers.message_id)?
    else {
        return Ok(());
    };
    conn.execute(
        "INSERT INTO message_copies
            (account_id, mailbox, uidvalidity, uid, message_id, folder, source_message_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(account_id, mailbox, uidvalidity, uid) DO UPDATE SET
            message_id = excluded.message_id,
            folder = excluded.folder,
            source_message_id = excluded.source_message_id",
        params![
            message.account_id.as_str(),
            copy.mailbox,
            copy.uidvalidity,
            copy.uid,
            stored.canonical_id,
            copy.folder,
            message.headers.message_id.as_str(),
        ],
    )?;
    super::sent::copy_arrived(
        conn,
        &message.account_id,
        &stored.canonical_id,
        &copy.folder,
    )?;
    if message.folders.is_empty() {
        super::views::retire_restore(
            conn,
            &message.account_id,
            &stored.canonical_id,
            &copy.folder,
        )?;
    }
    Ok(())
}

/// The row and original Message-ID of the exact UID we fetched. A pending
/// echo may have separated while the network request was in flight.
pub(super) fn fetched_source(
    conn: &Connection,
    account: &AccountId,
    remote: &crate::RemoteId,
) -> Result<Option<(String, String)>> {
    let Some(copy) = crate::imap::parse_remote_id(&remote.0) else {
        return Ok(None);
    };
    Ok(conn
        .prepare_cached(
            "SELECT message_id, coalesce(source_message_id, message_id)
             FROM message_copies WHERE account_id = ?1 AND mailbox = ?2
               AND uidvalidity = ?3 AND uid = ?4",
        )?
        .query_row(
            params![account.as_str(), copy.mailbox, copy.uidvalidity, copy.uid],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

/// UIDs from `low` to `high` that have a stored copy in `mailbox` (escaped
/// as remote ids spell it) under `uidvalidity`, ascending.
///
/// A copy counts when its row has a body, an undo snapshot accepts flag
/// updates, or a purge tombstone suppresses the copy. The next pass
/// fetches a body for a header-only row that still needs one.
pub(super) fn stored_uids(
    conn: &Connection,
    account_id: &AccountId,
    mailbox: &str,
    uidvalidity: u32,
    (low, high): (u32, u32),
) -> Result<Vec<u32>> {
    let local = if table_exists(conn, "local_action_messages")? {
        "OR EXISTS (
             SELECT 1 FROM local_action_messages s
             JOIN local_actions a ON a.id = s.action_id
             WHERE a.account_id = c.account_id AND a.undone = 0
               AND s.message_id = c.message_id
         ) OR EXISTS (
             SELECT 1 FROM local_folder_tombstones t
             JOIN local_actions a ON a.id = t.action_id
             WHERE t.account_id = c.account_id AND t.message_id = c.message_id
               AND t.folder = c.folder COLLATE NOCASE AND a.kind = 'purge'
         )"
    } else {
        ""
    };
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT c.uid FROM message_copies c
         WHERE c.account_id = ?1 AND c.mailbox = ?2 AND c.uidvalidity = ?3
           AND c.uid BETWEEN ?4 AND ?5
           AND (
               EXISTS (
                   SELECT 1 FROM messages m
                   WHERE m.account_id = c.account_id AND m.message_id = c.message_id
                     AND (
                         m.body_text IS NOT NULL
                         OR EXISTS (
                             SELECT 1 FROM message_bodies b
                             WHERE b.account_id = m.account_id
                               AND b.message_id = m.message_id
                               AND (b.parts_listed NOT IN (2, 3) OR b.withheld = 1
                                    OR b.html IS NOT NULL OR b.plain IS NOT NULL)
                         )
                     )
               )
               {local}
           )
         ORDER BY c.uid"
    ))?;
    let uids = stmt
        .query_map(
            params![account_id.as_str(), mailbox, uidvalidity, low, high],
            |row| row.get::<_, u32>(0),
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(uids)
}

/// The row a recorded server copy backs, if the copy is recorded.
pub(super) fn row_of(
    conn: &Connection,
    account_id: &AccountId,
    copy: &crate::imap::RemoteCopy,
) -> Result<Option<String>> {
    conn.query_row(
        "SELECT message_id FROM message_copies
         WHERE account_id = ?1 AND mailbox = ?2 AND uidvalidity = ?3 AND uid = ?4",
        params![
            account_id.as_str(),
            copy.mailbox,
            copy.uidvalidity,
            copy.uid
        ],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

/// A merge folded `from` into `to`: its copies now back `to`.
pub(super) fn repoint(
    conn: &Connection,
    account_id: &AccountId,
    from: &str,
    to: &str,
) -> Result<()> {
    conn.execute(
        "UPDATE message_copies SET message_id = ?3,
             source_message_id = coalesce(source_message_id, message_id)
         WHERE account_id = ?1 AND message_id = ?2",
        params![account_id.as_str(), from, to],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO copy_orphans (account_id, message_id, folder)
         SELECT account_id, ?3, folder FROM copy_orphans
         WHERE account_id = ?1 AND message_id = ?2",
        params![account_id.as_str(), from, to],
    )?;
    forget(conn, account_id, from)
}

/// Drop every copy and queued folder of a row that is gone.
pub(super) fn forget(conn: &Connection, account_id: &AccountId, message_id: &str) -> Result<()> {
    for sql in [
        "DELETE FROM message_copies WHERE account_id = ?1 AND message_id = ?2",
        "DELETE FROM copy_orphans WHERE account_id = ?1 AND message_id = ?2",
    ] {
        conn.execute(sql, params![account_id.as_str(), message_id])?;
    }
    Ok(())
}

/// Drop the copies each removal names and queue the folders they backed.
/// Folders and rows do not change until [`settle`]. Returns whether a row
/// took over another's local state (see [`take_over_reset_row`]).
pub(super) fn apply_removals(
    conn: &Connection,
    account_id: &AccountId,
    removals: &[FolderRemoval],
) -> Result<bool> {
    let mut changed = false;
    for removal in removals {
        match &removal.kind {
            RemovalKind::Listing {
                uidvalidity,
                present,
                through,
                found,
                sweep,
            } => {
                for (uid, message_id) in found {
                    record_found(conn, account_id, removal, *uidvalidity, *uid, message_id)?;
                }
                let listed = |uid: u32| uid > *through || present.binary_search(&uid).is_ok();
                let stored = {
                    let mut stmt = conn.prepare(
                        "SELECT uidvalidity, uid, message_id FROM message_copies
                         WHERE account_id = ?1 AND mailbox = ?2",
                    )?;
                    stmt.query_map(params![account_id.as_str(), removal.mailbox], |row| {
                        Ok((
                            row.get::<_, u32>(0)?,
                            row.get::<_, u32>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?
                };
                // Rows with a copy here under the current UIDVALIDITY.
                let current: HashSet<&str> = stored
                    .iter()
                    .filter(|(validity, _, _)| validity == uidvalidity)
                    .map(|(_, _, id)| id.as_str())
                    .collect();
                let mut doomed = Vec::new();
                for (validity, uid, message_id) in &stored {
                    let gone = if validity == uidvalidity {
                        !listed(*uid)
                    } else if current.contains(message_id.as_str()) {
                        // The row has its copy under the new UIDVALIDITY.
                        true
                    } else if take_over_reset_row(
                        conn,
                        account_id,
                        removal,
                        *uidvalidity,
                        *validity,
                        *uid,
                        message_id,
                        found,
                    )? {
                        changed = true;
                        true
                    } else {
                        // Nothing names the row under the new UIDVALIDITY: the
                        // body fetch can skip mail (flagged \Deleted, too
                        // large), and mail with no Message-ID has a new id. Its
                        // UID is still taken, so keep the copy until it is not.
                        present.binary_search(uid).is_err()
                    };
                    if gone {
                        doomed.push((*validity, *uid));
                    }
                }
                for (validity, uid) in doomed {
                    changed |= drop_copy(conn, account_id, &removal.mailbox, validity, uid, uid)?;
                }
                if *sweep {
                    sweep_folder(conn, account_id, removal, *uidvalidity)?;
                }
            }
            RemovalKind::Vanished {
                uidvalidity,
                ranges,
            } => {
                for (low, high) in ranges {
                    changed |= drop_copy(
                        conn,
                        account_id,
                        &removal.mailbox,
                        *uidvalidity,
                        *low,
                        *high,
                    )?;
                }
            }
        }
    }
    Ok(changed)
}

/// After a UIDVALIDITY change, mail with no Message-ID is stored again under
/// a new id (it is made from the UIDVALIDITY). When `message_id` is such a
/// row for the old copy, find the new row the same mail made in this mailbox
/// (same sender, subject, date, and body) and give it the old row's labels,
/// star, archive bit, and snooze. Returns whether it did; the old row then
/// has no copy left and goes at [`settle`].
#[allow(clippy::too_many_arguments)]
fn take_over_reset_row(
    conn: &Connection,
    account_id: &AccountId,
    removal: &FolderRemoval,
    uidvalidity: u32,
    old_validity: u32,
    old_uid: u32,
    message_id: &str,
    found: &[(u32, MessageId)],
) -> Result<bool> {
    let synthetic =
        |validity: u32, uid: u32| format!("uid.{validity}.{uid}.{}@imap.fell", removal.mailbox);
    if message_id != synthetic(old_validity, old_uid) {
        return Ok(false);
    }
    let Some((old, _)) = find_stored(conn, account_id, &MessageId(message_id.into()))? else {
        return Ok(false);
    };
    let old_fingerprint = fingerprint(conn, account_id, &old.canonical_id)?;
    // The same UID first: a server that rebuilt the mailbox in order often
    // keeps it.
    let mut candidates: Vec<&(u32, MessageId)> = found
        .iter()
        .filter(|(uid, id)| id.as_str() == synthetic(uidvalidity, *uid))
        .collect();
    candidates.sort_by_key(|(uid, _)| (*uid != old_uid, *uid));
    for (_, id) in candidates {
        let Some((new, via_alias)) = find_stored(conn, account_id, id)? else {
            continue;
        };
        let same = !via_alias
            && new.canonical_id != old.canonical_id
            && new.from_email == old.from_email
            && new.subject == old.subject
            && new.date_unix == old.date_unix
            && fingerprint(conn, account_id, &new.canonical_id)? == old_fingerprint;
        if same {
            take_local_state(conn, account_id, &old, &new)?;
            return Ok(true);
        }
    }
    Ok(false)
}

fn fingerprint(conn: &Connection, account_id: &AccountId, message_id: &str) -> Result<String> {
    Ok(conn.query_row(
        "SELECT body_fingerprint FROM messages WHERE account_id = ?1 AND message_id = ?2",
        params![account_id.as_str(), message_id],
        |row| row.get(0),
    )?)
}

fn record_found(
    conn: &Connection,
    account_id: &AccountId,
    removal: &FolderRemoval,
    uidvalidity: u32,
    uid: u32,
    message_id: &MessageId,
) -> Result<()> {
    link(
        conn,
        account_id,
        &crate::imap::RemoteCopy {
            mailbox: removal.mailbox.clone(),
            folder: removal.folder.clone(),
            uidvalidity,
            uid,
        },
        message_id,
    )?;
    Ok(())
}

/// Attach a mailbox UID to an existing row by Message-ID (including aliases).
pub(super) fn link(
    conn: &Connection,
    account_id: &AccountId,
    copy: &crate::imap::RemoteCopy,
    message_id: &MessageId,
) -> Result<bool> {
    // A copy sync never stored (oversized, flagged deleted, removed here) has
    // no row to back.
    let Some(row) = canonical_id_on(conn, account_id, message_id)? else {
        return Ok(false);
    };
    if crate::outbox::drafts::hides(conn, account_id, copy, message_id)? {
        return Ok(false);
    }
    let inserted = conn
        .prepare_cached(
            "INSERT INTO message_copies
            (account_id, mailbox, uidvalidity, uid, message_id, folder, source_message_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(account_id, mailbox, uidvalidity, uid) DO UPDATE SET
             source_message_id = excluded.source_message_id
         WHERE message_copies.message_id = excluded.message_id
           AND message_copies.source_message_id IS NULL",
        )?
        .execute(params![
            account_id.as_str(),
            copy.mailbox,
            copy.uidvalidity,
            copy.uid,
            row,
            copy.folder,
            message_id.as_str(),
        ])?;
    super::sent::copy_arrived(conn, account_id, &row, &copy.folder)?;
    if inserted != 0 && super::views::has_view(conn, account_id, &copy.mailbox)? {
        super::views::retire_restore(conn, account_id, &row, &copy.folder)?;
        super::views::refresh_message(conn, account_id, &row)?;
    }
    Ok(true)
}

/// Attach a newly discovered copy and add a physical folder when it is live.
/// An attached copy reports whether its row gained Inbox membership.
pub(super) fn link_arrival(
    conn: &Connection,
    account: &AccountId,
    copy: &crate::imap::RemoteCopy,
    id: &MessageId,
    roles: &FolderRoles,
) -> Result<Option<bool>> {
    if !link(conn, account, copy, id)? {
        return Ok(None);
    }
    if !super::views::has_view(conn, account, &copy.mailbox)?
        && let Some((stored, _)) = find_stored(conn, account, id)?
        && add_physical_folder(conn, account, &stored, &copy.folder)?
    {
        return Ok(Some(
            roles.is(FolderRole::Inbox, &copy.folder)
                && !super::inbox_arrivals::has_inbox(roles, &stored.folders),
        ));
    }
    Ok(Some(false))
}

pub(super) fn add_physical_folder(
    conn: &Connection,
    account: &AccountId,
    stored: &Arrival,
    folder: &str,
) -> Result<bool> {
    let mut folders = split_field(&stored.folders);
    if folders.iter().any(|have| have.eq_ignore_ascii_case(folder))
        || crate::actions::tombstoned_folders(conn, account, &stored.canonical_id)?
            .iter()
            .any(|have| have.eq_ignore_ascii_case(folder))
    {
        return Ok(false);
    }
    folders.push(folder.to_owned());
    write_folders(conn, account, stored, &folders)
}

/// The imported copy is shown by its local compose row. Settle this UID
/// immediately so both representations never occupy the list together.
pub(super) fn hide_draft(
    conn: &Connection,
    account: &AccountId,
    copy: &crate::outbox::drafts::Copy,
) -> Result<bool> {
    let mailbox = crate::imap::escape_mailbox(&copy.mailbox);
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT message_id, folder FROM message_copies
         WHERE account_id = ?1 AND mailbox = ?2 AND uidvalidity = ?3 AND uid = ?4",
            params![account.as_str(), mailbox, copy.validity, copy.uid],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((message, folder)) = row else {
        return Ok(false);
    };
    let mut changed = drop_copy(conn, account, &mailbox, copy.validity, copy.uid, copy.uid)?;
    if matches!(
        settle_one(conn, account, &message, &folder, Settle::All, &mut changed)?,
        Outcome::Done
    ) {
        conn.execute(
            "DELETE FROM copy_orphans WHERE account_id = ?1 AND message_id = ?2 AND folder = ?3",
            params![account.as_str(), message, folder],
        )?;
    }
    Ok(changed)
}

pub(super) fn drop_copy(
    conn: &Connection,
    account_id: &AccountId,
    mailbox: &str,
    uidvalidity: u32,
    low: u32,
    high: u32,
) -> Result<bool> {
    let range = params![account_id.as_str(), mailbox, uidvalidity, low, high];
    if super::list_echoes::has_pending(conn, account_id)? {
        conn.prepare_cached(
            "INSERT INTO copy_orphans (account_id, message_id, folder, sources_known)
             SELECT c.account_id, c.message_id, c.folder,
                    MIN(c.source_message_id IS NOT NULL AND c.source_message_id != '') AND EXISTS (
                        SELECT 1 FROM pending_list_echoes p
                        WHERE p.account_id = c.account_id AND p.keeper_id = c.message_id
                    )
             FROM message_copies c WHERE c.account_id = ?1 AND c.mailbox = ?2 AND c.uidvalidity = ?3
               AND c.uid BETWEEN ?4 AND ?5 GROUP BY c.account_id, c.message_id, c.folder
             ON CONFLICT (account_id, message_id, folder) DO UPDATE SET
                sources_known = copy_orphans.sources_known AND excluded.sources_known",
        )?
        .execute(range)?;
        conn.prepare_cached(
            "INSERT OR IGNORE INTO copy_orphan_sources (account_id, message_id, folder, source_message_id)
             SELECT c.account_id, c.message_id, c.folder, c.source_message_id FROM message_copies c
             CROSS JOIN copy_orphans q ON q.account_id = c.account_id AND q.message_id = c.message_id
                 AND q.folder = c.folder AND q.sources_known
             WHERE c.account_id = ?1 AND c.mailbox = ?2 AND c.uidvalidity = ?3 AND c.uid BETWEEN ?4 AND ?5",
        )?.execute(range)?;
    } else {
        conn.prepare_cached(
            "INSERT OR IGNORE INTO copy_orphans (account_id, message_id, folder)
             SELECT account_id, message_id, folder FROM message_copies
             WHERE account_id = ?1 AND mailbox = ?2 AND uidvalidity = ?3 AND uid BETWEEN ?4 AND ?5",
        )?
        .execute(range)?;
    }
    let virtual_mailbox = super::views::has_view(conn, account_id, mailbox)?;
    if virtual_mailbox {
        conn.prepare_cached(
            "INSERT OR IGNORE INTO thread_summary_dirty (account_id, thread_id)
             SELECT m.account_id, m.thread_id FROM message_copies c
             JOIN messages m ON m.account_id = c.account_id AND m.message_id = c.message_id
             WHERE c.account_id = ?1 AND c.mailbox = ?2 AND c.uidvalidity = ?3
               AND c.uid BETWEEN ?4 AND ?5",
        )?
        .execute(params![
            account_id.as_str(),
            mailbox,
            uidvalidity,
            low,
            high
        ])?;
    }
    let dropped = conn.execute(
        "DELETE FROM message_copies
         WHERE account_id = ?1 AND mailbox = ?2 AND uidvalidity = ?3 AND uid BETWEEN ?4 AND ?5",
        params![account_id.as_str(), mailbox, uidvalidity, low, high],
    )?;
    Ok(virtual_mailbox && dropped > 0)
}

/// Rows in folder `?2` with no copy in mailbox `?3` under UIDVALIDITY `?4`.
pub(super) const SWEEP_STALE: &str = "SELECT m.message_id FROM messages m
     WHERE m.account_id = ?1
       AND instr(char(30) || m.folders || char(30), char(30) || ?2 || char(30)) > 0
       AND NOT EXISTS (
           SELECT 1 FROM message_copies c INDEXED BY idx_message_copies_row
           WHERE c.account_id = m.account_id AND c.message_id = m.message_id
             AND c.mailbox = ?3 AND c.uidvalidity = ?4
       )
       AND NOT EXISTS (
           SELECT 1 FROM local_sent s
           WHERE s.account_id = m.account_id AND s.message_id = m.message_id AND s.folder = ?2
       )";

/// Rows that list this folder but have no copy in the mailbox. Only for a
/// listing that recorded every present copy. A row a local action touched
/// keeps its folders: that folder may be one the action added.
///
/// The copy lookup goes by row. Left to itself SQLite reads every copy in
/// the mailbox for each row, and a 50,000-message mailbox held the write
/// lock for minutes.
fn sweep_folder(
    conn: &Connection,
    account_id: &AccountId,
    removal: &FolderRemoval,
    uidvalidity: u32,
) -> Result<()> {
    let mut stmt = conn.prepare(SWEEP_STALE)?;
    let stale = stmt
        .query_map(
            params![
                account_id.as_str(),
                removal.folder,
                removal.mailbox,
                uidvalidity
            ],
            |row| row.get::<_, String>(0),
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let local = LocalTouch::new(conn)?;
    for message_id in stale {
        if local.touched(conn, account_id, &message_id)? {
            continue;
        }
        conn.execute(
            "INSERT OR IGNORE INTO copy_orphans (account_id, message_id, folder)
             VALUES (?1, ?2, ?3)",
            params![account_id.as_str(), message_id, removal.folder],
        )?;
    }
    Ok(())
}

/// Local archive, move, delete, and label state lives in tables that exist
/// only once an action has run.
struct LocalTouch {
    tombstones: bool,
    actions: bool,
}

impl LocalTouch {
    fn new(conn: &Connection) -> Result<Self> {
        Ok(Self {
            tombstones: table_exists(conn, "local_folder_tombstones")?,
            actions: table_exists(conn, "local_action_messages")?
                && table_exists(conn, "local_actions")?,
        })
    }

    fn touched(&self, conn: &Connection, account_id: &AccountId, message_id: &str) -> Result<bool> {
        if self.tombstones {
            let hit: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM local_folder_tombstones
                     WHERE account_id = ?1 AND message_id = ?2 LIMIT 1",
                    params![account_id.as_str(), message_id],
                    |row| row.get(0),
                )
                .optional()?;
            if hit.is_some() {
                return Ok(true);
            }
        }
        if self.actions {
            let hit: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM local_action_messages m
                     JOIN local_actions a ON a.id = m.action_id
                     WHERE a.account_id = ?1 AND m.message_id = ?2 AND a.undone = 0
                     LIMIT 1",
                    params![account_id.as_str(), message_id],
                    |row| row.get(0),
                )
                .optional()?;
            if hit.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Take queued folders off their rows. Returns whether a row changed.
///
/// A folder stays while any copy of the row is still in it. A row that would
/// be left with no folder is deleted when it has no copy left either and
/// `settle` is [`Settle::All`]; otherwise it keeps its last folder.
pub(super) fn settle(conn: &Connection, account_id: &AccountId, settle: Settle) -> Result<bool> {
    if settle == Settle::Later {
        return Ok(false);
    }
    let queued = {
        let mut stmt = conn.prepare(
            "SELECT message_id, folder FROM copy_orphans WHERE account_id = ?1
             ORDER BY message_id, folder",
        )?;
        stmt.query_map(params![account_id.as_str()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let mut changed = false;
    let mut deleted = HashSet::new();
    let mut checked_keywords = HashSet::new();
    let bridge = !queued.is_empty() && super::views::is_bridge(conn, account_id)?;
    for (message_id, folder) in queued {
        if deleted.contains(&message_id) {
            continue;
        }
        if checked_keywords.insert(message_id.clone()) {
            changed |= super::keywords::reconcile(conn, account_id, &message_id, &[], true)?;
            if bridge {
                changed |= reconcile_star(conn, account_id, &message_id)?;
            }
        }
        let done = settle_one(conn, account_id, &message_id, &folder, settle, &mut changed)?;
        match done {
            Outcome::Deleted => {
                deleted.insert(message_id);
            }
            Outcome::Done => {
                // An incomplete pass can drop the joined row's stale folder
                // while the missing source UID is still undiscovered elsewhere.
                // Keep its orphan until a full pass or until each missing
                // original is independently accounted for in this folder.
                conn.execute(
                    "DELETE FROM copy_orphans
                     WHERE account_id = ?1 AND message_id = ?2 AND folder = ?3
                       AND (?4 OR NOT EXISTS (
                           SELECT 1 FROM pending_list_echoes
                           WHERE account_id = ?1 AND keeper_id = ?2
                       ) OR (sources_known AND EXISTS (
                           SELECT 1 FROM copy_orphan_sources s
                           WHERE s.account_id = ?1 AND s.message_id = ?2 AND s.folder = ?3
                       ) AND NOT EXISTS (
                           SELECT 1 FROM copy_orphan_sources s
                           WHERE s.account_id = ?1 AND s.message_id = ?2 AND s.folder = ?3
                             AND NOT EXISTS (
                               SELECT 1 FROM message_copies c LEFT JOIN mailbox_views v
                                 ON v.account_id = c.account_id AND v.mailbox = c.mailbox
                               WHERE c.account_id = s.account_id AND c.message_id = s.message_id
                                 AND c.folder = s.folder AND c.source_message_id = s.source_message_id
                                 AND v.mailbox IS NULL
                             )
                       )))",
                    params![
                        account_id.as_str(),
                        message_id,
                        folder,
                        settle == Settle::All
                    ],
                )?;
            }
            Outcome::Wait => {}
        }
    }
    Ok(changed)
}

enum Outcome {
    Done,
    Deleted,
    Wait,
}

fn settle_one(
    conn: &Connection,
    account_id: &AccountId,
    message_id: &str,
    folder: &str,
    settle: Settle,
    changed: &mut bool,
) -> Result<Outcome> {
    let Some((stored, via_alias)) = find_stored(conn, account_id, &MessageId(message_id.into()))?
    else {
        return Ok(Outcome::Done);
    };
    if via_alias {
        // Queued before a merge renamed the row; the copies moved with it.
        repoint(conn, account_id, message_id, &stored.canonical_id)?;
        return Ok(Outcome::Done);
    }
    let still_here: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM message_copies
             WHERE account_id = ?1 AND message_id = ?2 AND folder = ?3
             UNION ALL
             SELECT 1 FROM local_sent WHERE account_id = ?1 AND message_id = ?2 AND folder = ?3
             LIMIT 1",
            params![account_id.as_str(), stored.canonical_id, folder],
            |row| row.get(0),
        )
        .optional()?;
    if still_here.is_some() {
        return Ok(Outcome::Done);
    }
    let tokens = split_field(&stored.folders);
    if tokens.iter().any(|token| token == folder)
        && super::sent::preserve_during_draft_cleanup(
            conn,
            account_id,
            &stored.canonical_id,
            folder,
        )?
    {
        return Ok(Outcome::Done);
    }
    let kept: Vec<String> = tokens
        .iter()
        .filter(|token| token.as_str() != folder)
        .cloned()
        .collect();
    // Asked again at the next settle, once the move has placed its copy.
    if kept.len() != tokens.len() && moving_into(conn, account_id, &stored.canonical_id, folder)? {
        return Ok(Outcome::Wait);
    }
    if kept.is_empty() {
        let (any_copy, ordinary): (bool, bool) = conn
            .prepare_cached(
                "SELECT COUNT(*) != 0 OR EXISTS (
                    SELECT 1 FROM local_all_mail_restores r
                    WHERE r.account_id = ?1 AND r.message_id = ?2
                 ), COUNT(*) != COUNT(v.mailbox)
             FROM message_copies c LEFT JOIN mailbox_views v
               ON v.account_id = c.account_id AND v.mailbox = c.mailbox
             WHERE c.account_id = ?1 AND c.message_id = ?2",
            )?
            .query_row(params![account_id.as_str(), stored.canonical_id], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
        if ordinary {
            // Still on the server under a folder the row no longer lists
            // (a local action took it off). Keep the last folder.
            return Ok(Outcome::Done);
        }
        if !any_copy {
            if settle != Settle::All {
                return Ok(Outcome::Wait);
            }
            delete_stored(conn, account_id, &MessageId(stored.canonical_id.clone()))?;
            *changed = true;
            return Ok(Outcome::Deleted);
        }
    }
    *changed |= write_folders(conn, account_id, &stored, &kept)?;
    Ok(Outcome::Done)
}

pub(super) fn write_folders(
    conn: &Connection,
    account_id: &AccountId,
    stored: &Arrival,
    folders: &[String],
) -> Result<bool> {
    let folders = join_tokens(folders);
    if folders == stored.folders {
        return Ok(false);
    }
    let indexed = |folders: &str| {
        terms_for_indexed(IndexedText {
            subject: &stored.subject,
            from_name: stored.from_name.as_deref(),
            from_email: &stored.from_email,
            body: &stored.body,
            to_line: &stored.to_line,
            cc_line: &stored.cc_line,
            bcc_line: &stored.bcc_line,
            folders,
            labels: &stored.labels,
        })
    };
    let old_terms = indexed(&stored.folders);
    let new_terms = indexed(&folders);
    conn.execute(
        "UPDATE messages SET folders = ?1 WHERE account_id = ?2 AND message_id = ?3",
        params![folders, account_id.as_str(), stored.canonical_id],
    )?;
    sync_terms(conn, account_id.as_str(), &old_terms, &new_terms)?;
    Ok(true)
}

/// Put a verified live source back on a locally moved message. Another
/// copy in the destination, or a separate move into it, keeps that folder.
pub(crate) fn restore_move_source(
    conn: &Connection,
    account: &AccountId,
    entry: &crate::outbox::OutboxEntry,
    mailbox: &str,
    uidvalidity: u32,
    uid: u32,
) -> Result<bool> {
    restore_move_membership(conn, account, entry, Some((mailbox, uidvalidity, uid)))
}

pub(crate) fn discard_held_move(
    conn: &Connection,
    account: &AccountId,
    entry: &crate::outbox::OutboxEntry,
) -> Result<bool> {
    restore_move_membership(conn, account, entry, None)
}

fn restore_move_membership(
    conn: &Connection,
    account: &AccountId,
    entry: &crate::outbox::OutboxEntry,
    verified: Option<(&str, u32, u32)>,
) -> Result<bool> {
    let id = MessageId(crate::outbox::move_message_id(conn, account, entry)?);
    let Some((stored, _)) = find_stored(conn, account, &id)? else {
        return Ok(false);
    };
    if let Some(action) = entry.action_id {
        conn.execute(
            "DELETE FROM local_folder_tombstones
             WHERE account_id = ?1 AND action_id = ?2 AND message_id IN (?3, ?4)
               AND folder = ?5 COLLATE NOCASE",
            params![
                account.as_str(),
                action,
                id.as_str(),
                stored.canonical_id,
                entry.source_folder
            ],
        )?;
    }
    let source = &entry.source_folder;
    if crate::actions::tombstoned_folders(conn, account, &stored.canonical_id)?
        .iter()
        .any(|folder| folder.eq_ignore_ascii_case(source))
    {
        return Ok(false);
    }
    if let Some((mailbox, uidvalidity, uid)) = verified {
        link(
            conn,
            account,
            &crate::imap::RemoteCopy {
                mailbox: crate::imap::escape_mailbox(mailbox),
                folder: source.clone(),
                uidvalidity,
                uid,
            },
            &id,
        )?;
    }
    let target = &entry.target_folder;
    let has_target = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM message_copies
                        WHERE account_id = ?1 AND message_id = ?2 AND folder = ?3 COLLATE NOCASE)
             OR EXISTS (SELECT 1 FROM local_sent
                        WHERE account_id = ?1 AND message_id = ?2 AND folder = ?3 COLLATE NOCASE)",
        params![account.as_str(), stored.canonical_id, target],
        |row| row.get::<_, bool>(0),
    )? || moving_into(conn, account, &stored.canonical_id, target)?;
    let mut folders = split_field(&stored.folders);
    if !has_target {
        folders.retain(|folder| !folder.eq_ignore_ascii_case(target));
    }
    let mut live = conn.prepare_cached(
        "SELECT DISTINCT c.folder FROM message_copies c LEFT JOIN mailbox_views v
           ON v.account_id = c.account_id AND v.mailbox = c.mailbox
         WHERE c.account_id = ?1 AND c.message_id = ?2 AND v.mailbox IS NULL",
    )?;
    let live = if verified.is_none() {
        live.query_map(params![account.as_str(), stored.canonical_id], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    let replacements = if live.is_empty() {
        std::slice::from_ref(source)
    } else {
        &live
    };
    let tombstones = crate::actions::tombstoned_folders(conn, account, &stored.canonical_id)?;
    for folder in replacements {
        if !folders
            .iter()
            .chain(&tombstones)
            .any(|current| current.eq_ignore_ascii_case(folder))
        {
            folders.push(folder.clone());
        }
    }
    write_folders(conn, account, &stored, &folders)?;
    conn.prepare_cached(
        "UPDATE server_outbox SET source_restored = 1 WHERE account_id = ?1 AND id = ?2",
    )?
    .execute(params![account.as_str(), entry.id])?;
    Ok(true)
}

/// A positive observation on any live copy supplies a star. A pending
/// change made in Fell wins until the existing write-back path settles it.
pub(super) fn reconcile_star(
    conn: &Connection,
    account_id: &AccountId,
    message_id: &str,
) -> Result<bool> {
    let changed = conn
        .prepare_cached(
            "WITH observed(star) AS (
             SELECT MAX(CASE v.kind WHEN 'starred' THEN 1 ELSE c.flagged END)
             FROM message_copies c LEFT JOIN mailbox_views v
               ON v.account_id = c.account_id AND v.mailbox = c.mailbox
             WHERE c.account_id = ?1 AND c.message_id = ?2
         )
         UPDATE messages SET starred = (SELECT star FROM observed)
         WHERE account_id = ?1 AND message_id = ?2 AND starred != (SELECT star FROM observed)
           AND NOT EXISTS (
               SELECT 1 FROM local_flag_intents
               WHERE account_id = ?1 AND message_id = ?2 AND starred IS NOT NULL
           )",
        )?
        .execute(params![account_id.as_str(), message_id])?;
    Ok(changed != 0)
}

/// A write-back row not yet settled moves the message into `folder`.
fn moving_into(
    conn: &Connection,
    account_id: &AccountId,
    message_id: &str,
    folder: &str,
) -> Result<bool> {
    if !table_exists(conn, "server_outbox")? {
        return Ok(false);
    }
    let hit: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM server_outbox
             WHERE account_id = ?1 AND message_id = ?2 AND kind = 'move' AND state IN ('pending', 'held')
               AND target_folder = ?3 COLLATE NOCASE
             LIMIT 1",
            params![account_id.as_str(), message_id, folder],
            |row| row.get(0),
        )
        .optional()?;
    Ok(hit.is_some())
}

pub(crate) fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    let hit: Option<i64> = conn
        .prepare_cached("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1")?
        .query_row(params![name], |row| row.get(0))
        .optional()?;
    Ok(hit.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::{Account, BackendKind};
    use crate::backend::MailboxDelta;
    use crate::message::{Address, MessageHeaders, RemoteId};
    use crate::store::Store;
    use crate::threading::ThreadId;

    fn message(id: &str, remote: &str, folder: &str) -> Message {
        let message_id = MessageId::new(id);
        Message {
            account_id: AccountId("a".into()),
            headers: MessageHeaders {
                message_id: message_id.clone(),
                proton_conversation_id: None,
                in_reply_to: None,
                references: Vec::new(),
                from: Address {
                    name: None,
                    email: "ann@x".into(),
                },
                subject: format!("subject {id}"),
                date_unix: 1_700_000_000,
            },
            remote_id: RemoteId(remote.into()),
            thread_id: ThreadId::from_message_id(&message_id),
            snippet: String::new(),
            body_text: Some(format!("body of {id}")),
            unread: true,
            folders: vec![folder.into()],
            labels: Vec::new(),
            arrived_via: Vec::new(),
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            starred: false,
            has_attachment: false,
            archived: false,
            snooze_until: None,
            list_id: None,
            reply_to: Some(Vec::new()),
            attachment_names: Vec::new(),
            parts: None,
        }
    }

    fn copies(store: &Store) -> Vec<(String, u32, u32, String, String)> {
        let mut stmt = store
            .conn
            .prepare(
                "SELECT mailbox, uidvalidity, uid, message_id, folder FROM message_copies
                 ORDER BY mailbox, uid",
            )
            .unwrap();
        stmt.query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap()
    }

    #[test]
    fn a_copy_counts_as_stored_only_while_its_flags_can_land() {
        let store = Store::open_in_memory().unwrap();
        let account = AccountId("a".into());
        store
            .upsert_account(&Account {
                id: account.clone(),
                display_name: "A".into(),
                email: "a@x".into(),
                backend_kind: BackendKind::Imap,
            })
            .unwrap();
        store
            .apply_delta(
                &account,
                &MailboxDelta {
                    messages: vec![message("bin@x", "imap:7:3:Trash", "Trash")],
                    ..MailboxDelta::default()
                },
            )
            .unwrap();
        let stored = || store.stored_uids(&account, "Trash", 7, (1, 10)).unwrap();
        assert_eq!(stored(), vec![3]);
        // Emptied from Trash in Fell: the open action's snapshot holds it.
        let thread = ThreadId::from_message_id(&MessageId::new("bin@x"));
        store.delete_thread(&account, &thread, "Trash").unwrap();
        assert_eq!(stored(), vec![3]);
        store.undo(&account).unwrap();
        assert_eq!(stored(), vec![3]);
        // A row gone with nothing to restore it: fetch the copy like new mail.
        store
            .conn
            .execute("DELETE FROM messages WHERE message_id = 'bin@x'", [])
            .unwrap();
        assert!(stored().is_empty());
        assert_eq!(copies(&store).len(), 1);
    }

    #[test]
    fn an_older_mailbox_learns_the_copy_each_row_names() {
        let store = Store::open_in_memory().unwrap();
        store
            .upsert_account(&Account {
                id: AccountId("a".into()),
                display_name: "A".into(),
                email: "a@x".into(),
                backend_kind: BackendKind::Imap,
            })
            .unwrap();
        store
            .apply_delta(
                &AccountId("a".into()),
                &MailboxDelta {
                    messages: vec![
                        message("one@x", "imap:7:3:INBOX", "INBOX"),
                        message("two@x", "imap:9:1:&Jjo-", "☺"),
                        message("local@x", "fixture-1", "INBOX"),
                    ],
                    ..MailboxDelta::default()
                },
            )
            .unwrap();
        let recorded = copies(&store);
        assert_eq!(recorded.len(), 2);
        // A mailbox file from before the table: it is rebuilt from the rows.
        store
            .conn
            .execute_batch("DROP TABLE message_copies")
            .unwrap();
        ensure_copies(&store.conn).unwrap();
        assert_eq!(copies(&store), recorded);
        assert_eq!(
            recorded[1],
            ("INBOX".into(), 7, 3, "one@x".into(), "INBOX".into())
        );
        assert_eq!(recorded[0].4, "☺");
        // A later open leaves the table as it is.
        store
            .conn
            .execute_batch("DELETE FROM message_copies")
            .unwrap();
        ensure_copies(&store.conn).unwrap();
        assert!(copies(&store).is_empty());
    }
}
