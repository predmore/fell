//! Keep cached copies available for a verified return to their IMAP server.

use rusqlite::{Connection, params};

use crate::{AccountConfig, AccountId, Error, MessageId, Result, Store, outbox};

use super::{
    copies, find_stored, imap_binding_key, immediate_transaction, matches_imap_connection,
    read_meta, set_meta,
};

pub(super) fn bind(conn: &Connection, config: &AccountConfig) -> Result<()> {
    let login_key = imap_binding_key(config, "login");
    if read_meta(conn, &login_key)?.is_some_and(|login| login != config.username) {
        return Err(Error::Invalid(
            "This local mailbox belongs to a different IMAP login.".into(),
        ));
    }
    let endpoint_key = imap_binding_key(config, "endpoint");
    let previous = read_meta(conn, &endpoint_key)?;
    let endpoint = config.imap_endpoint_key();
    let managed = imap_binding_key(config, "namespaced");
    if previous.as_deref() != Some(&endpoint) || read_meta(conn, &managed)?.is_none() {
        park(conn, config, previous.as_deref())?;
        set_meta(conn, &managed, "1")?;
    }
    set_meta(conn, &login_key, &config.username)?;
    set_meta(conn, &endpoint_key, &endpoint)
}

impl Store {
    pub(crate) fn imap_server_matches(&self, config: &AccountConfig) -> Result<bool> {
        Ok(matches_imap_connection(&self.conn, config)?
            && read_meta(&self.conn, &imap_binding_key(config, "server"))?.as_deref()
                == Some(config.imap_endpoint_key().as_str()))
    }

    /// Bind the live session before reading a cursor or using an outbox UID.
    pub(crate) fn observe_imap_server(&self, config: &AccountConfig) -> Result<String> {
        let endpoint = config.imap_endpoint_key();
        let server_key = imap_binding_key(config, "server");
        if !matches_imap_connection(&self.conn, config)? {
            return Err(Error::Invalid(
                "The IMAP connection changed. Reopen the account.".into(),
            ));
        }
        if read_meta(&self.conn, &server_key)?.as_deref() == Some(&endpoint) {
            return Ok(endpoint);
        }
        let tx = immediate_transaction(&self.conn)?;
        if !matches_imap_connection(&tx, config)? {
            return Err(Error::Invalid(
                "The IMAP connection changed. Reopen the account.".into(),
            ));
        }
        // Binding a different endpoint already parked the live copies.
        // A greeting-derived key from an earlier build is still the current
        // endpoint. Leave its cursor and live copies in place.
        if read_meta(&tx, &server_key)?.is_none() {
            restore_copies(&tx, &config.id, &endpoint)?;
        }
        set_meta(&tx, &server_key, &endpoint)?;
        tx.commit()?;
        Ok(endpoint)
    }
}

const COPY_COLUMNS: &str = "account_id, mailbox, uidvalidity, uid, message_id, folder,
    modseq, seen, flagged, seen_handled, keywords";
const ORPHAN_COLUMNS: &str = "account_id, message_id, folder";
// NULL means there is no complete set of original Message-IDs for this
// removal. Keep the evidence with its parked row and server.
const ORPHAN_SOURCES: &str = "CASE WHEN p.sources_known THEN nullif((
    SELECT json_group_array(s.source_message_id) FROM copy_orphan_sources s
    WHERE s.account_id = p.account_id AND s.message_id = p.message_id AND s.folder = p.folder
), '[]') END";

fn ensure_parked_column(conn: &Connection, table: &str, column: &str, kind: &str) -> Result<()> {
    if !super::bodies::has_column(conn, table, column)? {
        conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"))?;
    }
    Ok(())
}

fn park_copies(conn: &Connection, id: &str, server: &str) -> Result<()> {
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS parked_message_copies AS
         SELECT '' AS server, {COPY_COLUMNS} FROM message_copies WHERE 0;
         CREATE INDEX IF NOT EXISTS parked_message_copies_server
             ON parked_message_copies(account_id, server);
         CREATE TABLE IF NOT EXISTS parked_copy_orphans AS
         SELECT '' AS server, {ORPHAN_COLUMNS} FROM copy_orphans WHERE 0;
         CREATE INDEX IF NOT EXISTS parked_copy_orphans_server
             ON parked_copy_orphans(account_id, server);"
    ))?;
    ensure_parked_column(conn, "parked_message_copies", "source_message_id", "TEXT")?;
    ensure_parked_column(conn, "parked_message_copies", "physical", "INTEGER")?;
    ensure_parked_column(conn, "parked_copy_orphans", "source_ids", "TEXT")?;
    conn.execute(
        &format!(
            "INSERT INTO parked_message_copies (server, {COPY_COLUMNS}, source_message_id, physical)
             SELECT ?2, {COPY_COLUMNS}, p.source_message_id, NOT EXISTS (
                 SELECT 1 FROM mailbox_views v WHERE v.account_id = p.account_id AND v.mailbox = p.mailbox
             ) FROM message_copies p WHERE p.account_id = ?1"
        ),
        params![id, server],
    )?;
    conn.execute(
        &format!(
            "INSERT INTO parked_copy_orphans (server, {ORPHAN_COLUMNS}, source_ids)
             SELECT ?2, {ORPHAN_COLUMNS}, {ORPHAN_SOURCES} FROM copy_orphans p WHERE p.account_id = ?1"
        ),
        params![id, server],
    )?;
    Ok(())
}

fn park(conn: &Connection, config: &AccountConfig, endpoint: Option<&str>) -> Result<()> {
    let id = &config.id;
    let key = imap_binding_key(config, "server");
    let server = read_meta(conn, &key)?.as_ref().and(endpoint);
    let account = AccountId(id.clone());
    if server.is_some() {
        let cursor = super::sync_cursor_on(conn, &account)?;
        outbox::endpoint::stamp_mailbox_epochs(conn, &account, cursor.as_ref())?;
    }
    outbox::hold_for_endpoint_change(conn, &account, endpoint, server)?;
    let has_unverified_copies = server.is_none()
        && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM message_copies WHERE account_id = ?1)",
            [id],
            |row| row.get::<_, bool>(0),
        )?;
    if server.is_some() || has_unverified_copies {
        park_copies(conn, id, server.unwrap_or("unverified"))?;
    }
    // Only live copies may be used by the reader, sync, or a new outbox row.
    conn.execute(
        "DELETE FROM meta WHERE key = ?1 OR key = 'cursor:' || ?2",
        params![key, id],
    )?;
    for table in [
        "message_copies",
        "copy_orphans",
        "local_flag_intent_copies",
        "server_draft_copies",
        "discarded_server_draft_copies",
        "server_draft_rescans",
        "mailbox_views",
    ] {
        conn.execute(&format!("DELETE FROM {table} WHERE account_id = ?1"), [id])?;
    }
    for table in ["messages", "message_aliases"] {
        conn.execute(
            &format!("UPDATE {table} SET remote_id = '' WHERE account_id = ?1 AND remote_id <> ''"),
            [id],
        )?;
    }
    conn.execute(
        "UPDATE message_bodies SET structure_copy = NULL WHERE account_id = ?1 AND structure_copy IS NOT NULL",
        [id],
    )?;
    Ok(())
}

/// The original may now have its own row or a different keeper. Old
/// parked rows carry only their previous owner.
fn restored_owner(source: &str) -> String {
    format!(
        "coalesce(
            (SELECT src.message_id FROM messages src
             WHERE src.account_id = p.account_id AND src.message_id = {source}),
            (SELECT a.canonical_message_id FROM message_aliases a
             WHERE a.account_id = p.account_id AND a.message_id = {source}),
            (SELECT a.canonical_message_id FROM message_aliases a
             WHERE a.account_id = p.account_id AND a.message_id = p.message_id),
            p.message_id
        )"
    )
}

fn restore_copies(conn: &Connection, id: &str, server: &str) -> Result<()> {
    if copies::table_exists(conn, "parked_message_copies")? {
        ensure_parked_column(conn, "parked_message_copies", "source_message_id", "TEXT")?;
        ensure_parked_column(conn, "parked_message_copies", "physical", "INTEGER")?;
        let owner = restored_owner("p.source_message_id");
        conn.execute(
            &format!(
                "INSERT OR IGNORE INTO message_copies ({COPY_COLUMNS}, source_message_id)
                 SELECT p.account_id, p.mailbox, p.uidvalidity, p.uid, m.message_id, p.folder,
                        p.modseq, p.seen, p.flagged, p.seen_handled, p.keywords, p.source_message_id
                 FROM parked_message_copies p CROSS JOIN messages m
                   ON m.account_id = p.account_id AND m.message_id = {owner}
                 WHERE p.account_id = ?1 AND p.server = ?2"
            ),
            params![id, server],
        )?;
        restore_reassigned_folders(conn, &AccountId(id.into()), server)?;
        conn.execute(
            "DELETE FROM parked_message_copies WHERE account_id = ?1 AND server = ?2",
            params![id, server],
        )?;
    }
    restore_orphans(conn, id, server)
}

fn restore_reassigned_folders(conn: &Connection, account: &AccountId, server: &str) -> Result<()> {
    // A split while the copies were parked could only place folders from
    // the saved headers. A later physical copy can prove another folder.
    let reassigned: Vec<(String, String)> = conn
        .prepare_cached(
            "SELECT DISTINCT c.message_id, c.folder
             FROM parked_message_copies p CROSS JOIN message_copies c
                ON c.account_id = p.account_id AND c.mailbox = p.mailbox
                AND c.uidvalidity = p.uidvalidity AND c.uid = p.uid
             LEFT JOIN message_aliases a ON a.account_id = p.account_id AND a.message_id = p.message_id
             WHERE p.account_id = ?1 AND p.server = ?2 AND p.physical
               AND p.source_message_id != p.message_id
               AND c.message_id != coalesce(a.canonical_message_id, p.message_id)
               AND c.source_message_id = p.source_message_id AND c.folder = p.folder",
        )?
        .query_map(params![account.as_str(), server], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (id, folder) in reassigned {
        if let Some((stored, _)) = find_stored(conn, account, &MessageId(id))? {
            copies::add_physical_folder(conn, account, &stored, &folder)?;
        }
    }
    Ok(())
}

fn restore_orphans(conn: &Connection, id: &str, server: &str) -> Result<()> {
    if !copies::table_exists(conn, "parked_copy_orphans")? {
        return Ok(());
    }
    ensure_parked_column(conn, "parked_copy_orphans", "source_ids", "TEXT")?;
    // A known source follows its current owner, just like a returning UID.
    // The left join retains one unknown contribution for each legacy row.
    let owner = restored_owner("s.value");
    let returning = format!(
        "WITH returning_orphans AS (
             SELECT p.account_id, m.message_id, p.folder, s.value AS source_id
             FROM parked_copy_orphans p LEFT JOIN json_each(p.source_ids) s ON true
             CROSS JOIN messages m ON m.account_id = p.account_id AND m.message_id = {owner}
             WHERE p.account_id = ?1 AND p.server = ?2
         )"
    );
    conn.execute(
        &format!(
            "{returning}
             INSERT INTO copy_orphans (account_id, message_id, folder, sources_known)
             SELECT account_id, message_id, folder, min(source_id IS NOT NULL)
             FROM returning_orphans GROUP BY account_id, message_id, folder
             ON CONFLICT (account_id, message_id, folder) DO UPDATE SET
                 sources_known = copy_orphans.sources_known AND excluded.sources_known"
        ),
        params![id, server],
    )?;
    conn.execute(
        &format!(
            "{returning}
             INSERT OR IGNORE INTO copy_orphan_sources (account_id, message_id, folder, source_message_id)
             SELECT p.account_id, p.message_id, p.folder, p.source_id
             FROM returning_orphans p CROSS JOIN copy_orphans o
               ON o.account_id = p.account_id AND o.message_id = p.message_id AND o.folder = p.folder
             WHERE o.sources_known AND p.source_id IS NOT NULL"
        ),
        params![id, server],
    )?;
    conn.execute(
        "DELETE FROM parked_copy_orphans WHERE account_id = ?1 AND server = ?2",
        params![id, server],
    )?;
    Ok(())
}
