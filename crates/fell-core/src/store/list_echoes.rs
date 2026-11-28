//! Header evidence for Sent/list fingerprint joins. A list can rewrite a
//! parent to an ID we may never see. Keep the source rows for those joins
//! until newly stored headers either confirm the join or let us undo it.

use std::collections::{BTreeSet, HashSet};

use rusqlite::{Connection, OptionalExtension, named_params, params};

use crate::embed::invalidate_message_embedding;
use crate::search::{sync_terms, terms_for_indexed};
use crate::{AccountId, Message, MessageId, Result};

use super::{
    Arrival, SELECT_MESSAGE_COLS, bodies, canonical_id_on, clean_list_id, encode_addresses,
    find_stored, insert_new, join_tokens, message_fingerprint, references_header, row_to_message,
    split_field, union_addresses, union_tokens,
};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS pending_list_echoes (
    account_id TEXT NOT NULL,
    alias_id TEXT NOT NULL,
    keeper_id TEXT NOT NULL,
    sent_id TEXT NOT NULL,
    PRIMARY KEY (account_id, alias_id),
    UNIQUE (account_id, keeper_id),
    FOREIGN KEY (account_id, keeper_id) REFERENCES messages(account_id, message_id)
        ON DELETE CASCADE,
    FOREIGN KEY (account_id, alias_id) REFERENCES message_aliases(account_id, message_id)
        ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS list_echo_dependencies (
    account_id TEXT NOT NULL,
    parent_id TEXT NOT NULL,
    alias_id TEXT NOT NULL,
    PRIMARY KEY (account_id, parent_id, alias_id),
    FOREIGN KEY (account_id, alias_id) REFERENCES pending_list_echoes(account_id, alias_id)
        ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_list_echo_dependencies_alias
    ON list_echo_dependencies(account_id, alias_id);
";

const BODY_COLS: &str = "account_id, message_id, codec, html, plain, bulk_headers,
    parts_listed, structure_copy, withheld";

pub(super) fn ensure_schema(conn: &Connection) -> Result<()> {
    let part_cols = bodies::PART_COLUMNS;
    conn.execute_batch(&format!(
        "{SCHEMA}
         CREATE TABLE IF NOT EXISTS list_echo_sources AS
             SELECT {SELECT_MESSAGE_COLS} FROM messages WHERE 0;
         CREATE TABLE IF NOT EXISTS list_echo_bodies AS
             SELECT {BODY_COLS} FROM message_bodies WHERE 0;
         CREATE TABLE IF NOT EXISTS list_echo_parts AS
             SELECT account_id, message_id, {part_cols} FROM message_parts WHERE 0;
         CREATE UNIQUE INDEX IF NOT EXISTS idx_list_echo_sources
             ON list_echo_sources(account_id, message_id);
         CREATE UNIQUE INDEX IF NOT EXISTS idx_list_echo_bodies
             ON list_echo_bodies(account_id, message_id);
         CREATE UNIQUE INDEX IF NOT EXISTS idx_list_echo_parts
             ON list_echo_parts(account_id, message_id, section);
         CREATE TRIGGER IF NOT EXISTS list_echo_sources_gone AFTER DELETE ON pending_list_echoes
         BEGIN
             DELETE FROM list_echo_sources
             WHERE account_id = old.account_id AND message_id IN (old.alias_id, old.keeper_id);
             DELETE FROM list_echo_bodies
             WHERE account_id = old.account_id AND message_id IN (old.alias_id, old.keeper_id);
             DELETE FROM list_echo_parts
             WHERE account_id = old.account_id AND message_id IN (old.alias_id, old.keeper_id);
         END;"
    ))?;
    Ok(())
}

pub(super) struct Pending {
    pub(super) dependencies: HashSet<String>,
    pub(super) incoming_is_sent: bool,
}

/// Each hop uses the account/Message-ID keys. A malformed cycle or an
/// exceptionally long header chain cannot keep a sync transaction walking.
const MAX_PARENT_IDS: usize = 128;

/// Follow the IDs cited by each copy, closest parents first. Keep unknown
/// IDs as dependencies because a late arrival can supply the missing link.
#[derive(Default)]
struct Chain {
    ids: HashSet<String>,
    dependencies: HashSet<String>,
}

fn trace(
    conn: &Connection,
    account: &AccountId,
    mut parents: Vec<MessageId>,
    excluded: [&str; 2],
) -> Result<Chain> {
    let mut chain = Chain::default();
    let mut headers = conn.prepare_cached(
        "SELECT CASE WHEN s.message_id IS NULL THEN m.in_reply_to ELSE s.in_reply_to END,
                coalesce(s.references_header, m.references_header), p.alias_id
         FROM messages m LEFT JOIN pending_list_echoes p
           ON p.account_id = m.account_id AND p.keeper_id = m.message_id
         LEFT JOIN list_echo_sources s
           ON s.account_id = p.account_id AND s.message_id = m.message_id
         WHERE m.account_id = ?1 AND m.message_id = ?2",
    )?;
    parents.truncate(MAX_PARENT_IDS);
    parents.reverse();
    for _ in 0..MAX_PARENT_IDS {
        let Some(parent) = parents.pop() else {
            break;
        };
        let id = parent.as_str();
        if id.is_empty() || excluded.contains(&id) || chain.ids.contains(id) {
            continue;
        }
        let Some(canonical) = canonical_id_on(conn, account, &parent)? else {
            chain.ids.insert(id.to_string());
            chain.dependencies.insert(parent.0);
            continue;
        };
        if excluded.contains(&canonical.as_str()) {
            continue;
        }
        let seen = chain.ids.contains(&canonical);
        chain.ids.insert(id.to_string());
        if seen {
            continue;
        }
        chain.ids.insert(canonical.clone());
        let (parent, references, pending_alias): (Option<String>, String, Option<String>) = headers
            .query_row(params![account.as_str(), canonical], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
        chain.dependencies.extend(pending_alias);
        // The current message's other References remain candidates if this
        // parent is missing its own headers.
        parents.extend(
            parent_ids(parent.as_deref(), &references)
                .into_iter()
                .take(MAX_PARENT_IDS.saturating_sub(parents.len()))
                .rev(),
        );
    }
    Ok(chain)
}

fn parent_ids(in_reply_to: Option<&str>, references: &str) -> Vec<MessageId> {
    in_reply_to
        .filter(|id| !id.is_empty())
        .map(MessageId::new)
        .into_iter()
        .chain(
            references
                .rsplit('\u{1e}')
                .filter(|id| !id.is_empty())
                .map(MessageId::new),
        )
        .take(MAX_PARENT_IDS)
        .collect()
}

/// None means both copies have parent evidence and their chains are
/// disjoint. A copy with no parent headers keeps the previous tolerance.
fn compatible(
    conn: &Connection,
    account: &AccountId,
    ids: [&str; 2],
    left: Vec<MessageId>,
    right: Vec<MessageId>,
) -> Result<Option<HashSet<String>>> {
    if left.is_empty() || right.is_empty() || left.first() == right.first() {
        return Ok(Some(HashSet::new()));
    }
    let left = trace(conn, account, left, ids)?;
    let right = trace(conn, account, right, ids)?;
    if left.ids.is_disjoint(&right.ids)
        && left.dependencies.is_empty()
        && right.dependencies.is_empty()
    {
        return Ok(None);
    }
    let dependencies = left
        .dependencies
        .into_iter()
        .chain(right.dependencies)
        .collect();
    Ok(Some(dependencies))
}

pub(super) fn matching_parents(
    conn: &Connection,
    incoming: &Message,
    stored: &Arrival,
) -> Result<Option<HashSet<String>>> {
    compatible(
        conn,
        &incoming.account_id,
        [incoming.headers.message_id.as_str(), &stored.canonical_id],
        incoming
            .headers
            .parent_ids()
            .take(MAX_PARENT_IDS)
            .cloned()
            .collect(),
        parent_ids(stored.in_reply_to.as_deref(), &stored.references_header),
    )
}

pub(super) fn save_keeper(
    conn: &Connection,
    incoming: &Message,
    keeper: &Arrival,
    pending: &Pending,
) -> Result<()> {
    let account = &incoming.account_id;
    let alias = incoming.headers.message_id.as_str();
    let sent = if pending.incoming_is_sent {
        alias
    } else {
        &keeper.canonical_id
    };
    conn.execute(
        "INSERT INTO pending_list_echoes (account_id, alias_id, keeper_id, sent_id)
         VALUES (?1, ?2, ?3, ?4)",
        params![account.as_str(), alias, keeper.canonical_id, sent],
    )?;
    save_source(conn, account, &keeper.canonical_id)?;
    record_dependencies(conn, account, alias, &pending.dependencies)
}

pub(super) fn save_source(conn: &Connection, account: &AccountId, id: &str) -> Result<()> {
    for (target, source, columns) in [
        ("list_echo_sources", "messages", SELECT_MESSAGE_COLS),
        ("list_echo_bodies", "message_bodies", BODY_COLS),
        (
            "list_echo_parts",
            "message_parts",
            &format!("account_id, message_id, {}", bodies::PART_COLUMNS),
        ),
    ] {
        conn.prepare_cached(&format!(
            "INSERT INTO {target} ({columns}) SELECT {columns} FROM {source}
             WHERE account_id = ?1 AND message_id = ?2"
        ))?
        .execute(params![account.as_str(), id])?;
    }
    Ok(())
}

/// Update the source of a same-id arrival independently of the joined row.
pub(super) fn refresh_source(conn: &Connection, message: &Message) -> Result<()> {
    let ids = &message.headers;
    let account = &message.account_id;
    let id = ids.message_id.as_str();
    let Some(before) = source(conn, account, id)? else {
        return Ok(());
    };
    let parent = ids
        .in_reply_to
        .as_ref()
        .filter(|id| !id.as_str().is_empty());
    let has_parents = parent.is_some() || !ids.references.is_empty();
    let new_body = message
        .body_text
        .as_deref()
        .filter(|body| !body.trim().is_empty());
    let label_tokens = union_tokens(&join_tokens(&before.labels), &message.labels, false);
    let folder_tokens = union_tokens(&join_tokens(&before.folders), &message.folders, false);
    let delivered_to = union_tokens(
        &join_tokens(&before.arrived_via),
        &message.arrived_via,
        true,
    );
    let reply_to = crate::message::merge_reply_to(
        &crate::message::encode_reply_to(before.reply_to.as_deref()),
        crate::message::encode_reply_to(message.reply_to.as_deref()),
    );
    let listed = match &message.parts {
        Some(parts) if bodies::StoredParts::new(parts).save_for_echo(conn, account, id)? => {
            Some(parts.mime_parts.as_slice())
        }
        _ => None,
    };
    let attachments =
        listed.map(|parts| union_tokens("", &crate::imap::attachment_names(parts), false));
    conn.prepare_cached(
        "UPDATE list_echo_sources SET
             remote_id = coalesce(nullif(:remote, ''), remote_id),
             in_reply_to = CASE WHEN :has_parents THEN :parent ELSE in_reply_to END,
             references_header = CASE WHEN :has_parents THEN :refs ELSE references_header END,
             proton_conversation_id = coalesce(:proton, proton_conversation_id),
             from_name = coalesce(:name, from_name),
             from_email = coalesce(nullif(:email, ''), from_email),
             subject = coalesce(nullif(:subject, ''), subject),
             date_unix = coalesce(nullif(:date, 0), date_unix),
             snippet = CASE WHEN :body IS NOT NULL OR snippet = ''
                            THEN coalesce(nullif(:snippet, ''), snippet) ELSE snippet END,
             body_text = coalesce(:body, body_text),
             unread = :unread,
             folders = :folders,
             labels = :labels,
             arrived_via = :via,
             to_line = :to_line,
             cc_line = :cc_line,
             bcc_line = :bcc_line,
             list_id = coalesce(:list_id, list_id),
             reply_to_line = :reply_to,
             has_attachment = coalesce(:has_attachment, has_attachment),
             attachment_names = coalesce(:attachments, attachment_names)
         WHERE account_id = :account AND message_id = :id",
    )?
    .execute(named_params! {
        ":account": account.as_str(),
        ":id": id,
        ":remote": message.remote_id.0,
        ":has_parents": has_parents,
        ":parent": parent.map(MessageId::as_str),
        ":refs": references_header(ids),
        ":proton": ids.proton_conversation_id,
        ":name": ids.from.name,
        ":email": ids.from.email,
        ":subject": ids.subject,
        ":date": ids.date_unix,
        ":snippet": message.snippet,
        ":body": new_body,
        ":unread": message.unread,
        ":folders": folder_tokens,
        ":labels": label_tokens,
        ":via": delivered_to,
        ":to_line": union_addresses(&encode_addresses(&before.to), &message.to),
        ":cc_line": union_addresses(&encode_addresses(&before.cc), &message.cc),
        ":bcc_line": union_addresses(&encode_addresses(&before.bcc), &message.bcc),
        ":list_id": clean_list_id(&message.list_id),
        ":reply_to": reply_to,
        ":has_attachment": listed.map(crate::imap::has_attachment),
        ":attachments": attachments,
    })?;
    if has_parents
        && (before.headers.in_reply_to != ids.in_reply_to
            || before.headers.references != ids.references)
    {
        conn.prepare_cached(
            "INSERT OR IGNORE INTO thread_dirty_ids (account_id, message_id) VALUES (?1, ?2)",
        )?
        .execute(params![account.as_str(), id])?;
    }
    Ok(())
}

fn record_dependencies(
    conn: &Connection,
    account: &AccountId,
    alias: &str,
    dependencies: &HashSet<String>,
) -> Result<()> {
    conn.prepare_cached(
        "DELETE FROM list_echo_dependencies WHERE account_id = ?1 AND alias_id = ?2",
    )?
    .execute(params![account.as_str(), alias])?;
    let mut stmt = conn.prepare_cached(
        "INSERT OR IGNORE INTO list_echo_dependencies (account_id, parent_id, alias_id)
         VALUES (?1, ?2, ?3)",
    )?;
    for id in dependencies {
        stmt.execute(params![account.as_str(), id, alias])?;
    }
    Ok(())
}

fn source(conn: &Connection, account: &AccountId, id: &str) -> Result<Option<Message>> {
    Ok(conn
        .prepare_cached(&format!(
            "SELECT {SELECT_MESSAGE_COLS} FROM list_echo_sources
             WHERE account_id = ?1 AND message_id = ?2"
        ))?
        .query_row(params![account.as_str(), id], row_to_message)
        .optional()?)
}

/// Read only pairs linked to the rows and aliases changed by this batch.
/// A resolved pair can in turn be a parent of another provisional pair.
pub(super) fn recheck(conn: &Connection, account: &AccountId) -> Result<()> {
    if !conn
        .prepare_cached("SELECT 1 FROM pending_list_echoes WHERE account_id = ?1 LIMIT 1")?
        .exists([account.as_str()])?
    {
        return Ok(());
    }
    let mut queue = {
        let mut stmt = conn.prepare_cached(
            "WITH changed(id) AS (
                 SELECT m.message_id FROM thread_dirty_rows d CROSS JOIN messages m ON m.rowid = d.rowid
                 WHERE m.account_id = ?1
                 UNION
                 SELECT message_id FROM thread_dirty_ids WHERE account_id = ?1
             )
             SELECT d.alias_id FROM changed c
             CROSS JOIN list_echo_dependencies d ON d.account_id = ?1 AND d.parent_id = c.id
             UNION
             SELECT p.alias_id FROM changed c
             CROSS JOIN pending_list_echoes p ON p.account_id = ?1 AND p.alias_id = c.id
             UNION
             SELECT p.alias_id FROM changed c
             CROSS JOIN pending_list_echoes p ON p.account_id = ?1 AND p.keeper_id = c.id",
        )?;
        stmt.query_map([account.as_str()], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?
    };
    let mut pairs = conn.prepare_cached(
        "SELECT keeper_id, sent_id FROM pending_list_echoes WHERE account_id = ?1 AND alias_id = ?2",
    )?;
    let mut dependents = conn.prepare_cached(
        "SELECT alias_id FROM list_echo_dependencies
         WHERE account_id = ?1 AND parent_id IN (?2, ?3)",
    )?;
    let mut moved = Vec::new();
    let mut source_parents = conn.prepare_cached(
        "SELECT in_reply_to, references_header FROM list_echo_sources
         WHERE account_id = ?1 AND message_id = ?2",
    )?;
    while let Some(alias_id) = queue.pop_first() {
        let Some((keeper_id, sent_id)) = pairs
            .query_row(params![account.as_str(), alias_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .optional()?
        else {
            continue;
        };
        let mut parents = |id| -> Result<Vec<MessageId>> {
            Ok(
                source_parents.query_row(params![account.as_str(), id], |row| {
                    let parent: Option<String> = row.get(0)?;
                    let references: String = row.get(1)?;
                    Ok(parent_ids(parent.as_deref(), &references))
                })?,
            )
        };
        match compatible(
            conn,
            account,
            [&keeper_id, &alias_id],
            parents(&keeper_id)?,
            parents(&alias_id)?,
        )? {
            Some(dependencies) if !dependencies.is_empty() => {
                record_dependencies(conn, account, &alias_id, &dependencies)?;
                continue;
            }
            Some(_) => {}
            None => {
                split_echo(
                    conn,
                    source(conn, account, &keeper_id)?.expect("saved keeper"),
                    source(conn, account, &alias_id)?.expect("saved alias"),
                    &sent_id,
                    &mut moved,
                )?;
            }
        }
        conn.prepare_cached(
            "DELETE FROM pending_list_echoes WHERE account_id = ?1 AND alias_id = ?2",
        )?
        .execute(params![account.as_str(), alias_id])?;
        for id in dependents.query_map(params![account.as_str(), alias_id, keeper_id], |row| {
            row.get::<_, String>(0)
        })? {
            queue.insert(id?);
        }
    }
    super::threads::reseed_echo_replies(conn, account, moved)
}

/// Rebuild the individual copies without changing the keeper's rowid.
fn split_echo(
    conn: &Connection,
    mut keeper: Message,
    mut alias: Message,
    sent_id: &str,
    moved: &mut Vec<(MessageId, crate::ThreadId)>,
) -> Result<()> {
    let account = keeper.account_id.clone();
    let keeper_id = keeper.headers.message_id.0.clone();
    let alias_id = alias.headers.message_id.0.clone();
    let (current, _) = find_stored(conn, &account, &keeper.headers.message_id)?
        .expect("pending join has a live keeper");
    let joined_thread =
        super::thread_id_for_message_id(conn, &account, &keeper.headers.message_id)?
            .expect("pending join has a live thread");
    let current_folders = split_field(&current.folders);
    let current_labels = split_field(&current.labels);
    let original_folders = split_field(&union_tokens(
        &join_tokens(&keeper.folders),
        &alias.folders,
        false,
    ));
    let original_labels = split_field(&union_tokens(
        &join_tokens(&keeper.labels),
        &alias.labels,
        false,
    ));
    let (keeper_copy_folders, alias_copy_folders) =
        split_copies(conn, &account, &keeper_id, &alias_id)?;
    for (copy, backed) in [
        (&mut keeper, keeper_copy_folders),
        (&mut alias, alias_copy_folders),
    ] {
        copy.folders.extend(backed);
        copy.folders
            .retain(|folder| current_folders.contains(folder));
        copy.labels.retain(|label| current_labels.contains(label));
        copy.archived = current.archived;
        copy.snooze_until = current.snooze_until;
    }
    // A local folder move has no copy in its destination until it reaches
    // the server. Keep such memberships, and local labels added since the
    // join, on the row the actions addressed.
    keeper.folders.extend(
        current_folders
            .into_iter()
            .filter(|folder| !original_folders.contains(folder) && !alias.folders.contains(folder)),
    );
    keeper.labels.extend(
        current_labels
            .into_iter()
            .filter(|label| !original_labels.contains(label)),
    );
    let (unread, starred): (Option<bool>, Option<bool>) = conn
        .prepare_cached(
            "SELECT unread, starred FROM local_flag_intents
         WHERE account_id = ?1 AND message_id = ?2",
        )?
        .query_row(params![account.as_str(), keeper_id], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?
        .unwrap_or_default();
    for copy in [&mut keeper, &mut alias] {
        let (seen, flagged): (Option<bool>, Option<bool>) = conn
            .prepare_cached(
                "SELECT min(seen), max(flagged) FROM message_copies
             WHERE account_id = ?1 AND message_id = ?2",
            )?
            .query_row(
                params![account.as_str(), copy.headers.message_id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
        copy.unread = unread
            .or_else(|| seen.map(|seen| !seen))
            .unwrap_or(copy.unread);
        copy.starred = starred.or(flagged).unwrap_or(copy.starred);
    }
    restore_keeper(conn, &keeper, &current)?;
    insert_new(conn, &alias, &message_fingerprint(&alias))?;
    restore_parts(conn, &account, &keeper_id)?;
    restore_parts(conn, &account, &alias_id)?;
    if unread.is_some() || starred.is_some() {
        conn.prepare_cached(
            "INSERT INTO local_flag_intents (account_id, message_id, unread, starred)
             VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![account.as_str(), alias_id, unread, starred])?;
    }
    conn.prepare_cached(
        "INSERT OR IGNORE INTO body_backfill (account_id, message_id)
         SELECT ?1, m.message_id FROM messages m
         WHERE m.account_id = ?1 AND m.message_id IN (?2, ?3)
           AND EXISTS (SELECT 1 FROM message_copies c
                       WHERE c.account_id = ?1 AND c.message_id = m.message_id)
           AND NOT EXISTS (SELECT 1 FROM message_bodies b
                           WHERE b.account_id = ?1 AND b.message_id = m.message_id
                             AND (b.parts_listed = 1 OR b.withheld = 1))",
    )?
    .execute(params![account.as_str(), keeper_id, alias_id])?;
    if sent_id == alias_id {
        super::sent::repoint(conn, &account, &keeper_id, &alias_id)?;
        conn.execute(
            "DELETE FROM local_sent WHERE account_id = ?1 AND message_id = ?2",
            params![account.as_str(), keeper_id],
        )?;
    }
    // The alias owns its backup rows, so this must run after restoring them.
    conn.execute(
        "DELETE FROM message_aliases WHERE account_id = ?1 AND message_id = ?2",
        params![account.as_str(), alias_id],
    )?;
    // Reassign the recovered rows individually. Leaving the keeper on the
    // joined thread would give rethreading an edge joining both parents.
    let mut assign = conn.prepare_cached(
        "UPDATE messages SET thread_id = ?3 WHERE account_id = ?1 AND message_id = ?2",
    )?;
    for copy in [&keeper, &alias] {
        let thread = super::threads::initial_thread(conn, &account, &copy.headers)?;
        assign.execute(params![
            account.as_str(),
            copy.headers.message_id.as_str(),
            thread.as_str()
        ])?;
        if thread != joined_thread {
            moved.push((copy.headers.message_id.clone(), joined_thread.clone()));
        }
    }
    Ok(())
}

fn restore_keeper(conn: &Connection, source: &Message, current: &Arrival) -> Result<()> {
    let account = source.account_id.as_str();
    let id = source.headers.message_id.as_str();
    // Messages and source rows have the same immutable header and body
    // columns. Folders, labels and local triage are reconciled separately.
    let columns = "remote_id, proton_conversation_id, in_reply_to, references_header,
        from_name, from_email, subject, date_unix, snippet, body_text, arrived_via,
        to_line, cc_line, bcc_line, has_attachment, list_id, reply_to_line,
        attachment_names";
    conn.prepare_cached(&format!(
        "UPDATE messages SET ({columns}) = (
             SELECT {columns} FROM list_echo_sources WHERE account_id = ?1 AND message_id = ?2
         ), folders = ?3, labels = ?4, body_fingerprint = ?5,
            unread = ?6, starred = ?7, part_cache_stamp = randomblob(16)
         WHERE account_id = ?1 AND message_id = ?2"
    ))?
    .execute(params![
        account,
        id,
        union_tokens("", &source.folders, false),
        union_tokens("", &source.labels, false),
        message_fingerprint(source),
        source.unread,
        source.starred,
    ])?;
    let (restored, _) = find_stored(conn, &source.account_id, &source.headers.message_id)?
        .expect("keeper just restored");
    sync_terms(
        conn,
        account,
        &terms_for_indexed(current.indexed_text(&current.body)),
        &terms_for_indexed(restored.indexed_text(&restored.body)),
    )?;
    invalidate_message_embedding(conn, account, id, &restored.body)?;
    Ok(())
}

fn restore_parts(conn: &Connection, account: &AccountId, id: &str) -> Result<()> {
    for (target, source, columns) in [
        ("message_bodies", "list_echo_bodies", BODY_COLS),
        (
            "message_parts",
            "list_echo_parts",
            &format!("account_id, message_id, {}", bodies::PART_COLUMNS),
        ),
    ] {
        conn.prepare_cached(&format!(
            "DELETE FROM {target} WHERE account_id = ?1 AND message_id = ?2"
        ))?
        .execute(params![account.as_str(), id])?;
        conn.prepare_cached(&format!(
            "INSERT INTO {target} ({columns}) SELECT {columns} FROM {source}
             WHERE account_id = ?1 AND message_id = ?2"
        ))?
        .execute(params![account.as_str(), id])?;
    }
    Ok(())
}

fn split_copies(
    conn: &Connection,
    account: &AccountId,
    keeper: &str,
    alias: &str,
) -> Result<(Vec<String>, Vec<String>)> {
    let moved = {
        let mut stmt = conn.prepare_cached(
            "UPDATE message_copies SET message_id = ?3 WHERE account_id = ?1
             AND message_id = ?2 AND source_message_id = ?3
             RETURNING mailbox, uidvalidity, uid",
        )?;
        stmt.query_map(params![account.as_str(), keeper, alias], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, u32>(1)?,
                row.get::<_, u32>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (mailbox, validity, uid) in moved {
        let remote = format!("imap:{validity}:{uid}:{mailbox}");
        conn.prepare_cached(
            "UPDATE OR IGNORE local_flag_intent_copies SET message_id = ?3
             WHERE account_id = ?1 AND message_id = ?2 AND remote_id = ?4",
        )?
        .execute(params![account.as_str(), keeper, alias, remote])?;
        if let Some(mailbox) = crate::imap::unescape_mailbox(&mailbox) {
            conn.prepare_cached(
                "UPDATE server_outbox SET message_id = ?3 WHERE account_id = ?1 AND message_id = ?2
                 AND ((source_mailbox = ?4 AND uidvalidity = ?5 AND uid = ?6)
                   OR (target_mailbox = ?4 AND placed_uidvalidity = ?5 AND placed_uid = ?6))",
            )?
            .execute(params![
                account.as_str(),
                keeper,
                alias,
                mailbox,
                validity,
                uid
            ])?;
        }
    }
    let mut stmt = conn.prepare_cached(
        "SELECT DISTINCT c.folder FROM message_copies c
         LEFT JOIN mailbox_views v ON v.account_id = c.account_id AND v.mailbox = c.mailbox
         WHERE c.account_id = ?1 AND c.message_id = ?2 AND v.mailbox IS NULL",
    )?;
    let mut folders = |id| -> Result<Vec<String>> {
        Ok(stmt
            .query_map(params![account.as_str(), id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    };
    Ok((folders(keeper)?, folders(alias)?))
}
