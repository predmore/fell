//! Revisit old fingerprint joins using the independent server copies.
//! The alias and copy rows locate the sources. Only the fetched Message-ID
//! and original headers are evidence for what each source contained.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params};

use crate::backend::MailBackend;
use crate::folders::{FolderRole, FolderRoles};
use crate::{AccountId, Message, MessageId, RemoteId, Result};

use super::{Store, bodies, list_echoes};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS legacy_list_echo_scan (
    account_id TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
    after_id TEXT NOT NULL,
    complete INTEGER NOT NULL,
    retry_id TEXT,
    failures INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
";

const DEFERRED_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS legacy_list_echo_deferred (
    account_id TEXT NOT NULL,
    alias_id TEXT NOT NULL,
    keeper_id TEXT NOT NULL,
    ready INTEGER NOT NULL DEFAULT 1,
    revision INTEGER NOT NULL DEFAULT 0,
    failures INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (account_id, alias_id),
    FOREIGN KEY (account_id, alias_id) REFERENCES message_aliases(account_id, message_id) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_legacy_echo_deferred_keeper
    ON legacy_list_echo_deferred(account_id, keeper_id);
CREATE INDEX IF NOT EXISTS idx_legacy_echo_deferred_ready
    ON legacy_list_echo_deferred(account_id, alias_id) WHERE ready = 1;
";

const ALIASES_PER_PASS: usize = 32;
const COPIES_PER_PAIR: i64 = 4;
const FETCH_ATTEMPTS: i64 = 3;

#[cfg(test)]
std::thread_local! {
    static CREATE_UNDO_TABLES_DURING_SCAN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

const UNDO_INDEXES: [(&str, &str); 2] = [
    ("local_action_messages", "idx_local_action_messages_message"),
    ("local_action_flags", "idx_local_action_flags_message"),
];

pub(super) fn ensure_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA)?;
    for (column, ddl) in [
        (
            "retry_id",
            "ALTER TABLE legacy_list_echo_scan ADD COLUMN retry_id TEXT",
        ),
        (
            "failures",
            "ALTER TABLE legacy_list_echo_scan ADD COLUMN failures INTEGER NOT NULL DEFAULT 0",
        ),
    ] {
        if !bodies::has_column(conn, "legacy_list_echo_scan", column)?
            && let Err(error) = conn.execute(ddl, [])
            && !super::duplicate_column(&error)
        {
            return Err(error.into());
        }
    }
    if !super::copies::table_exists(conn, "legacy_list_echo_deferred")? {
        let tx = super::immediate_transaction(conn)?;
        if !super::copies::table_exists(&tx, "legacy_list_echo_deferred")? {
            tx.execute_batch(DEFERRED_SCHEMA)?;
            // An earlier scan had nowhere to record temporarily blocked
            // rows. Restart its bounded walk once on upgrade.
            tx.execute("DELETE FROM legacy_list_echo_scan", [])?;
        }
        tx.commit()?;
    }
    ensure_deferred_triggers(conn)?;
    Ok(())
}

fn ensure_deferred_triggers(conn: &Connection) -> Result<()> {
    for (name, event, condition, row, id) in [
        ("folders", "UPDATE OF folders, labels, archived, snooze_until, body_fingerprint ON messages",
         "old.folders IS NOT new.folders OR old.labels IS NOT new.labels OR old.archived IS NOT new.archived
          OR old.snooze_until IS NOT new.snooze_until OR old.body_fingerprint IS NOT new.body_fingerprint", "new", "message_id"),
        ("copy_added", "INSERT ON message_copies", "1", "new", "message_id"),
        ("copy_removed", "DELETE ON message_copies", "1", "old", "message_id"),
        ("copy_changed", "UPDATE OF folder, mailbox, uidvalidity, uid, source_message_id ON message_copies",
         "old.folder IS NOT new.folder OR old.mailbox IS NOT new.mailbox OR old.uidvalidity IS NOT new.uidvalidity
          OR old.uid IS NOT new.uid OR old.source_message_id IS NOT new.source_message_id", "new", "message_id"),
        ("copy_detached", "UPDATE OF message_id ON message_copies",
         "old.message_id IS NOT new.message_id", "old", "message_id"),
        ("copy_attached", "UPDATE OF message_id ON message_copies",
         "old.message_id IS NOT new.message_id", "new", "message_id"),
        ("outbox_settled", "UPDATE OF state ON server_outbox",
         "old.state IN ('pending', 'held') AND new.state NOT IN ('pending', 'held')", "new", "message_id"),
        ("outbox_removed", "DELETE ON server_outbox", "old.state IN ('pending', 'held')", "old", "message_id"),
        ("folder_restored", "DELETE ON local_folder_tombstones", "1", "old", "message_id"),
        ("flag_settled", "DELETE ON local_flag_intents", "1", "old", "message_id"),
        ("copy_settled", "DELETE ON copy_orphans", "1", "old", "message_id"),
        ("alias_removed", "DELETE ON message_aliases", "1", "old", "canonical_message_id"),
        ("join_rechecked", "DELETE ON pending_list_echoes", "1", "old", "keeper_id"),
    ] {
        conn.execute_batch(&format!(
            "CREATE TRIGGER IF NOT EXISTS legacy_echo_deferred_{name} AFTER {event}
             WHEN {condition} BEGIN
                 UPDATE legacy_list_echo_deferred SET ready = 1, revision = revision + 1, failures = 0
                 WHERE account_id = {row}.account_id AND alias_id IN (
                     SELECT alias_id FROM legacy_list_echo_deferred INDEXED BY idx_legacy_echo_deferred_keeper
                     WHERE account_id = {row}.account_id AND keeper_id = {row}.{id}
                 );
                 UPDATE legacy_list_echo_deferred SET ready = 1, revision = revision + 1, failures = 0
                 WHERE account_id = {row}.account_id AND alias_id = {row}.{id};
             END;"
        ))?;
    }
    conn.execute_batch(
        "CREATE TRIGGER IF NOT EXISTS legacy_echo_deferred_alias_inserted
         AFTER INSERT ON message_aliases
         WHEN new.header_chain_checked = 0 BEGIN
             INSERT INTO legacy_list_echo_deferred (account_id, alias_id, keeper_id)
             VALUES (new.account_id, new.message_id, new.canonical_message_id)
             ON CONFLICT(account_id, alias_id) DO NOTHING;
         END;
         CREATE TRIGGER IF NOT EXISTS legacy_echo_deferred_keeper_changed
         AFTER UPDATE OF canonical_message_id ON message_aliases
         WHEN old.canonical_message_id IS NOT new.canonical_message_id BEGIN
             UPDATE legacy_list_echo_deferred SET keeper_id = new.canonical_message_id,
                 ready = 1, revision = revision + 1, failures = 0
             WHERE account_id = new.account_id AND alias_id = new.message_id;
         END;
         CREATE TRIGGER IF NOT EXISTS legacy_echo_deferred_agent_undo AFTER UPDATE OF undone ON agent_actions
         WHEN old.undone = 0 AND new.undone = 1 BEGIN
             UPDATE legacy_list_echo_deferred SET ready = 1, revision = revision + 1, failures = 0
             WHERE account_id = new.account_id AND alias_id IN (
                 SELECT d.alias_id FROM agent_action_messages s
                 CROSS JOIN legacy_list_echo_deferred d INDEXED BY idx_legacy_echo_deferred_keeper
                   ON d.account_id = new.account_id AND d.keeper_id = s.message_id
                 WHERE s.action_id = new.id
             );
             UPDATE legacy_list_echo_deferred SET ready = 1, revision = revision + 1, failures = 0
             WHERE account_id = new.account_id AND alias_id IN
                 (SELECT message_id FROM agent_action_messages WHERE action_id = new.id);
         END;",
    )?;
    Ok(())
}

pub(super) fn wake_mailbox(conn: &Connection, account: &AccountId, mailbox: &str) -> Result<()> {
    conn.prepare_cached(
        "UPDATE legacy_list_echo_deferred SET ready = 1, revision = revision + 1, failures = 0
         WHERE account_id = ?1 AND alias_id IN (
             SELECT d.alias_id FROM message_copies c
             CROSS JOIN legacy_list_echo_deferred d INDEXED BY idx_legacy_echo_deferred_keeper
               ON d.account_id = c.account_id AND d.keeper_id = c.message_id
             WHERE c.account_id = ?1 AND c.mailbox = ?2
             UNION
             SELECT d.alias_id FROM message_copies c
             CROSS JOIN legacy_list_echo_deferred d
               ON d.account_id = c.account_id AND d.alias_id = c.message_id
             WHERE c.account_id = ?1 AND c.mailbox = ?2
         )",
    )?
    .execute(params![account.as_str(), mailbox])?;
    Ok(())
}

pub(super) fn sent_role_changed(
    conn: &Connection,
    account: &AccountId,
    mailbox: Option<&str>,
) -> Result<()> {
    if let Some(mailbox) = mailbox {
        // LIST roles carry raw mailbox names. Copy keys and view keys both
        // store the escaped part of the IMAP remote ID.
        return wake_mailbox(conn, account, &crate::imap::escape_mailbox(mailbox));
    }
    // If the explicit Sent role disappears, candidate uses the folder
    // fallback. A previously skipped copy can now be the Sent source.
    conn.prepare_cached(
        "UPDATE legacy_list_echo_deferred SET ready = 1, revision = revision + 1, failures = 0
         WHERE account_id = ?1",
    )?
    .execute([account.as_str()])?;
    Ok(())
}

#[derive(Default, PartialEq, Eq)]
struct Cursor {
    after: String,
    complete: bool,
    retry: Option<String>,
    failures: i64,
}

impl Cursor {
    fn read(conn: &Connection, account: &AccountId) -> Result<Self> {
        Ok(conn
            .prepare_cached(
                "SELECT after_id, complete, retry_id, failures FROM legacy_list_echo_scan WHERE account_id = ?1",
            )?
            .query_row([account.as_str()], |row| {
                Ok(Self {
                    after: row.get(0)?,
                    complete: row.get(1)?,
                    retry: row.get(2)?,
                    failures: row.get(3)?,
                })
            })
            .optional()?
            .unwrap_or_default())
    }

    fn save(&self, conn: &Connection, account: &AccountId) -> Result<()> {
        conn.prepare_cached(
            "INSERT INTO legacy_list_echo_scan (account_id, after_id, complete, retry_id, failures)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(account_id) DO UPDATE SET
                after_id = excluded.after_id, complete = excluded.complete,
                retry_id = excluded.retry_id, failures = excluded.failures",
        )?
        .execute(params![
            account.as_str(),
            self.after,
            self.complete,
            self.retry,
            self.failures
        ])?;
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
struct ServerCopy {
    remote: RemoteId,
    folder: String,
    source: Option<String>,
    seen: Option<bool>,
    flagged: Option<bool>,
    view: bool,
}

#[derive(PartialEq, Eq)]
struct Pair {
    keeper: String,
    alias: String,
    copies: Vec<ServerCopy>,
    fingerprint: String,
    unread: bool,
    starred: bool,
}

enum Candidate {
    Ready(Pair),
    Skipped,
    UndoIndexMissing,
}

impl Store {
    /// One page and at most one verified pair per successful sync. Network
    /// reads and MIME compression happen before acquiring the write lock.
    pub(crate) fn repair_legacy_list_echoes(
        &self,
        account: &AccountId,
        backend: &dyn MailBackend,
        stop: &dyn Fn() -> bool,
    ) -> Result<bool> {
        let cursor = Cursor::read(&self.conn, account)?;
        if stop() {
            return Ok(false);
        }
        if cursor.complete {
            return self.repair_deferred_echo(account, backend, stop);
        }
        let page = {
            let mut stmt = self.conn.prepare_cached(
                "SELECT message_id, header_chain_checked FROM message_aliases
                 WHERE account_id = ?1 AND message_id > ?2 ORDER BY message_id LIMIT ?3",
            )?;
            stmt.query_map(
                params![account.as_str(), cursor.after, ALIASES_PER_PASS as i64],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        if page.iter().any(|(_, checked)| !checked) {
            self.ensure_legacy_undo_indexes()?;
        }
        #[cfg(test)]
        if CREATE_UNDO_TABLES_DURING_SCAN.replace(false) {
            crate::actions::ensure_action_schema(&self.conn)?;
        }
        let mut next = Cursor {
            after: cursor.after.clone(),
            complete: page.len() < ALIASES_PER_PASS,
            ..Cursor::default()
        };
        let mut checked_pair = None;
        let mut blocked = Vec::new();
        for (alias, checked) in page {
            let previous = std::mem::replace(&mut next.after, alias);
            if checked {
                continue;
            }
            let pair = match candidate(&self.conn, account, &next.after)? {
                Candidate::Ready(pair) => pair,
                Candidate::Skipped => {
                    blocked.push((next.after.clone(), true));
                    continue;
                }
                // Retry the same page after the sync worker builds the
                // new table's undo index. No cursor change is committed.
                Candidate::UndoIndexMissing => return Ok(false),
            };
            next.complete = false;
            let originals = match fetch_pair(&pair, backend, stop) {
                Ok(Some(raw)) => {
                    let originals = verify(account, &pair, raw, backend);
                    if originals.is_none() {
                        blocked.push((next.after.clone(), false));
                    }
                    originals
                }
                Ok(None) | Err(_) => {
                    // A refused UID must not keep the rest of the account
                    // behind it forever. A stopped pass spends no attempt.
                    let past = if cursor.retry.as_deref() == Some(&next.after) {
                        cursor.failures
                    } else {
                        0
                    };
                    if past + 1 < FETCH_ATTEMPTS {
                        next.retry = Some(std::mem::replace(&mut next.after, previous));
                        next.failures = past + 1;
                    } else {
                        // A changed copy can make the exhausted UID retryable again.
                        blocked.push((next.after.clone(), false));
                    }
                    None
                }
            };
            checked_pair = Some((pair, originals));
            break;
        }
        if stop() {
            return Ok(false);
        }
        let tx = self.begin_sync_write()?;
        if Cursor::read(&tx, account)? != cursor {
            return Ok(false);
        }
        let changed = if let Some((pair, originals)) = &checked_pair {
            if !matches!(candidate(&tx, account, &pair.alias)?, Candidate::Ready(current) if current == *pair)
            {
                // A copy or local edit changed while the fetch was open.
                return Ok(false);
            }
            if let Some(originals) = originals {
                self.apply_verified_echo(&tx, account, pair, originals)?
            } else {
                false
            }
        } else {
            false
        };
        for (alias, ready) in blocked {
            tx.prepare_cached(
                "INSERT INTO legacy_list_echo_deferred (account_id, alias_id, keeper_id, ready)
                 SELECT account_id, message_id, canonical_message_id, ?3 FROM message_aliases
                 WHERE account_id = ?1 AND message_id = ?2 AND header_chain_checked = 0
                 ON CONFLICT(account_id, alias_id) DO UPDATE SET
                     ready = excluded.ready, failures = 0",
            )?
            .execute(params![account.as_str(), alias, ready])?;
        }
        next.save(&tx, account)?;
        tx.commit()?;
        Ok(changed)
    }

    /// Check a bounded page of queued aliases and fetch at most one pair.
    /// Each revision guards the work against newer copy or filing changes.
    fn repair_deferred_echo(
        &self,
        account: &AccountId,
        backend: &dyn MailBackend,
        stop: &dyn Fn() -> bool,
    ) -> Result<bool> {
        let page: Vec<(String, i64, i64)> = {
            let mut stmt = self.conn.prepare_cached(
                "SELECT alias_id, revision, failures
                 FROM legacy_list_echo_deferred INDEXED BY idx_legacy_echo_deferred_ready
                 WHERE account_id = ?1 AND ready = 1 ORDER BY alias_id LIMIT ?2",
            )?;
            stmt.query_map(params![account.as_str(), ALIASES_PER_PASS as i64], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<rusqlite::Result<_>>()?
        };
        if page.is_empty() {
            return Ok(false);
        }
        self.ensure_legacy_undo_indexes()?;
        let mut skipped = Vec::new();
        let mut attempted = None;
        for key in page {
            if stop() {
                return Ok(false);
            }
            match candidate(&self.conn, account, &key.0)? {
                Candidate::Ready(pair) => {
                    let (originals, refused) = match fetch_pair(&pair, backend, stop) {
                        Ok(Some(raw)) => (verify(account, &pair, raw, backend), false),
                        Ok(None) | Err(_) => (None, true),
                    };
                    attempted = Some((key, pair, originals, refused));
                    break;
                }
                Candidate::Skipped => skipped.push(key),
                Candidate::UndoIndexMissing => return Ok(false),
            }
        }
        if stop() {
            return Ok(false);
        }
        let tx = self.begin_sync_write()?;
        for (alias, revision, failures) in skipped {
            if let Candidate::Skipped = candidate(&tx, account, &alias)? {
                tx.prepare_cached(
                    "UPDATE legacy_list_echo_deferred SET ready = 0
                     WHERE account_id = ?1 AND alias_id = ?2 AND revision = ?3 AND failures = ?4",
                )?
                .execute(params![account.as_str(), alias, revision, failures])?;
            }
        }
        let mut changed = false;
        if let Some(((alias, revision, failures), pair, originals, refused)) = attempted
            && tx.prepare_cached(
                "SELECT 1 FROM legacy_list_echo_deferred
                 WHERE account_id = ?1 AND alias_id = ?2 AND revision = ?3 AND failures = ?4 AND ready = 1",
            )?.exists(params![account.as_str(), alias, revision, failures])?
            && matches!(candidate(&tx, account, &alias)?, Candidate::Ready(current) if current == pair)
        {
            if let Some(originals) = originals {
                changed = self.apply_verified_echo(&tx, account, &pair, &originals)?;
            } else {
                // A rejected pair can become verifiable when a physical
                // copy is replaced. Wait for that evidence to wake it.
                let failures = if refused { failures + 1 } else { 0 };
                tx.prepare_cached(
                    "UPDATE legacy_list_echo_deferred SET ready = ?3, failures = ?4
                     WHERE account_id = ?1 AND alias_id = ?2",
                )?
                .execute(params![account.as_str(), alias, refused && failures < FETCH_ATTEMPTS, failures])?;
            }
        }
        tx.commit()?;
        Ok(changed)
    }

    fn apply_verified_echo(
        &self,
        tx: &Connection,
        account: &AccountId,
        pair: &Pair,
        originals: &Originals,
    ) -> Result<bool> {
        tx.prepare_cached(
            "DELETE FROM legacy_list_echo_deferred WHERE account_id = ?1 AND alias_id = ?2",
        )?
        .execute(params![account.as_str(), pair.alias])?;
        if stage_pair(tx, account, pair, originals)? && list_echoes::recheck(tx, account)? {
            self.rethread_written(tx, account)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Build each index once on the sync worker, behind waiting writes.
    /// Candidate repair can then look at the two originals' exact histories.
    fn ensure_legacy_undo_indexes(&self) -> Result<()> {
        for (table, index) in UNDO_INDEXES {
            if !super::copies::table_exists(&self.conn, table)? {
                continue;
            }
            let trigger = format!("legacy_echo_deferred_{table}_deleted");
            let has_trigger: bool = self.conn.prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'trigger' AND name = ?1)",
            )?.query_row([&trigger], |row| row.get(0))?;
            if !has_trigger || !has_undo_index(&self.conn, index)? {
                let tx = self.begin_sync_write()?;
                tx.execute_batch(&format!(
                    "CREATE INDEX IF NOT EXISTS {index} ON {table}(message_id, action_id);
                     CREATE TRIGGER IF NOT EXISTS {trigger} AFTER DELETE ON {table} BEGIN
                         UPDATE legacy_list_echo_deferred SET ready = 1, revision = revision + 1, failures = 0
                         WHERE account_id = (SELECT account_id FROM local_actions WHERE id = old.action_id)
                           AND alias_id IN (
                               SELECT alias_id FROM legacy_list_echo_deferred INDEXED BY idx_legacy_echo_deferred_keeper
                               WHERE account_id = (SELECT account_id FROM local_actions WHERE id = old.action_id)
                                 AND keeper_id = old.message_id
                           );
                         UPDATE legacy_list_echo_deferred SET ready = 1, revision = revision + 1, failures = 0
                         WHERE account_id = (SELECT account_id FROM local_actions WHERE id = old.action_id)
                           AND alias_id = old.message_id;
                     END;"
                ))?;
                tx.commit()?;
            }
        }
        Ok(())
    }
}

/// Only pairs with a unique identity for every current physical copy are
/// eligible. A projected folder or local edit can hide evidence of ownership.
fn candidate(conn: &Connection, account: &AccountId, alias: &str) -> Result<Candidate> {
    let Some((keeper, folders, fingerprint, unread, starred)) = conn
        .prepare_cached(
            "SELECT m.message_id, m.folders, m.body_fingerprint, m.unread, m.starred
         FROM message_aliases a JOIN messages m
          ON m.account_id = a.account_id AND m.message_id = a.canonical_message_id
         WHERE a.account_id = ?1 AND a.message_id = ?2 AND a.header_chain_checked = 0
           AND m.body_fingerprint != '' AND m.labels = '' AND m.archived = 0
           AND m.snooze_until IS NULL
           AND NOT EXISTS (SELECT 1 FROM pending_list_echoes p
                           WHERE p.account_id = a.account_id AND p.keeper_id = m.message_id)
           AND NOT EXISTS (SELECT 1 FROM message_aliases other
                           WHERE other.account_id = a.account_id
                             AND other.canonical_message_id = m.message_id
                             AND other.message_id != a.message_id)",
        )?
        .query_row(params![account.as_str(), alias], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, bool>(3)?,
                row.get::<_, bool>(4)?,
            ))
        })
        .optional()?
    else {
        return Ok(Candidate::Skipped);
    };
    let mut copies = original_copies(conn, account, &keeper, alias)?;
    if copies.len() > COPIES_PER_PAIR as usize {
        return Ok(Candidate::Skipped);
    }
    let physical: Vec<_> = copies
        .iter()
        .filter(|copy| !copy.view)
        .map(|copy| copy.folder.clone())
        .collect();
    let [first, second] = physical.as_slice() else {
        return Ok(Candidate::Skipped);
    };
    let current: HashSet<_> = super::split_field(&folders).into_iter().collect();
    if current != HashSet::from([first.clone(), second.clone()]) {
        return Ok(Candidate::Skipped);
    }
    let roles = super::listed_folder_roles(conn, account)?
        .unwrap_or_else(|| FolderRoles::from_names(&physical));
    if roles.is(FolderRole::Sent, first) == roles.is(FolderRole::Sent, second) {
        return Ok(Candidate::Skipped);
    }
    match protected(conn, account, &keeper, alias)? {
        Protection::Clear => {}
        Protection::Active => return Ok(Candidate::Skipped),
        Protection::UndoIndexMissing => return Ok(Candidate::UndoIndexMissing),
    }
    // The independently fetched physical sources are first, with Sent
    // before the list delivery. Virtual copies have no folder ownership.
    copies.sort_by_key(|copy| {
        (
            copy.view,
            !roles.is(FolderRole::Sent, &copy.folder),
            copy.remote.0.clone(),
        )
    });
    Ok(Candidate::Ready(Pair {
        keeper,
        alias: alias.to_owned(),
        copies,
        fingerprint,
        unread,
        starred,
    }))
}

fn original_copies(
    conn: &Connection,
    account: &AccountId,
    keeper: &str,
    alias: &str,
) -> Result<Vec<ServerCopy>> {
    let mut stmt = conn.prepare_cached(
        "SELECT c.mailbox, c.uidvalidity, c.uid, c.folder, c.source_message_id, c.seen, c.flagged,
                v.mailbox IS NOT NULL
         FROM message_copies c INDEXED BY idx_message_copies_row LEFT JOIN mailbox_views v
           ON v.account_id = c.account_id AND v.mailbox = c.mailbox
         WHERE c.account_id = ?1 AND c.message_id IN (?2, ?3) LIMIT ?4",
    )?;
    Ok(stmt
        .query_map(
            params![account.as_str(), keeper, alias, COPIES_PER_PAIR + 1],
            |row| {
                let (mailbox, validity, uid) = (
                    row.get::<_, String>(0)?,
                    row.get::<_, u32>(1)?,
                    row.get::<_, u32>(2)?,
                );
                Ok(ServerCopy {
                    remote: RemoteId(format!("imap:{validity}:{uid}:{mailbox}")),
                    folder: row.get(3)?,
                    source: row.get(4)?,
                    seen: row.get(5)?,
                    flagged: row.get(6)?,
                    view: row.get(7)?,
                })
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

enum Protection {
    Clear,
    Active,
    UndoIndexMissing,
}

fn protected(
    conn: &Connection,
    account: &AccountId,
    keeper: &str,
    alias: &str,
) -> Result<Protection> {
    for sql in [
        "SELECT 1 FROM local_folder_tombstones WHERE account_id = ?1 AND message_id IN (?2, ?3)",
        "SELECT 1 FROM local_flag_intents WHERE account_id = ?1 AND message_id IN (?2, ?3)",
        "SELECT 1 FROM copy_orphans WHERE account_id = ?1 AND message_id IN (?2, ?3)",
        "SELECT 1 FROM server_outbox WHERE account_id = ?1 AND message_id IN (?2, ?3)
             AND state IN ('pending', 'held')",
        "SELECT 1 FROM agent_action_messages s JOIN agent_actions a ON a.id = s.action_id
             WHERE a.account_id = ?1 AND s.message_id IN (?2, ?3) AND a.undone = 0",
    ] {
        if conn
            .prepare_cached(sql)?
            .exists(params![account.as_str(), keeper, alias])?
        {
            return Ok(Protection::Active);
        }
    }
    for (table, index) in UNDO_INDEXES {
        if !super::copies::table_exists(conn, table)? {
            continue;
        }
        // An action can create its first table while a scan is in flight.
        // Revalidate on a later pass after that table has its index.
        if !has_undo_index(conn, index)? {
            return Ok(Protection::UndoIndexMissing);
        }
        if conn.prepare_cached(&format!(
                "SELECT 1 FROM {table} s INDEXED BY {index} JOIN local_actions a ON a.id = s.action_id
                 WHERE s.message_id IN (?2, ?3) AND a.account_id = ?1 AND a.undone = 0",
            ))?.exists(params![account.as_str(), keeper, alias])?
        {
            return Ok(Protection::Active);
        }
    }
    Ok(Protection::Clear)
}

fn has_undo_index(conn: &Connection, index: &str) -> Result<bool> {
    Ok(conn
        .prepare_cached("SELECT 1 FROM sqlite_schema WHERE type = 'index' AND name = ?1")?
        .exists([index])?)
}

struct Verified {
    message: Message,
    parts: bodies::StoredParts,
}

struct Originals {
    sent: Verified,
    list: Verified,
    copy_ids: Vec<String>,
}

fn fetch_pair(
    pair: &Pair,
    backend: &dyn MailBackend,
    stop: &dyn Fn() -> bool,
) -> Result<Option<Vec<Vec<u8>>>> {
    let wanted: Vec<_> = pair.copies.iter().map(|copy| copy.remote.clone()).collect();
    let mut answers: HashMap<_, _> = backend
        .fetch_bodies(&wanted)?
        .into_iter()
        .map(|answer| (answer.remote_id, answer.raw))
        .collect();
    if answers.is_empty() {
        return Ok(None);
    }
    for remote in &wanted {
        if !answers.contains_key(remote) && !stop() {
            // A source may consume the reply's whole byte budget.
            answers.extend(
                backend
                    .fetch_bodies(std::slice::from_ref(remote))?
                    .into_iter()
                    .map(|answer| (answer.remote_id, answer.raw)),
            );
        }
    }
    Ok(wanted
        .iter()
        .map(|remote| answers.remove(remote).flatten())
        .collect())
}

fn verify(
    account: &AccountId,
    pair: &Pair,
    raw: Vec<Vec<u8>>,
    backend: &dyn MailBackend,
) -> Option<Originals> {
    let mut copy_ids = Vec::new();
    let mut sources = Vec::new();
    for (copy, raw) in pair.copies.iter().zip(raw) {
        let id = crate::imap::rfc822::draft_message_id(&raw)?;
        if (id != pair.keeper && id != pair.alias)
            || copy.source.as_ref().is_some_and(|recorded| *recorded != id)
        {
            return None;
        }
        if !copy.view {
            let mut message = crate::imap::rfc822::verified_echo_copy(
                account,
                &copy.remote,
                &id,
                &raw,
                backend.kind() == crate::BackendKind::Bridge,
                backend.trust_verified_sender_header(),
            )?;
            if message.folders.as_slice() != [copy.folder.as_str()] {
                return None;
            }
            message.unread = copy.seen.map_or(pair.unread, |seen| !seen);
            message.starred = copy.flagged.unwrap_or(pair.starred);
            let parts = bodies::StoredParts::new(&message.parts.take()?);
            sources.push(Verified { message, parts });
        }
        copy_ids.push(id);
    }
    let [sent, list]: [Verified; 2] = sources.try_into().ok()?;
    (sent.message.headers.message_id != list.message.headers.message_id
        && looks_like_pair(&sent.message, &list.message, &pair.fingerprint))
    .then_some(Originals {
        sent,
        list,
        copy_ids,
    })
}

fn looks_like_pair(sent: &Message, list: &Message, fingerprint: &str) -> bool {
    let latest = crate::latest_mail_date();
    // A shared prefix needs List-Id on the delivery. A prefix unique to
    // the delivery still identifies an older list that omitted List-Id.
    !super::list_is_set(&sent.list_id)
        && (super::list_is_set(&list.list_id)
            || (super::subject_has_list_prefix(&list.headers.subject)
                && !super::subject_has_list_prefix(&sent.headers.subject)))
        && super::same_sender(&sent.headers.from.email, &list.headers.from.email)
        && super::subject_key(&sent.headers.subject) == super::subject_key(&list.headers.subject)
        && super::message_fingerprint(sent) == fingerprint
        && super::message_fingerprint(list) == fingerprint
        && (1..=latest).contains(&sent.headers.date_unix)
        && (1..=latest).contains(&list.headers.date_unix)
        && sent.headers.date_unix.abs_diff(list.headers.date_unix)
            <= super::LIST_ECHO_WINDOW_SECS as u64
}

pub(super) fn parents_may_be_copies(
    conn: &Connection,
    account: &AccountId,
    left: Option<&str>,
    right: Option<&str>,
) -> Result<bool> {
    let (Some(left), Some(right)) = (left, right) else {
        return Ok(false);
    };
    if left == right {
        return Ok(false);
    }
    let mut by_id = conn.prepare_cached(
        "SELECT body_fingerprint, from_email FROM messages
         WHERE account_id = ?1 AND message_id = ?2 AND body_fingerprint != ''",
    )?;
    let mut body_and_sender = |id: &str| -> Result<Option<(String, String)>> {
        let Some(canonical) = super::canonical_id_on(conn, account, &MessageId::new(id))? else {
            return Ok(None);
        };
        Ok(by_id
            .query_row(params![account.as_str(), canonical], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?)
    };
    let (Some((left_body, left_sender)), Some((right_body, right_sender))) =
        (body_and_sender(left)?, body_and_sender(right)?)
    else {
        return Ok(false);
    };
    // #61 can leave a parent under separate direct and list IDs. Matching
    // senders and bodies leave their identity ambiguous for a historical split.
    Ok(left_body == right_body && super::same_sender(&left_sender, &right_sender))
}

fn stage_pair(
    conn: &Connection,
    account: &AccountId,
    pair: &Pair,
    originals: &Originals,
) -> Result<bool> {
    let sent = &originals.sent.message;
    let list = &originals.list.message;
    let dependencies = list_echoes::matching_originals(conn, sent, list)?;
    if dependencies.as_ref().is_some_and(HashSet::is_empty)
        || (dependencies.is_none()
            && parents_may_be_copies(
                conn,
                account,
                sent.headers.parent_ids().next().map(MessageId::as_str),
                list.headers.parent_ids().next().map(MessageId::as_str),
            )?)
    {
        return Ok(false);
    }
    list_echoes::save_pending(
        conn,
        account,
        &pair.alias,
        &pair.keeper,
        sent.headers.message_id.as_str(),
        &dependencies.unwrap_or_default(),
        true,
    )?;
    for verified in [&originals.sent, &originals.list] {
        list_echoes::save_verified_source(conn, &verified.message, &verified.parts)?;
    }
    for (server_copy, original) in pair.copies.iter().zip(&originals.copy_ids) {
        let Some(copy) = crate::imap::parse_remote_id(&server_copy.remote.0) else {
            return Err(crate::Error::Backend("invalid historical echo copy".into()));
        };
        // Both verified sources enter the provisional join under the keeper.
        // This also lets the split reassign an older alias-keyed UID.
        conn.prepare_cached(
            "UPDATE message_copies SET source_message_id = ?5, message_id = ?6
             WHERE account_id = ?1 AND mailbox = ?2 AND uidvalidity = ?3 AND uid = ?4",
        )?
        .execute(params![
            account.as_str(),
            copy.mailbox,
            copy.uidvalidity,
            copy.uid,
            original,
            pair.keeper
        ])?;
    }
    conn.prepare_cached(
        "INSERT OR IGNORE INTO thread_dirty_ids (account_id, message_id) VALUES (?1, ?2)",
    )?
    .execute(params![account.as_str(), pair.keeper])?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::path::Path;

    use super::*;
    use crate::Error;
    use crate::account::{Account, BackendKind};
    use crate::backend::{FetchedBody, MailboxDelta, SyncCursor};
    use crate::send::{Draft, PendingSend, SentMessage, UserSendConfirmation};

    struct Source {
        copies: HashMap<RemoteId, Vec<u8>>,
        requests: Cell<usize>,
        interrupt: Cell<bool>,
        capped: Cell<bool>,
    }

    impl MailBackend for Source {
        fn kind(&self) -> BackendKind {
            BackendKind::Imap
        }

        fn fetch_changes(&self, _: Option<&SyncCursor>) -> Result<MailboxDelta> {
            Ok(MailboxDelta::default())
        }

        fn fetch_bodies(&self, wanted: &[RemoteId]) -> Result<Vec<FetchedBody>> {
            self.requests.set(self.requests.get() + 1);
            if self.interrupt.replace(false) {
                return Err(Error::Backend("fixture fetch interrupted".into()));
            }
            let count = if self.capped.replace(false) {
                1
            } else {
                wanted.len()
            };
            Ok(wanted
                .iter()
                .take(count)
                .map(|remote| FetchedBody {
                    remote_id: remote.clone(),
                    raw: self.copies.get(remote).cloned(),
                })
                .collect())
        }

        fn submit_draft(&self, _: Draft) -> Result<PendingSend> {
            unreachable!()
        }

        fn confirm_send(&self, _: PendingSend, _: UserSendConfirmation) -> Result<SentMessage> {
            unreachable!()
        }
    }

    fn raw(id: &str, parent: &str, subject: &str, list: bool, copy: &str) -> Vec<u8> {
        let list = if list {
            "List-Id: <review.list.example>\r\n"
        } else {
            ""
        };
        format!(
            "From: Reviewer <reviewer@example.test>\r\nTo: team@example.test\r\n\
             Date: Tue, 14 Nov 2023 22:13:20 +0000\r\n\
             Message-ID: <{id}>\r\nIn-Reply-To: <{parent}>\r\nReferences: <{parent}>\r\n\
             Subject: {subject}\r\n{list}MIME-Version: 1.0\r\n\
             Content-Type: multipart/mixed; boundary=outer\r\n\r\n\
             --outer\r\nContent-Type: multipart/alternative; boundary=body\r\n\r\n\
             --body\r\nContent-Type: text/plain\r\n\r\nLooks right to me, merging this afternoon.\r\n\
             --body\r\nContent-Type: text/html\r\n\r\n<p>{copy} wording</p>\r\n--body--\r\n\
             --outer\r\nContent-Type: application/octet-stream\r\n\
             Content-Disposition: attachment; filename={copy}.txt\r\n\r\n\
             {copy}\r\n--outer--\r\n",
        ).into_bytes()
    }

    fn parent(account: &AccountId, id: &str, uid: u32) -> Message {
        crate::imap::to_message(
            account,
            "INBOX",
            "INBOX",
            1,
            uid,
            &[],
            format!(
                "From: a@example.test\r\nDate: Tue, 14 Nov 2023 22:12:00 +0000\r\n\
                 Subject: Patch\r\nMessage-ID: <{id}>\r\n\r\nOriginal {id}",
            )
            .as_bytes(),
        )
    }

    fn make_snapshot(path: &Path, parent_known: bool) -> (Account, Source) {
        make_snapshot_with_sent_subject(path, parent_known, "Re: Patch")
    }

    fn make_snapshot_with_sent_subject(
        path: &Path,
        parent_known: bool,
        sent_subject: &str,
    ) -> (Account, Source) {
        let account = Account {
            id: AccountId("legacy".into()),
            display_name: "Reviewer".into(),
            email: "reviewer@example.test".into(),
            backend_kind: BackendKind::Imap,
        };
        let old = path.with_extension("original.sqlite");
        let store = Store::open(&old).unwrap();
        store.upsert_account(&account).unwrap();
        let sent_raw = raw("sent@x", "patch@x", sent_subject, false, "sent");
        let list_raw = raw("echo@x", "patch-list@x", "[list] Re: Patch", true, "list");
        let sent = crate::imap::to_message(&account.id, "Sent", "Sent", 1, 2, &[], &sent_raw);
        let echo = crate::imap::to_message(&account.id, "INBOX", "INBOX", 1, 3, &[], &list_raw);
        store
            .apply_delta(
                &account.id,
                &MailboxDelta {
                    messages: vec![
                        parent(&account.id, "patch@x", 1),
                        sent.clone(),
                        echo.clone(),
                    ],
                    ..MailboxDelta::default()
                },
            )
            .unwrap();
        assert_eq!(alias(&store, &account.id).as_deref(), Some("sent@x"));
        store
            .conn
            .execute_batch(
                "DELETE FROM pending_list_echoes;
             UPDATE message_copies SET source_message_id = NULL;",
            )
            .unwrap();
        if parent_known {
            store
                .upsert_message(&parent(&account.id, "patch-list@x", 4))
                .unwrap();
        }
        store
            .conn
            .execute_batch(
                "DROP TRIGGER legacy_echo_deferred_alias_inserted;
             ALTER TABLE message_aliases DROP COLUMN header_chain_checked;
             DROP TABLE legacy_list_echo_scan;",
            )
            .unwrap();
        drop(store);
        std::fs::copy(old, path).unwrap();
        (
            account,
            Source {
                copies: [(sent.remote_id, sent_raw), (echo.remote_id, list_raw)].into(),
                requests: Cell::new(0),
                interrupt: Cell::new(false),
                capped: Cell::new(false),
            },
        )
    }

    fn alias(store: &Store, account: &AccountId) -> Option<String> {
        store
            .conn
            .query_row(
                "SELECT canonical_message_id FROM message_aliases
             WHERE account_id = ?1 AND message_id = 'echo@x'",
                [account.as_str()],
                |row| row.get(0),
            )
            .optional()
            .unwrap()
    }

    fn assert_originals(store: &Store, account: &AccountId) {
        assert_eq!(alias(store, account), None);
        for (id, parent, folder, remote, copy) in [
            ("sent@x", "patch@x", "Sent", "imap:1:2:Sent", "sent"),
            ("echo@x", "patch-list@x", "INBOX", "imap:1:3:INBOX", "list"),
        ] {
            let id = MessageId::new(id);
            let message = store.message(account, &id).unwrap().unwrap();
            assert_eq!(message.headers.in_reply_to, Some(MessageId::new(parent)));
            let date_from_arrival: Option<bool> = store
                .conn
                .query_row(
                    "SELECT date_from_arrival FROM messages WHERE account_id = ?1 AND message_id = ?2",
                    params![account.as_str(), id.as_str()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(date_from_arrival, Some(false));
            assert_eq!(message.folders, [folder]);
            assert_eq!(message.remote_id.0, remote);
            assert_eq!(message.attachment_names, [format!("{copy}.txt")]);
            let parts = store.message_body(account, &id).unwrap().unwrap();
            assert!(parts.html.unwrap().contains(&format!("{copy} wording")));
            let uid = crate::imap::parse_remote_id(remote).unwrap();
            assert_eq!(
                super::super::copies::row_of(&store.conn, account, &uid)
                    .unwrap()
                    .as_deref(),
                Some(id.as_str()),
            );
        }
    }

    #[test]
    fn legacy_echoes_recover_when_both_original_subjects_have_the_list_prefix() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("snapshot.sqlite");
        let (account, source) = make_snapshot_with_sent_subject(&path, true, "[list] Re: Patch");
        let store = Store::open(&path).unwrap();
        assert!(
            crate::sync::sync_once(&account, &source, &store)
                .unwrap()
                .changed
        );
        assert_originals(&store, &account.id);
    }

    #[test]
    fn legacy_echoes_recover_an_unambiguous_prefix_only_delivery() {
        for (sent_subject, should_recover) in [("Re: Patch", true), ("[list] Re: Patch", false)] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("snapshot.sqlite");
            let (account, mut source) = make_snapshot_with_sent_subject(&path, true, sent_subject);
            source.copies.insert(
                RemoteId("imap:1:3:INBOX".into()),
                raw("echo@x", "patch-list@x", "[list] Re: Patch", false, "list"),
            );
            let store = Store::open(&path).unwrap();
            let report = crate::sync::sync_once(&account, &source, &store).unwrap();
            assert_eq!(report.changed, should_recover);
            if should_recover {
                assert_originals(&store, &account.id);
            } else {
                assert_eq!(alias(&store, &account.id).as_deref(), Some("sent@x"));
            }
        }
    }

    #[test]
    fn legacy_echoes_retry_when_undo_tables_appear_after_the_scan_page_starts() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("snapshot.sqlite");
        let (account, source) = make_snapshot(&path, true);
        let store = Store::open(&path).unwrap();
        assert!(!super::super::copies::table_exists(&store.conn, "local_action_messages").unwrap());
        CREATE_UNDO_TABLES_DURING_SCAN.set(true);
        assert!(
            !store
                .repair_legacy_list_echoes(&account.id, &source, &|| false)
                .unwrap()
        );
        assert_eq!(source.requests.get(), 0);
        let cursor = Cursor::read(&store.conn, &account.id).unwrap();
        assert!(!cursor.complete);
        assert!(cursor.after.is_empty());
        assert!(
            store
                .repair_legacy_list_echoes(&account.id, &source, &|| false)
                .unwrap()
        );
        assert_originals(&store, &account.id);
    }

    #[test]
    fn legacy_echoes_revisit_a_pair_after_temporary_protection_clears() {
        for outbox in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("snapshot.sqlite");
            let (account, source) = make_snapshot(&path, true);
            let store = Store::open(&path).unwrap();
            if outbox {
                store
                    .conn
                    .execute(
                        "INSERT INTO server_outbox (account_id, kind, state, message_id,
                        source_folder, target_folder, created_unix)
                     VALUES (?1, 'move', 'held', 'sent@x', 'INBOX', 'Archive', 1)",
                        [account.id.as_str()],
                    )
                    .unwrap();
            } else {
                crate::actions::ensure_action_schema(&store.conn).unwrap();
                store
                    .conn
                    .execute(
                        "INSERT INTO local_actions (account_id, kind, summary, created_unix)
                     VALUES (?1, 'read', 'Read', 1)",
                        [account.id.as_str()],
                    )
                    .unwrap();
                store
                    .conn
                    .execute(
                        "INSERT INTO local_action_flags (action_id, message_id, unread, starred)
                     VALUES (?1, 'sent@x', 1, 0)",
                        [store.conn.last_insert_rowid()],
                    )
                    .unwrap();
            }
            for _ in 0..2 {
                assert!(
                    !crate::sync::sync_once(&account, &source, &store)
                        .unwrap()
                        .changed
                );
            }
            let cursor = Cursor::read(&store.conn, &account.id).unwrap();
            assert!(cursor.complete);
            assert_eq!(cursor.after, "echo@x");
            assert_eq!(source.requests.get(), 0);
            assert!(store.conn.query_row(
                "SELECT ready = 0 FROM legacy_list_echo_deferred WHERE account_id = ?1 AND alias_id = 'echo@x'",
                [account.id.as_str()], |row| row.get::<_, bool>(0),
            ).unwrap());
            if outbox {
                store
                    .conn
                    .execute("UPDATE server_outbox SET state = 'done'", [])
                    .unwrap();
            } else {
                store
                    .conn
                    .execute("DELETE FROM local_action_flags", [])
                    .unwrap();
            }
            assert!(
                crate::sync::sync_once(&account, &source, &store)
                    .unwrap()
                    .changed
            );
            assert_originals(&store, &account.id);
            assert_eq!(source.requests.get(), 1);
        }
    }

    #[test]
    fn legacy_echoes_recheck_an_unchecked_alias_reinserted_by_undo() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("snapshot.sqlite");
        let (account, source) = make_snapshot(&path, true);
        let store = Store::open(&path).unwrap();
        let account_id = &account.id;
        store.conn.execute(
            "UPDATE messages SET folders = 'Trash' WHERE account_id = ?1 AND message_id = 'sent@x'",
            [account_id.as_str()],
        ).unwrap();
        for _ in 0..2 {
            assert!(
                !crate::sync::sync_once(&account, &source, &store)
                    .unwrap()
                    .changed
            );
        }
        let cursor = Cursor::read(&store.conn, account_id).unwrap();
        assert!(cursor.complete);
        assert_eq!(cursor.after, "echo@x");
        assert_eq!(source.requests.get(), 0);
        let thread = store
            .thread_for_message(account_id, &MessageId::new("sent@x"))
            .unwrap()
            .unwrap();
        store.delete_thread(account_id, &thread, "Trash").unwrap();
        assert_eq!(alias(&store, account_id), None);
        store.undo(account_id).unwrap();
        assert_eq!(alias(&store, account_id).as_deref(), Some("sent@x"));

        // The next listing restores the two physical copies after local undo.
        store.conn.execute_batch(
            "UPDATE messages SET folders = 'Sent' || char(30) || 'INBOX' WHERE message_id = 'sent@x';
             DELETE FROM message_copies WHERE message_id = 'sent@x';
             INSERT INTO message_copies (account_id, mailbox, uidvalidity, uid, message_id, folder)
             VALUES ('legacy', 'Sent', 1, 2, 'sent@x', 'Sent'), ('legacy', 'INBOX', 1, 3, 'sent@x', 'INBOX');",
        ).unwrap();
        assert!(
            crate::sync::sync_once(&account, &source, &store)
                .unwrap()
                .changed
        );
        assert_originals(&store, account_id);
    }

    #[test]
    fn legacy_echoes_retry_a_rejected_pair_when_the_real_delivery_replaces_a_copy() {
        for deferred in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("snapshot.sqlite");
            let (account, mut source) = make_snapshot(&path, true);
            let store = Store::open(&path).unwrap();
            let current = RemoteId("imap:1:3:INBOX".into());
            let replacement = RemoteId("imap:1:33:INBOX".into());
            let sent = source.copies[&RemoteId("imap:1:2:Sent".into())].clone();
            let echo = source.copies.insert(current, sent).unwrap();
            if deferred {
                store.conn.execute(
                    "UPDATE messages SET archived = 1 WHERE account_id = ?1 AND message_id = 'sent@x'",
                    [account.id.as_str()],
                ).unwrap();
                for _ in 0..2 {
                    assert!(
                        !crate::sync::sync_once(&account, &source, &store)
                            .unwrap()
                            .changed
                    );
                }
                store.conn.execute(
                    "UPDATE messages SET archived = 0 WHERE account_id = ?1 AND message_id = 'sent@x'",
                    [account.id.as_str()],
                ).unwrap();
            }
            for _ in 0..3 {
                assert!(
                    !crate::sync::sync_once(&account, &source, &store)
                        .unwrap()
                        .changed
                );
            }
            assert!(Cursor::read(&store.conn, &account.id).unwrap().complete);
            assert_eq!(source.requests.get(), 1);
            assert_eq!(alias(&store, &account.id).as_deref(), Some("sent@x"));
            source.copies.insert(replacement.clone(), echo);
            store.conn.execute(
                "UPDATE message_copies SET uid = 33 WHERE account_id = ?1 AND mailbox = 'INBOX' AND uid = 3",
                [account.id.as_str()],
            ).unwrap();
            assert!(
                crate::sync::sync_once(&account, &source, &store)
                    .unwrap()
                    .changed
            );
            assert_eq!(source.requests.get(), 2);
            assert_eq!(alias(&store, &account.id), None);
            assert_eq!(
                super::super::copies::fetched_source(&store.conn, &account.id, &replacement)
                    .unwrap(),
                Some(("echo@x".into(), "echo@x".into()))
            );
        }
    }

    #[test]
    fn legacy_echoes_retry_when_listing_assigns_a_sent_role() {
        use crate::folders::{RoleFolder, RoleSource};

        // Derive the stored key through the ordinary IMAP message parser.
        // Try each name on the keeper before testing alias-keyed copies.
        for owner in ["sent@x", "echo@x"] {
            for mailbox in ["[Gmail]/Sent Mail", r#"Envoy&AOk-s \ "Copies""#] {
                let temp = tempfile::tempdir().unwrap();
                let path = temp.path().join("snapshot.sqlite");
                let (account, mut source) = make_snapshot(&path, true);
                let store = Store::open(&path).unwrap();
                let role = |raw: &str| {
                    FolderRoles::new(vec![RoleFolder {
                        role: FolderRole::Sent,
                        name: crate::imap::folder_name(raw),
                        raw: raw.into(),
                        source: RoleSource::Server,
                    }])
                };
                let list_sent = |raw| {
                    store
                        .apply_delta(
                            &account.id,
                            &MailboxDelta {
                                roles: Some(role(raw)),
                                ..Default::default()
                            },
                        )
                        .unwrap()
                };
                list_sent("Outgoing");
                let raw = source
                    .copies
                    .remove(&RemoteId("imap:1:2:Sent".into()))
                    .unwrap();
                let folder = crate::imap::folder_name(mailbox);
                let message =
                    crate::imap::to_message(&account.id, mailbox, &folder, 1, 2, &[], &raw);
                let remote = message.remote_id;
                let copy = crate::imap::parse_remote_id(&remote.0).unwrap();
                source.copies.insert(remote.clone(), raw);
                store
                    .conn
                    .execute(
                        "UPDATE message_copies SET mailbox = ?2, folder = ?3, message_id = ?4
                     WHERE account_id = ?1 AND mailbox = 'Sent'",
                        params![account.id.as_str(), copy.mailbox, folder, owner],
                    )
                    .unwrap();
                store
                    .conn
                    .execute(
                        "UPDATE messages SET folders = replace(folders, 'Sent', ?2)
                     WHERE account_id = ?1 AND message_id = 'sent@x'",
                        params![account.id.as_str(), folder],
                    )
                    .unwrap();
                for _ in 0..2 {
                    assert!(
                        !crate::sync::sync_once(&account, &source, &store)
                            .unwrap()
                            .changed
                    );
                }
                assert!(Cursor::read(&store.conn, &account.id).unwrap().complete);
                assert_eq!(source.requests.get(), 0);
                assert_eq!(alias(&store, &account.id).as_deref(), Some("sent@x"));
                list_sent(mailbox);
                assert!(
                    crate::sync::sync_once(&account, &source, &store)
                        .unwrap()
                        .changed,
                    "Sent mailbox {mailbox:?}, copy keyed by {owner}"
                );
                assert_eq!(source.requests.get(), 1);
                assert_eq!(alias(&store, &account.id), None);
                assert_eq!(
                    super::super::copies::row_of(&store.conn, &account.id, &copy)
                        .unwrap()
                        .as_deref(),
                    Some("sent@x")
                );
            }
        }
    }

    #[test]
    fn legacy_echoes_drain_blocked_aliases_in_bounded_pages() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("snapshot.sqlite");
        let (account, source) = make_snapshot(&path, true);
        let store = Store::open(&path).unwrap();
        for i in 0..ALIASES_PER_PASS + 8 {
            store
                .conn
                .execute(
                    "INSERT INTO message_aliases (account_id, message_id, canonical_message_id)
                 VALUES (?1, ?2, 'patch@x')",
                    params![account.id.as_str(), format!("blocked-{i:03}@x")],
                )
                .unwrap();
        }
        store
            .conn
            .execute(
                "UPDATE messages SET archived = 1 WHERE account_id = ?1 AND message_id = 'sent@x'",
                [account.id.as_str()],
            )
            .unwrap();
        for _ in 0..2 {
            assert!(
                !crate::sync::sync_once(&account, &source, &store)
                    .unwrap()
                    .changed
            );
        }
        assert!(Cursor::read(&store.conn, &account.id).unwrap().complete);
        store
            .conn
            .execute(
                "UPDATE messages SET archived = 0 WHERE account_id = ?1 AND message_id = 'sent@x'",
                [account.id.as_str()],
            )
            .unwrap();
        let ready = || {
            store.conn.query_row(
                "SELECT count(*) FROM legacy_list_echo_deferred WHERE account_id = ?1 AND ready = 1",
                [account.id.as_str()],
                    |row| row.get::<_, i64>(0),
            ).unwrap()
        };
        assert_eq!(ready(), ALIASES_PER_PASS as i64 + 9);
        assert!(
            !crate::sync::sync_once(&account, &source, &store)
                .unwrap()
                .changed
        );
        assert_eq!(ready(), 9);
        assert_eq!(source.requests.get(), 0);
        assert!(
            crate::sync::sync_once(&account, &source, &store)
                .unwrap()
                .changed
        );
        assert_eq!(ready(), 0);
        assert_eq!(source.requests.get(), 1);
        assert_originals(&store, &account.id);
    }

    #[test]
    fn legacy_echoes_recover_originals_from_a_disk_snapshot_after_interruption() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("snapshot.sqlite");
        let (account, source) = make_snapshot(&path, true);
        let store = Store::open(&path).unwrap();
        assert_eq!(alias(&store, &account.id).as_deref(), Some("sent@x"));
        source.interrupt.set(true);
        assert!(
            !crate::sync::sync_once(&account, &source, &store)
                .unwrap()
                .changed
        );
        assert_eq!(alias(&store, &account.id).as_deref(), Some("sent@x"));
        drop(store);

        let store = Store::open(&path).unwrap();
        source.capped.set(true);
        assert!(
            crate::sync::sync_once(&account, &source, &store)
                .unwrap()
                .changed
        );
        assert_originals(&store, &account.id);
        let requests = source.requests.get();
        assert_eq!(requests, 3);
        for _ in 0..2 {
            assert!(
                !crate::sync::sync_once(&account, &source, &store)
                    .unwrap()
                    .changed
            );
        }
        assert_eq!(source.requests.get(), requests);
    }

    #[test]
    fn legacy_echoes_keep_the_join_if_a_fetched_uid_names_a_different_message() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("snapshot.sqlite");
        let (account, mut source) = make_snapshot(&path, true);
        source.copies.insert(
            RemoteId("imap:1:3:INBOX".into()),
            raw(
                "another@x",
                "patch-list@x",
                "[list] Re: Patch",
                true,
                "list",
            ),
        );
        let store = Store::open(&path).unwrap();
        assert!(
            !crate::sync::sync_once(&account, &source, &store)
                .unwrap()
                .changed
        );
        assert_eq!(source.requests.get(), 1);
        assert_eq!(alias(&store, &account.id).as_deref(), Some("sent@x"));
    }

    #[test]
    fn legacy_echoes_keep_verified_sources_until_the_missing_parent_arrives() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("snapshot.sqlite");
        let (account, source) = make_snapshot(&path, false);
        let store = Store::open(&path).unwrap();
        assert!(
            !crate::sync::sync_once(&account, &source, &store)
                .unwrap()
                .changed
        );
        assert_eq!(alias(&store, &account.id).as_deref(), Some("sent@x"));
        assert!(list_echoes::has_source(&store.conn, &account.id, "echo@x").unwrap());
        drop(store);
        let store = Store::open(&path).unwrap();
        store
            .upsert_message(&parent(&account.id, "patch-list@x", 4))
            .unwrap();
        assert_originals(&store, &account.id);
    }

    #[test]
    fn legacy_echoes_verify_the_source_of_a_virtual_copy_before_reassigning_it() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("snapshot.sqlite");
        let (account, mut source) = make_snapshot(&path, true);
        let remote = RemoteId("imap:1:5:All Mail".into());
        let store = Store::open(&path).unwrap();
        store
            .conn
            .execute_batch(
                "INSERT INTO mailbox_views (account_id, mailbox, folder, kind)
               VALUES ('legacy', 'All Mail', 'All Mail', 'all');
             INSERT INTO message_copies (account_id, mailbox, uidvalidity, uid, message_id, folder)
               VALUES ('legacy', 'All Mail', 1, 5, 'sent@x', 'All Mail');",
            )
            .unwrap();
        // The virtual UID can be temporarily unavailable even when both
        // physical sources were fetched successfully.
        assert!(
            !crate::sync::sync_once(&account, &source, &store)
                .unwrap()
                .changed
        );
        let cursor = Cursor::read(&store.conn, &account.id).unwrap();
        assert_eq!(cursor.retry.as_deref(), Some("echo@x"));
        source.copies.insert(
            remote.clone(),
            source.copies[&RemoteId("imap:1:3:INBOX".into())].clone(),
        );
        assert!(
            crate::sync::sync_once(&account, &source, &store)
                .unwrap()
                .changed
        );
        assert_originals(&store, &account.id);
        let copy = crate::imap::parse_remote_id(&remote.0).unwrap();
        assert_eq!(
            super::super::copies::row_of(&store.conn, &account.id, &copy)
                .unwrap()
                .as_deref(),
            Some("echo@x")
        );
    }

    #[test]
    fn legacy_echoes_leave_a_join_when_its_two_direct_parents_may_be_copies() {
        for (parent_arrives_later, references_only) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("snapshot.sqlite");
            let (account, mut source) = make_snapshot(&path, false);
            if references_only {
                let raw = source
                    .copies
                    .get_mut(&RemoteId("imap:1:3:INBOX".into()))
                    .unwrap();
                *raw = std::str::from_utf8(raw)
                    .unwrap()
                    .replace("In-Reply-To: <patch-list@x>\r\n", "")
                    .into_bytes();
            }
            let store = Store::open(&path).unwrap();
            let direct = parent(&account.id, "patch@x", 1);
            let mut listed = parent(&account.id, "patch-list@x", 4);
            listed.body_text = direct.body_text;
            listed.headers.subject = "[list] Patch".into();
            listed.list_id = Some("review.list.example".into());
            // A moderated parent can be delivered outside the echo window.
            listed.headers.date_unix += 7 * 60 * 60;
            if !parent_arrives_later {
                store.upsert_message(&listed).unwrap();
            }
            assert!(
                !crate::sync::sync_once(&account, &source, &store)
                    .unwrap()
                    .changed
            );
            if parent_arrives_later {
                assert!(list_echoes::has_source(&store.conn, &account.id, "echo@x").unwrap());
                store.upsert_message(&listed).unwrap();
            }
            assert_eq!(alias(&store, &account.id).as_deref(), Some("sent@x"));
            assert!(!list_echoes::has_source(&store.conn, &account.id, "echo@x").unwrap());
            assert_eq!(
                store
                    .message(&account.id, &listed.headers.message_id)
                    .unwrap()
                    .unwrap()
                    .headers
                    .message_id,
                listed.headers.message_id,
            );
        }
    }

    #[test]
    fn legacy_echoes_recheck_when_the_late_parent_arrives_as_an_alias() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("snapshot.sqlite");
        let (account, source) = make_snapshot(&path, false);
        let store = Store::open(&path).unwrap();
        assert!(
            !crate::sync::sync_once(&account, &source, &store)
                .unwrap()
                .changed
        );
        assert!(list_echoes::has_source(&store.conn, &account.id, "echo@x").unwrap());
        let direct = parent(&account.id, "patch@x", 1);
        let mut listed = parent(&account.id, "patch-list@x", 4);
        listed.body_text = direct.body_text;
        listed.headers.subject = "[list] Patch".into();
        listed.list_id = Some("review.list.example".into());
        store.upsert_message(&listed).unwrap();
        assert_eq!(
            store
                .message(&account.id, &listed.headers.message_id)
                .unwrap()
                .unwrap()
                .headers
                .message_id,
            direct.headers.message_id,
        );
        assert_eq!(alias(&store, &account.id).as_deref(), Some("sent@x"));
        assert!(!list_echoes::has_source(&store.conn, &account.id, "echo@x").unwrap());
    }

    #[test]
    fn legacy_echoes_seek_only_undo_entries_for_the_two_originals() {
        for touched in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("snapshot.sqlite");
            let (account, source) = make_snapshot(&path, true);
            let store = Store::open(&path).unwrap();
            let tx = super::super::immediate_transaction(&store.conn).unwrap();
            crate::actions::ensure_action_schema(&tx).unwrap();
            tx.execute_batch(
                "INSERT INTO local_actions (account_id, kind, summary, created_unix)
                 VALUES ('legacy', 'read', 'read', 1);
                 WITH RECURSIVE numbers(n) AS (
                   SELECT 1 UNION ALL SELECT n + 1 FROM numbers WHERE n < 4097
                 )
                 INSERT INTO local_action_flags (action_id, message_id, unread, starred)
                 SELECT 1, 'other-' || n, 1, 0 FROM numbers;",
            )
            .unwrap();
            if touched {
                tx.execute(
                    "INSERT INTO local_action_flags (action_id, message_id, unread, starred)
                     VALUES (1, 'echo@x', 1, 0)",
                    [],
                )
                .unwrap();
            }
            tx.commit().unwrap();
            assert_eq!(
                crate::sync::sync_once(&account, &source, &store)
                    .unwrap()
                    .changed,
                !touched
            );
            if touched {
                assert_eq!(source.requests.get(), 0);
                assert_eq!(alias(&store, &account.id).as_deref(), Some("sent@x"));
            } else {
                assert_originals(&store, &account.id);
            }
        }
    }

    #[test]
    fn legacy_echoes_move_the_scan_past_a_persistently_refused_fetch() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("snapshot.sqlite");
        let (account, source) = make_snapshot(&path, true);
        let store = Store::open(&path).unwrap();
        store
            .conn
            .execute_batch(
                "ALTER TABLE legacy_list_echo_scan DROP COLUMN retry_id;
             ALTER TABLE legacy_list_echo_scan DROP COLUMN failures;
             INSERT INTO legacy_list_echo_scan (account_id, after_id, complete)
             VALUES ('legacy', '', 0);",
            )
            .unwrap();
        drop(store);
        for attempt in 1..=FETCH_ATTEMPTS {
            let store = Store::open(&path).unwrap();
            source.interrupt.set(true);
            assert!(
                !crate::sync::sync_once(&account, &source, &store)
                    .unwrap()
                    .changed
            );
            let persisted = Cursor::read(&store.conn, &account.id).unwrap();
            assert_eq!(
                persisted.after,
                if attempt < FETCH_ATTEMPTS {
                    ""
                } else {
                    "echo@x"
                }
            );
        }
        let store = Store::open(&path).unwrap();
        assert!(
            !crate::sync::sync_once(&account, &source, &store)
                .unwrap()
                .changed
        );
        assert_eq!(source.requests.get(), FETCH_ATTEMPTS as usize);
        assert_eq!(alias(&store, &account.id).as_deref(), Some("sent@x"));
    }

    #[test]
    fn legacy_echoes_restore_only_the_mime_formats_in_the_independent_sources() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("snapshot.sqlite");
        let (account, mut source) = make_snapshot(&path, true);
        for raw in source.copies.values_mut() {
            let message = std::str::from_utf8(raw).unwrap();
            let (headers, _) = message.split_once("Content-Type: multipart/mixed").unwrap();
            *raw = format!("{headers}Content-Type: text/plain\r\n\r\nLooks right to me, merging this afternoon.").into_bytes();
        }
        let store = Store::open(&path).unwrap();
        let sent = MessageId::new("sent@x");
        assert!(
            store
                .message_body(&account.id, &sent)
                .unwrap()
                .unwrap()
                .html
                .is_some()
        );
        assert!(
            crate::sync::sync_once(&account, &source, &store)
                .unwrap()
                .changed
        );
        for id in ["sent@x", "echo@x"] {
            let parts = store
                .message_body(&account.id, &MessageId::new(id))
                .unwrap()
                .unwrap();
            assert_eq!(
                parts.plain.as_deref(),
                Some("Looks right to me, merging this afternoon.")
            );
            assert!(parts.html.is_none());
        }
    }
}
