//! Keep cached copies available for a verified return to their IMAP server.

use rusqlite::{Connection, params};

use crate::{AccountConfig, AccountId, Error, Result, Store, outbox};

use super::{
    imap_binding_key, immediate_transaction, matches_imap_connection, read_meta, set_meta,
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

fn ensure_parked_column(conn: &Connection, table: &str, column: &str) -> Result<()> {
    if !super::bodies::has_column(conn, table, column)? {
        conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT"))?;
    }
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
        let server = server.unwrap_or("unverified");
        for (table, columns, evidence, value) in [
            (
                "message_copies",
                COPY_COLUMNS,
                "source_message_id",
                "p.source_message_id",
            ),
            ("copy_orphans", ORPHAN_COLUMNS, "source_ids", ORPHAN_SOURCES),
        ] {
            conn.execute_batch(&format!(
                "CREATE TABLE IF NOT EXISTS parked_{table} AS
                 SELECT '' AS server, {columns}, CAST(NULL AS TEXT) AS {evidence} FROM {table} WHERE 0;
                 CREATE INDEX IF NOT EXISTS parked_{table}_server ON parked_{table}(account_id, server);"
            ))?;
            ensure_parked_column(conn, &format!("parked_{table}"), evidence)?;
            conn.execute(
                &format!(
                    "INSERT INTO parked_{table} (server, {columns}, {evidence})
                          SELECT ?2, {columns}, {value} FROM {table} p WHERE account_id = ?1"
                ),
                params![id, server],
            )?;
        }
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

fn restore_copies(conn: &Connection, id: &str, server: &str) -> Result<()> {
    if super::copies::table_exists(conn, "parked_message_copies")? {
        ensure_parked_column(conn, "parked_message_copies", "source_message_id")?;
        // The original may now have its own row or a different keeper. Old
        // parked copies only carry their previous owner.
        conn.execute(
            &format!(
                "INSERT OR IGNORE INTO message_copies ({COPY_COLUMNS}, source_message_id)
                 SELECT p.account_id, p.mailbox, p.uidvalidity, p.uid, m.message_id, p.folder,
                        p.modseq, p.seen, p.flagged, p.seen_handled, p.keywords, p.source_message_id
                 FROM parked_message_copies p CROSS JOIN messages m
                   ON m.account_id = p.account_id AND m.message_id = coalesce(
                        (SELECT src.message_id FROM messages src
                         WHERE src.account_id = p.account_id AND src.message_id = p.source_message_id),
                        (SELECT a.canonical_message_id FROM message_aliases a
                         WHERE a.account_id = p.account_id AND a.message_id = p.source_message_id),
                        (SELECT a.canonical_message_id FROM message_aliases a
                         WHERE a.account_id = p.account_id AND a.message_id = p.message_id),
                        p.message_id
                   )
                 WHERE p.account_id = ?1 AND p.server = ?2"
            ),
            params![id, server],
        )?;
        conn.execute(
            "DELETE FROM parked_message_copies WHERE account_id = ?1 AND server = ?2",
            params![id, server],
        )?;
    }
    restore_orphans(conn, id, server)
}

fn restore_orphans(conn: &Connection, id: &str, server: &str) -> Result<()> {
    if !super::copies::table_exists(conn, "parked_copy_orphans")? {
        return Ok(());
    }
    ensure_parked_column(conn, "parked_copy_orphans", "source_ids")?;
    // A merge on the intervening server can combine pending removals.
    // Every constituent must have a known source to permit partial settle.
    conn.execute(
        "UPDATE parked_copy_orphans AS p SET message_id = (
             SELECT canonical_message_id FROM message_aliases a
             WHERE a.account_id = p.account_id AND a.message_id = p.message_id
         ) WHERE account_id = ?1 AND server = ?2 AND EXISTS (
             SELECT 1 FROM message_aliases a WHERE a.account_id = p.account_id AND a.message_id = p.message_id
         )",
        params![id, server],
    )?;
    conn.execute(
        "INSERT INTO copy_orphans (account_id, message_id, folder, sources_known)
         SELECT p.account_id, p.message_id, p.folder, min(p.source_ids IS NOT NULL)
         FROM parked_copy_orphans p CROSS JOIN messages m
           ON m.account_id = p.account_id AND m.message_id = p.message_id
         WHERE p.account_id = ?1 AND p.server = ?2
         GROUP BY p.account_id, p.message_id, p.folder
         ON CONFLICT (account_id, message_id, folder) DO UPDATE SET
             sources_known = copy_orphans.sources_known AND excluded.sources_known",
        params![id, server],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO copy_orphan_sources (account_id, message_id, folder, source_message_id)
         SELECT p.account_id, p.message_id, p.folder, s.value
         FROM parked_copy_orphans p CROSS JOIN copy_orphans o
           ON o.account_id = p.account_id AND o.message_id = p.message_id AND o.folder = p.folder
         CROSS JOIN json_each(p.source_ids) s
         WHERE p.account_id = ?1 AND p.server = ?2 AND o.sources_known",
        params![id, server],
    )?;
    conn.execute(
        "DELETE FROM parked_copy_orphans WHERE account_id = ?1 AND server = ?2",
        params![id, server],
    )?;
    Ok(())
}
