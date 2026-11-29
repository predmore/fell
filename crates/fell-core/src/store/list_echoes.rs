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
    action_floor INTEGER NOT NULL,
    historical INTEGER NOT NULL DEFAULT 0,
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

CREATE TABLE IF NOT EXISTS list_echo_placement_dirty (
    account_id TEXT NOT NULL,
    alias_id TEXT NOT NULL,
    PRIMARY KEY (account_id, alias_id),
    FOREIGN KEY (account_id, alias_id) REFERENCES pending_list_echoes(account_id, alias_id)
        ON DELETE CASCADE
) WITHOUT ROWID;

CREATE TRIGGER IF NOT EXISTS list_echo_folders_changed AFTER UPDATE OF folders ON messages
WHEN old.folders IS NOT new.folders BEGIN
    INSERT INTO list_echo_placement_dirty
    SELECT account_id, alias_id FROM pending_list_echoes
    WHERE account_id = new.account_id AND keeper_id = new.message_id
    ON CONFLICT(account_id, alias_id) DO NOTHING;
END;
CREATE TRIGGER IF NOT EXISTS list_echo_copy_inserted AFTER INSERT ON message_copies BEGIN
    INSERT INTO list_echo_placement_dirty
    SELECT account_id, alias_id FROM pending_list_echoes
    WHERE account_id = new.account_id AND keeper_id = new.message_id
    ON CONFLICT(account_id, alias_id) DO NOTHING;
END;
CREATE TRIGGER IF NOT EXISTS list_echo_copy_deleted AFTER DELETE ON message_copies BEGIN
    INSERT INTO list_echo_placement_dirty
    SELECT account_id, alias_id FROM pending_list_echoes
    WHERE account_id = old.account_id AND keeper_id = old.message_id
    ON CONFLICT(account_id, alias_id) DO NOTHING;
END;
CREATE TRIGGER IF NOT EXISTS list_echo_copy_settled AFTER DELETE ON copy_orphans BEGIN
    INSERT INTO list_echo_placement_dirty
    SELECT account_id, alias_id FROM pending_list_echoes
    WHERE account_id = old.account_id AND keeper_id = old.message_id
    ON CONFLICT(account_id, alias_id) DO NOTHING;
END;
CREATE TRIGGER IF NOT EXISTS list_echo_copy_changed
AFTER UPDATE OF message_id, folder, source_message_id ON message_copies
WHEN old.message_id IS NOT new.message_id OR old.folder IS NOT new.folder
  OR old.source_message_id IS NOT new.source_message_id BEGIN
    INSERT INTO list_echo_placement_dirty
    SELECT account_id, alias_id FROM pending_list_echoes
    WHERE account_id = new.account_id AND keeper_id IN (old.message_id, new.message_id)
    ON CONFLICT(account_id, alias_id) DO NOTHING;
END;
";

const BODY_COLS: &str = "account_id, message_id, codec, html, plain, bulk_headers,
    parts_listed, structure_copy, withheld";

pub(super) fn ensure_schema(conn: &Connection) -> Result<()> {
    let part_cols = bodies::PART_COLUMNS;
    let source_cols = format!("{SELECT_MESSAGE_COLS}, date_from_arrival");
    conn.execute_batch(&format!(
        "{SCHEMA}
         CREATE TABLE IF NOT EXISTS list_echo_sources AS
             SELECT {source_cols} FROM messages WHERE 0;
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
    if !bodies::has_column(conn, "pending_list_echoes", "historical")?
        && let Err(error) = conn.execute(
            "ALTER TABLE pending_list_echoes ADD COLUMN historical INTEGER NOT NULL DEFAULT 0",
            [],
        )
        && !super::duplicate_column(&error)
    {
        return Err(error.into());
    }
    for (backup, source, columns) in [
        ("list_echo_sources", "messages", source_cols.as_str()),
        ("list_echo_bodies", "message_bodies", BODY_COLS),
        ("list_echo_parts", "message_parts", part_cols),
    ] {
        ensure_backup_columns(conn, backup, source, columns)?;
    }
    Ok(())
}

/// Keep the snapshot columns in step with the parts of the live schema we
/// copy. Older snapshots get the same default as older live rows.
fn ensure_backup_columns(
    conn: &Connection,
    backup: &str,
    source: &str,
    columns: &str,
) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        "SELECT s.name, s.type, s.dflt_value FROM pragma_table_info(?1) s
         LEFT JOIN pragma_table_info(?2) b ON b.name = s.name WHERE b.name IS NULL",
    )?;
    let missing = stmt
        .query_map(params![source, backup], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (name, ty, default) in missing {
        if !columns.split(',').any(|column| column.trim() == name) {
            continue;
        }
        let default = default.map_or_else(String::new, |value| format!(" DEFAULT {value}"));
        if let Err(error) = conn.execute(
            &format!("ALTER TABLE {backup} ADD COLUMN {name} {ty}{default}"),
            [],
        ) && !super::duplicate_column(&error)
        {
            return Err(error.into());
        }
    }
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
    parents: Vec<MessageId>,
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
    let mut queued = HashSet::new();
    let mut todo = Vec::new();
    queue_parents(&mut chain, &mut queued, &mut todo, parents, excluded);
    while let Some(parent) = todo.pop() {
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
        queue_parents(
            &mut chain,
            &mut queued,
            &mut todo,
            parent_ids(parent.as_deref(), &references),
            excluded,
        );
    }
    Ok(chain)
}

fn queue_parents(
    chain: &mut Chain,
    queued: &mut HashSet<MessageId>,
    todo: &mut Vec<MessageId>,
    parents: Vec<MessageId>,
    excluded: [&str; 2],
) {
    let start = todo.len();
    for parent in parents {
        let id = parent.as_str();
        if id.is_empty()
            || excluded.contains(&id)
            || chain.ids.contains(id)
            || queued.contains(&parent)
        {
            continue;
        }
        if queued.len() == MAX_PARENT_IDS {
            // A capped prefix is inconclusive. Watch the first unresolved
            // part of this branch so a later header change can recheck it.
            chain.dependencies.insert(parent.0);
            break;
        }
        queued.insert(parent.clone());
        todo.push(parent);
    }
    todo[start..].reverse();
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
        .take(MAX_PARENT_IDS + 1)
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
            .take(MAX_PARENT_IDS + 1)
            .cloned()
            .collect(),
        parent_ids(stored.in_reply_to.as_deref(), &stored.references_header),
    )
}

pub(super) fn matching_originals(
    conn: &Connection,
    keeper: &Message,
    alias: &Message,
) -> Result<Option<HashSet<String>>> {
    let parents = |message: &Message| {
        message
            .headers
            .parent_ids()
            .take(MAX_PARENT_IDS + 1)
            .cloned()
            .collect()
    };
    compatible(
        conn,
        &keeper.account_id,
        [
            keeper.headers.message_id.as_str(),
            alias.headers.message_id.as_str(),
        ],
        parents(keeper),
        parents(alias),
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
    save_pending(
        conn,
        account,
        alias,
        &keeper.canonical_id,
        sent,
        &pending.dependencies,
        false,
    )?;
    save_source(conn, account, &keeper.canonical_id)
}

pub(super) fn save_pending(
    conn: &Connection,
    account: &AccountId,
    alias: &str,
    keeper: &str,
    sent: &str,
    dependencies: &HashSet<String>,
    historical: bool,
) -> Result<()> {
    let action_floor = if super::copies::table_exists(conn, "local_actions")? {
        conn.prepare_cached("SELECT coalesce(max(id), 0) FROM local_actions WHERE account_id = ?1")?
            .query_row([account.as_str()], |row| row.get::<_, i64>(0))?
    } else {
        0
    };
    conn.execute(
        "INSERT INTO pending_list_echoes (account_id, alias_id, keeper_id, sent_id, action_floor, historical)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![account.as_str(), alias, keeper, sent, action_floor, historical],
    )?;
    record_dependencies(conn, account, alias, dependencies)
}

pub(super) fn save_verified_source(
    conn: &Connection,
    message: &Message,
    parts: &bodies::StoredParts,
) -> Result<()> {
    let headers = &message.headers;
    let account = &message.account_id;
    let id = headers.message_id.as_str();
    let list = parts.mime_parts().unwrap_or_default();
    conn.prepare_cached(&format!(
        "INSERT INTO list_echo_sources ({SELECT_MESSAGE_COLS}, date_from_arrival) VALUES
         (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
          ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, 0)"
    ))?
    .execute(params![
        account.as_str(),
        id,
        message.remote_id.0,
        message.thread_id.as_str(),
        headers.proton_conversation_id,
        headers.in_reply_to.as_ref().map(MessageId::as_str),
        references_header(headers),
        headers.from.name,
        headers.from.email,
        headers.subject,
        headers.date_unix,
        message.snippet,
        message.body_text,
        message.unread,
        union_tokens("", &message.folders, false),
        union_tokens("", &message.labels, false),
        union_tokens("", &message.arrived_via, true),
        encode_addresses(&message.to),
        encode_addresses(&message.cc),
        encode_addresses(&message.bcc),
        message.starred,
        crate::imap::has_attachment(list),
        message.archived,
        message.snooze_until,
        clean_list_id(&message.list_id),
        crate::message::encode_reply_to(message.reply_to.as_deref()),
        union_tokens("", &crate::imap::attachment_names(list), false),
    ])?;
    parts.save_for_echo(conn, account, id)?;
    Ok(())
}

pub(super) fn save_source(conn: &Connection, account: &AccountId, id: &str) -> Result<()> {
    let source_cols = format!("{SELECT_MESSAGE_COLS}, date_from_arrival");
    for (target, source, columns) in [
        ("list_echo_sources", "messages", source_cols.as_str()),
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

pub(super) fn has_source(conn: &Connection, account: &AccountId, id: &str) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT 1 FROM list_echo_sources WHERE account_id = ?1 AND message_id = ?2",
        )?
        .exists(params![account.as_str(), id])?)
}

pub(super) fn set_attachments(
    conn: &Connection,
    account: &AccountId,
    id: &str,
    list: &[crate::MimePart],
) -> Result<()> {
    conn.prepare_cached(
        "UPDATE list_echo_sources SET has_attachment = ?3, attachment_names = ?4
         WHERE account_id = ?1 AND message_id = ?2",
    )?
    .execute(params![
        account.as_str(),
        id,
        crate::imap::has_attachment(list),
        union_tokens("", &crate::imap::attachment_names(list), false),
    ])?;
    Ok(())
}

/// Update the source of a same-id arrival independently of the joined row.
pub(super) fn refresh_source(
    conn: &Connection,
    message: &Message,
    date_from_arrival: Option<bool>,
) -> Result<()> {
    let ids = &message.headers;
    let account = &message.account_id;
    let id = ids.message_id.as_str();
    let Some(before) = source(conn, account, id)? else {
        return Ok(());
    };
    let (date, date_from_arrival) = super::dates::preferred_copy_date(
        (before.message.headers.date_unix, before.date_from_arrival),
        (ids.date_unix, date_from_arrival),
        clean_list_id(&message.list_id).is_some(),
    );
    let before = before.message;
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
             date_unix = :date,
             date_from_arrival = :date_from_arrival,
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
        ":date": date,
        ":date_from_arrival": date_from_arrival,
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

struct Source {
    message: Message,
    date_from_arrival: Option<bool>,
}

fn source(conn: &Connection, account: &AccountId, id: &str) -> Result<Option<Source>> {
    Ok(conn
        .prepare_cached(&format!(
            "SELECT {SELECT_MESSAGE_COLS}, date_from_arrival FROM list_echo_sources
             WHERE account_id = ?1 AND message_id = ?2"
        ))?
        .query_row(params![account.as_str(), id], |row| {
            Ok(Source {
                message: row_to_message(row)?,
                date_from_arrival: row.get("date_from_arrival")?,
            })
        })
        .optional()?)
}

const AFFECTED_PAIRS: &str = "
    WITH changed(id) AS (
        SELECT m.message_id FROM thread_dirty_rows d CROSS JOIN messages m ON m.rowid = d.rowid
        WHERE m.account_id = ?1
        UNION
        SELECT message_id FROM thread_dirty_ids WHERE account_id = ?1
    ), affected(alias_id) AS (
        SELECT d.alias_id FROM changed c
        CROSS JOIN list_echo_dependencies d ON d.account_id = ?1 AND d.parent_id = c.id
        UNION
        SELECT p.alias_id FROM changed c
        CROSS JOIN pending_list_echoes p ON p.account_id = ?1 AND p.alias_id = c.id
        UNION
        SELECT p.alias_id FROM changed c
        CROSS JOIN pending_list_echoes p ON p.account_id = ?1 AND p.keeper_id = c.id
        UNION
        SELECT alias_id FROM list_echo_placement_dirty WHERE account_id = ?1
    ) SELECT alias_id FROM affected";

pub(super) fn has_pending(conn: &Connection, account: &AccountId) -> Result<bool> {
    Ok(conn
        .prepare_cached("SELECT 1 FROM pending_list_echoes WHERE account_id = ?1 LIMIT 1")?
        .exists([account.as_str()])?)
}

/// Keep copy-level read evidence for a possible split even without MODSEQ.
pub(super) fn owns_copy(
    conn: &Connection,
    account: &AccountId,
    copy: &crate::imap::RemoteCopy,
) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT 1 FROM message_copies c
             CROSS JOIN pending_list_echoes p ON p.account_id = c.account_id
                 AND p.keeper_id = c.message_id
             WHERE c.account_id = ?1 AND c.mailbox = ?2 AND c.uidvalidity = ?3 AND c.uid = ?4
             LIMIT 1",
        )?
        .exists(params![
            account.as_str(),
            copy.mailbox,
            copy.uidvalidity,
            copy.uid
        ])?)
}

/// A queued pair must stay in the delta's transaction through copy handling.
pub(super) fn has_affected_pairs(conn: &Connection, account: &AccountId) -> Result<bool> {
    Ok(has_pending(conn, account)?
        && conn
            .prepare_cached(&format!("{AFFECTED_PAIRS} LIMIT 1"))?
            .exists([account.as_str()])?)
}

pub(super) fn mailbox_became_view(
    conn: &Connection,
    account: &AccountId,
    mailbox: &str,
) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO list_echo_placement_dirty (account_id, alias_id)
         SELECT p.account_id, p.alias_id FROM pending_list_echoes p
         WHERE p.account_id = ?1 AND EXISTS (
             SELECT 1 FROM message_copies c INDEXED BY idx_message_copies_row
             WHERE c.account_id = p.account_id AND c.message_id IN (p.keeper_id, p.alias_id)
               AND c.mailbox = ?2
         ) ON CONFLICT(account_id, alias_id) DO NOTHING",
    )?
    .execute(params![account.as_str(), mailbox])?;
    Ok(())
}

/// Sync records arrivals and their MIME, then links and flags. Recheck runs
/// after the final listing, removals and settle so a split sees the final
/// copies and folders. Keep affected pairs in the same transaction through
/// settle so other writers cannot recheck halfway through the delta. Apply
/// size-limit markers after recheck to the surviving row and any snapshot.
/// Incomplete passes retain removals while placement may still change.
///
/// A resolved pair can in turn be a parent of another provisional pair.
pub(super) fn recheck(conn: &Connection, account: &AccountId) -> Result<bool> {
    if !has_pending(conn, account)? {
        return Ok(false);
    }
    let mut queue = {
        let mut stmt = conn.prepare_cached(AFFECTED_PAIRS)?;
        stmt.query_map([account.as_str()], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?
    };
    conn.prepare_cached("DELETE FROM list_echo_placement_dirty WHERE account_id = ?1")?
        .execute([account.as_str()])?;
    let mut pairs = conn.prepare_cached(
        "SELECT keeper_id, sent_id, action_floor, historical FROM pending_list_echoes
         WHERE account_id = ?1 AND alias_id = ?2",
    )?;
    let mut dependents = conn.prepare_cached(
        "SELECT alias_id FROM list_echo_dependencies
         WHERE account_id = ?1 AND parent_id IN (?2, ?3)",
    )?;
    let mut moved = Vec::new();
    let mut split = false;
    let mut source_parents = conn.prepare_cached(
        "SELECT in_reply_to, references_header FROM list_echo_sources
         WHERE account_id = ?1 AND message_id = ?2",
    )?;
    while let Some(alias_id) = queue.pop_first() {
        let Some((keeper_id, sent_id, action_floor, historical)) = pairs
            .query_row(params![account.as_str(), alias_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, bool>(3)?,
                ))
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
        let keeper_parents = parents(&keeper_id)?;
        let alias_parents = parents(&alias_id)?;
        let closest = |parents: &[MessageId]| {
            if historical {
                parents.first().cloned()
            } else {
                None
            }
        };
        let keeper_parent = closest(&keeper_parents);
        let alias_parent = closest(&alias_parents);
        match compatible(
            conn,
            account,
            [&keeper_id, &alias_id],
            keeper_parents,
            alias_parents,
        )? {
            Some(dependencies) if !dependencies.is_empty() => {
                record_dependencies(conn, account, &alias_id, &dependencies)?;
                continue;
            }
            Some(_) => {}
            None if historical
                && super::legacy_list_echoes::parents_may_be_copies(
                    conn,
                    account,
                    keeper_parent.as_ref().map(MessageId::as_str),
                    alias_parent.as_ref().map(MessageId::as_str),
                )? => {}
            None => {
                if !split_echo(
                    conn,
                    source(conn, account, &keeper_id)?.expect("saved keeper"),
                    source(conn, account, &alias_id)?.expect("saved alias"),
                    &sent_id,
                    action_floor,
                    historical,
                    &mut moved,
                )? {
                    continue;
                }
                split = true;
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
    super::threads::reseed_echo_replies(conn, account, moved)?;
    Ok(split)
}

/// Rebuild the individual copies without changing the keeper's rowid.
fn split_echo(
    conn: &Connection,
    keeper: Source,
    alias: Source,
    sent_id: &str,
    action_floor: i64,
    historical: bool,
    moved: &mut Vec<(MessageId, crate::ThreadId)>,
) -> Result<bool> {
    let alias_date_from_arrival = alias.date_from_arrival;
    let mut keeper = keeper.message;
    let mut alias = alias.message;
    let account = keeper.account_id.clone();
    let keeper_id = keeper.headers.message_id.0.clone();
    let alias_id = alias.headers.message_id.0.clone();
    let (current, _) = find_stored(conn, &account, &keeper.headers.message_id)?
        .expect("pending join has a live keeper");
    let current_folders = split_field(&current.folders);
    let unsettled_folders = conn
        .prepare_cached(
            "SELECT folder FROM copy_orphans WHERE account_id = ?1 AND message_id = ?2",
        )?
        .query_map(params![account.as_str(), keeper_id], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    // A removal still represented on the joined row could be assigned to
    // the wrong source. A confirmed local move already took that folder off.
    if current_folders
        .iter()
        .any(|folder| unsettled_folders.contains(folder))
    {
        return Ok(false);
    }
    let joined_thread =
        super::thread_id_for_message_id(conn, &account, &keeper.headers.message_id)?
            .expect("pending join has a live thread");
    let current_labels = split_field(&current.labels);
    let original_labels = split_field(&union_tokens(
        &join_tokens(&keeper.labels),
        &alias.labels,
        false,
    ));
    let mut folders = echo_folders(conn, &account, &keeper_id, &alias_id, action_floor)?;
    folders.keeper.extend(keeper.folders.iter().cloned());
    folders.alias.extend(alias.folders.iter().cloned());
    let actions = route_folder_actions(
        conn,
        &account,
        &keeper_id,
        &alias_id,
        action_floor,
        &mut folders,
    )?;
    let additional: Vec<_> = current_folders
        .iter()
        .filter(|folder| {
            !folders.keeper.contains(folder.as_str()) && !folders.alias.contains(folder.as_str())
        })
        .cloned()
        .collect();
    folders.keeper.extend(additional);
    let mut gone = Vec::new();
    for (copy, owned, has_copy) in [
        (&mut keeper, folders.keeper, folders.keeper_has_copy),
        (&mut alias, folders.alias, folders.alias_has_copy),
    ] {
        let was_visible = !copy.folders.is_empty();
        copy.folders = current_folders
            .iter()
            .filter(|folder| owned.contains(folder.as_str()))
            .cloned()
            .collect();
        if was_visible && copy.folders.is_empty() {
            // A hidden or locally filed copy may still be live. Keep its
            // existing representation when we can't place it independently.
            if has_copy
                || !unsettled_folders.is_empty()
                || crate::imap::parse_remote_id(&copy.remote_id.0).is_none()
            {
                return Ok(false);
            }
            gone.push(copy.headers.message_id.clone());
        }
        copy.labels.retain(|label| current_labels.contains(label));
        copy.labels.extend(
            current_labels
                .iter()
                .filter(|label| !original_labels.contains(label))
                .cloned(),
        );
        copy.archived = current.archived;
        copy.snooze_until = current.snooze_until;
    }
    if gone.len() == 2 {
        return Ok(false);
    }
    split_copies(conn, &account, &keeper_id, &alias_id)?;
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
    insert_new(
        conn,
        &alias,
        &message_fingerprint(&alias),
        alias_date_from_arrival,
        None,
    )?;
    if !historical {
        preserve_untracked_body(conn, &account, &keeper_id, &alias_id)?;
    }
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
    for action in actions {
        action.repoint(conn, &account, &keeper_id, &alias_id)?;
    }
    crate::outbox::repoint_echo_followups(conn, &account, &keeper_id, &alias_id)?;
    for id in &gone {
        super::delete_stored(conn, &account, id)?;
    }
    // Reassign the recovered rows individually. Leaving the keeper on the
    // joined thread would give rethreading an edge joining both parents.
    let mut assign = conn.prepare_cached(
        "UPDATE messages SET thread_id = ?3 WHERE account_id = ?1 AND message_id = ?2",
    )?;
    for copy in [&keeper, &alias] {
        if gone.contains(&copy.headers.message_id) {
            continue;
        }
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
    Ok(true)
}

fn restore_keeper(conn: &Connection, source: &Message, current: &Arrival) -> Result<()> {
    let account = source.account_id.as_str();
    let id = source.headers.message_id.as_str();
    // Messages and source rows have the same immutable header and body
    // columns. Folders, labels and local triage are reconciled separately.
    let columns = "remote_id, proton_conversation_id, in_reply_to, references_header,
        from_name, from_email, subject, date_unix, date_from_arrival, snippet, body_text, arrived_via,
        to_line, cc_line, bcc_line, has_attachment, list_id, reply_to_line,
        attachment_names";
    conn.prepare_cached(&format!(
        "UPDATE messages SET ({columns}) = (
             SELECT {columns} FROM list_echo_sources WHERE account_id = ?1 AND message_id = ?2
         ), folders = ?3, labels = ?4, body_fingerprint = ?5,
            unread = ?6, starred = ?7, keyword_body = NULL, part_cache_stamp = randomblob(16)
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
    let embedding_body = restored
        .body_text
        .as_deref()
        .filter(|text| !text.trim().is_empty())
        .unwrap_or(&restored.snippet);
    invalidate_message_embedding(conn, account, id, embedding_body)?;
    Ok(())
}

/// A body written by an older store may exist only on the keeper. Preserve
/// its missing formats unless the alias already has its own saved copy of
/// that format. Only source-specific snapshots supply MIME lists and headers.
fn preserve_untracked_body(
    conn: &Connection,
    account: &AccountId,
    keeper: &str,
    alias: &str,
) -> Result<()> {
    conn.prepare_cached(
        "WITH untracked AS (
             SELECT b.account_id, b.message_id, b.codec,
                 CASE WHEN a.html IS NULL THEN b.html END AS html,
                 CASE WHEN a.plain IS NULL THEN b.plain END AS plain
             FROM message_bodies b LEFT JOIN list_echo_bodies a
               ON a.account_id = b.account_id AND a.message_id = ?3
             WHERE b.account_id = ?1 AND b.message_id = ?2
         )
         INSERT INTO list_echo_bodies
             (account_id, message_id, codec, html, plain, bulk_headers, parts_listed, withheld)
         SELECT account_id, message_id, codec, html, plain, '', 0, 0 FROM untracked
         WHERE html IS NOT NULL OR plain IS NOT NULL
         ON CONFLICT(account_id, message_id) DO UPDATE SET
             html = coalesce(list_echo_bodies.html, excluded.html),
             plain = coalesce(list_echo_bodies.plain, excluded.plain),
             withheld = 0
         WHERE list_echo_bodies.codec = excluded.codec
           AND ((list_echo_bodies.html IS NULL AND excluded.html IS NOT NULL)
             OR (list_echo_bodies.plain IS NULL AND excluded.plain IS NOT NULL))",
    )?
    .execute(params![account.as_str(), keeper, alias])?;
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

fn split_copies(conn: &Connection, account: &AccountId, keeper: &str, alias: &str) -> Result<()> {
    conn.prepare_cached(
        "UPDATE server_outbox SET message_id = ?3 WHERE account_id = ?1 AND message_id = ?2
         AND kind = 'move' AND source_message_id = ?3",
    )?
    .execute(params![account.as_str(), keeper, alias])?;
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
    Ok(())
}

#[derive(Default)]
struct SplitFolders {
    keeper: HashSet<String>,
    alias: HashSet<String>,
    keeper_has_copy: bool,
    alias_has_copy: bool,
}

fn echo_folders(
    conn: &Connection,
    account: &AccountId,
    keeper: &str,
    alias: &str,
    action_floor: i64,
) -> Result<SplitFolders> {
    let placed = crate::outbox::placed_filing_copies(conn, account, keeper, alias, action_floor)?;
    let mut stmt = conn.prepare_cached(
        "SELECT c.folder, coalesce(c.source_message_id, c.message_id) IS ?3, v.mailbox IS NULL,
                c.mailbox, c.uidvalidity, c.uid
         FROM message_copies c
         LEFT JOIN mailbox_views v ON v.account_id = c.account_id AND v.mailbox = c.mailbox
         WHERE c.account_id = ?1 AND c.message_id IN (?2, ?3)",
    )?;
    let mut folders = SplitFolders::default();
    for row in stmt.query_map(params![account.as_str(), keeper, alias], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, bool>(1)?,
            row.get::<_, bool>(2)?,
            (
                row.get::<_, String>(3)?,
                row.get::<_, u32>(4)?,
                row.get::<_, u32>(5)?,
            ),
        ))
    })? {
        let (folder, on_alias, physical, uid) = row?;
        let (owned, has_copy) = if on_alias {
            (&mut folders.alias, &mut folders.alias_has_copy)
        } else {
            (&mut folders.keeper, &mut folders.keeper_has_copy)
        };
        *has_copy = true;
        // A move placed after the join contributes its destination at that
        // action, rather than giving the source the destination in advance.
        if physical && !placed.contains(&uid) {
            owned.insert(folder);
        }
    }
    Ok(folders)
}

/// Local filing edits describe their removed and added folders even before
/// a server UID has moved. Apply the edit to the side that owned the source.
fn route_folder_actions(
    conn: &Connection,
    account: &AccountId,
    keeper: &str,
    alias: &str,
    floor: i64,
    folders: &mut SplitFolders,
) -> Result<Vec<RoutedAction>> {
    if !super::copies::table_exists(conn, "local_action_messages")? {
        return Ok(Vec::new());
    }
    // Stores may have folder actions recorded before the destination was
    // kept explicitly. Their visible before/after fields still describe adds.
    let target = if crate::actions::filing_has_target(conn)? {
        "s.target_folder"
    } else {
        "NULL"
    };
    let mut stmt = conn.prepare_cached(&format!(
        "WITH affected(action_id) AS (
             SELECT action_id FROM local_folder_tombstones
             WHERE account_id = ?1 AND message_id = ?2 AND action_id > ?3
             UNION
             SELECT action_id FROM server_outbox
             WHERE account_id = ?1 AND message_id = ?2 AND action_id > ?3
               AND kind = 'move' AND state IN ('pending', 'held', 'done')
               AND source_message_id IN (?2, ?4)
         )
         SELECT a.id, s.folders, s.after_folders, coalesce({target}, (
             SELECT CASE WHEN min(o.target_folder) = max(o.target_folder)
                        THEN min(o.target_folder) END
             FROM server_outbox o WHERE o.action_id = a.id
                AND o.account_id = ?1 AND o.message_id = ?2 AND o.kind = 'move'
         ))
         FROM affected f JOIN local_actions a ON a.id = f.action_id
         JOIN local_action_messages s ON s.action_id = a.id AND s.message_id = ?2
         WHERE a.account_id = ?1 AND a.undone = 0 AND s.removed = 0
         ORDER BY a.id",
    ))?;
    let mut evidence = conn.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM local_folder_tombstones
                        WHERE account_id = ?1 AND message_id = ?2 AND action_id = ?3
                          AND folder = ?4 COLLATE NOCASE),
                coalesce(max(state IN ('pending', 'held', 'done')), 0),
                coalesce(max(source_restored), 0)
         FROM server_outbox WHERE account_id = ?1 AND message_id = ?2 AND action_id = ?3
           AND kind = 'move' AND source_folder = ?4 COLLATE NOCASE AND source_message_id = ?5",
    )?;
    let mut routed = Vec::new();
    for row in stmt.query_map(params![account.as_str(), keeper, floor, alias], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<String>>(3)?,
        ))
    })? {
        let (id, before, after, target) = row?;
        let before = split_field(&before);
        let after = split_field(&after);
        let mut assign =
            |source: &str, owned: &mut HashSet<String>| -> Result<Option<FilingUndo>> {
                let prior: Vec<_> = before
                    .iter()
                    .filter(|folder| owned.contains(*folder))
                    .cloned()
                    .collect();
                let mut removed = Vec::new();
                let mut moved = false;
                for folder in prior.iter().filter(|folder| !folder_in(&after, folder)) {
                    let (tombstoned, active, restored): (bool, bool, bool) = evidence.query_row(
                        params![account.as_str(), keeper, id, folder, source],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )?;
                    // One failed UID can clear the shared tombstone. The other
                    // source still has an undoable MOVE of its own.
                    if tombstoned || active {
                        moved = true;
                        if !restored {
                            removed.push(folder.clone());
                        }
                    }
                }
                if !moved {
                    return Ok(None);
                }
                owned.retain(|folder| !folder_in(&removed, folder));
                owned.extend(
                    after
                        .iter()
                        .filter(|folder| {
                            !folder_in(&before, folder)
                                || target
                                    .as_deref()
                                    .is_some_and(|target| target.eq_ignore_ascii_case(folder))
                        })
                        .cloned(),
                );
                let mut next: Vec<_> = after
                    .iter()
                    .filter(|folder| owned.contains(*folder))
                    .cloned()
                    .collect();
                next.extend(
                    prior
                        .iter()
                        .filter(|folder| !folder_in(&after, folder) && owned.contains(*folder))
                        .cloned(),
                );
                Ok(Some(FilingUndo {
                    before: join_tokens(&prior),
                    after: join_tokens(&next),
                    removed,
                }))
            };
        let keeper = assign(keeper, &mut folders.keeper)?;
        let alias = assign(alias, &mut folders.alias)?;
        if keeper.is_some() || alias.is_some() {
            routed.push(RoutedAction {
                id,
                keeper,
                alias,
                target,
            });
        }
    }
    Ok(routed)
}

fn folder_in(folders: &[String], name: &str) -> bool {
    folders
        .iter()
        .any(|folder| folder.eq_ignore_ascii_case(name))
}

struct FilingUndo {
    before: String,
    after: String,
    removed: Vec<String>,
}

impl FilingUndo {
    fn restore_tombstones(
        &self,
        conn: &Connection,
        account: &AccountId,
        action_id: i64,
        message_id: &str,
    ) -> Result<()> {
        let mut insert = conn.prepare_cached(
            "INSERT OR IGNORE INTO local_folder_tombstones (account_id, action_id, message_id, folder)
             VALUES (?1, ?2, ?3, ?4)",
        )?;
        for folder in &self.removed {
            insert.execute(params![account.as_str(), action_id, message_id, folder])?;
        }
        Ok(())
    }
}

struct RoutedAction {
    id: i64,
    keeper: Option<FilingUndo>,
    alias: Option<FilingUndo>,
    target: Option<String>,
}

impl RoutedAction {
    fn repoint(
        self,
        conn: &Connection,
        account: &AccountId,
        keeper: &str,
        alias: &str,
    ) -> Result<()> {
        conn.prepare_cached(
            "DELETE FROM local_action_aliases
             WHERE action_id = ?1 AND canonical_message_id = ?2 AND message_id = ?3",
        )?
        .execute(params![self.id, keeper, alias])?;
        if let Some(own) = &self.keeper {
            conn.prepare_cached(
                "UPDATE local_action_messages SET folders = ?3, after_folders = ?4
                 WHERE action_id = ?1 AND message_id = ?2",
            )?
            .execute(params![self.id, keeper, own.before, own.after])?;
            own.restore_tombstones(conn, account, self.id, keeper)?;
        }
        let Some(alias_undo) = self.alias else {
            return Ok(());
        };
        let Some(own) = self.keeper else {
            conn.prepare_cached(
                "UPDATE local_action_messages SET message_id = ?3, folders = ?4, after_folders = ?5
                 WHERE action_id = ?1 AND message_id = ?2",
            )?
            .execute(params![
                self.id,
                keeper,
                alias,
                alias_undo.before,
                alias_undo.after
            ])?;
            conn.prepare_cached(
                "UPDATE OR IGNORE local_folder_tombstones SET message_id = ?4
                 WHERE account_id = ?1 AND action_id = ?2 AND message_id = ?3",
            )?
            .execute(params![account.as_str(), self.id, keeper, alias])?;
            alias_undo.restore_tombstones(conn, account, self.id, alias)?;
            return Ok(());
        };
        alias_undo.restore_tombstones(conn, account, self.id, alias)?;

        // Ensure the optional destination column exists for older actions
        // before the recovered snapshot writes through the normal action code.
        if !crate::actions::filing_has_target(conn)? {
            crate::actions::ensure_action_schema(conn)?;
        }
        crate::actions::save_recovered_filing(
            conn,
            account,
            self.id,
            alias,
            alias_undo.before,
            alias_undo.after,
            self.target.as_deref(),
        )?;
        for folder in alias_undo.removed {
            if !folder_in(&own.removed, &folder) {
                conn.prepare_cached(
                    "DELETE FROM local_folder_tombstones
                     WHERE account_id = ?1 AND action_id = ?2 AND message_id = ?3 AND folder = ?4 COLLATE NOCASE",
                )?.execute(params![account.as_str(), self.id, keeper, folder])?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exhausting_the_header_walk_does_not_prove_the_parents_disjoint() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE messages (account_id TEXT, message_id TEXT, in_reply_to TEXT, references_header TEXT);
             CREATE TABLE message_aliases (account_id TEXT, message_id TEXT, canonical_message_id TEXT);
             CREATE TABLE pending_list_echoes (account_id TEXT, keeper_id TEXT, alias_id TEXT);
             CREATE TABLE list_echo_sources (account_id TEXT, message_id TEXT, in_reply_to TEXT, references_header TEXT);
             INSERT INTO messages VALUES ('a', 'root@x', NULL, '');",
        )
        .unwrap();
        let mut end = "root@x".to_string();
        for index in 0..=MAX_PARENT_IDS {
            let id = format!("parent-{index}@x");
            conn.execute(
                "INSERT INTO messages VALUES ('a', ?1, ?2, '')",
                params![id, end],
            )
            .unwrap();
            end = id;
        }
        let match_result = compatible(
            &conn,
            &AccountId("a".into()),
            ["sent@x", "echo@x"],
            vec![MessageId::new(end)],
            vec![MessageId::new("root@x")],
        )
        .unwrap();
        assert!(match_result.is_some_and(|dependencies| !dependencies.is_empty()));
    }

    #[test]
    fn an_older_snapshot_gets_new_columns_with_the_live_default() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE live (id TEXT PRIMARY KEY);
             CREATE TABLE backup AS SELECT id FROM live WHERE 0;
             INSERT INTO backup VALUES ('saved');
             ALTER TABLE live ADD COLUMN preview TEXT NOT NULL DEFAULT '';",
        )
        .unwrap();
        ensure_backup_columns(&conn, "backup", "live", "id, preview").unwrap();
        let preview: String = conn
            .query_row("SELECT preview FROM backup WHERE id = 'saved'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(preview, "");
    }
}
