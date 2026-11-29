use rusqlite::{Connection, OptionalExtension, params};

use super::{ARRIVAL_COLS, Store, bodies, map_arrival};
use crate::search::{sync_terms, terms_for_indexed};
use crate::{Message, Result};

const CURSOR: &str = "html_keyword_bodies_v1";
const BATCH: i64 = 8;

// These triggers cover bodies restored by undo, fetched to fill a gap, or
// changed while the migration's cursor was already past the message.
pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS html_keyword_pending (
    account_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    PRIMARY KEY (account_id, message_id)
) WITHOUT ROWID;

CREATE TRIGGER IF NOT EXISTS html_keyword_body_ai AFTER INSERT ON message_bodies
WHEN new.html IS NOT NULL AND new.plain IS NULL
 AND EXISTS (SELECT 1 FROM messages m
             WHERE m.account_id = new.account_id AND m.message_id = new.message_id
               AND m.keyword_body IS NULL) BEGIN
    INSERT INTO html_keyword_pending VALUES (new.account_id, new.message_id)
    ON CONFLICT(account_id, message_id) DO NOTHING;
END;

CREATE TRIGGER IF NOT EXISTS html_keyword_body_au AFTER UPDATE OF html, plain ON message_bodies
WHEN new.html IS NOT NULL AND new.plain IS NULL
 AND (old.html IS NOT new.html OR old.plain IS NOT new.plain) BEGIN
    INSERT INTO html_keyword_pending VALUES (new.account_id, new.message_id)
    ON CONFLICT(account_id, message_id) DO NOTHING;
END;

-- An FTS trigger can move a row behind the cursor if newer mail was
-- deleted. While the scan runs, also queue HTML for those FTS rewrites.
CREATE TRIGGER IF NOT EXISTS html_keyword_message_au AFTER UPDATE OF
    subject, from_name, from_email, body_text, snippet, keyword_body, to_line, cc_line, bcc_line
ON messages
WHEN new.keyword_body IS NULL AND
     (old.body_text IS NOT new.body_text OR old.snippet IS NOT new.snippet
      OR old.keyword_body IS NOT NULL
      OR NOT EXISTS (SELECT 1 FROM meta WHERE key = 'html_keyword_bodies_v1' AND value = '-1'))
 AND EXISTS (SELECT 1 FROM message_bodies b
             WHERE b.account_id = new.account_id AND b.message_id = new.message_id
               AND b.html IS NOT NULL AND b.plain IS NULL) BEGIN
    INSERT INTO html_keyword_pending VALUES (new.account_id, new.message_id)
    ON CONFLICT(account_id, message_id) DO NOTHING;
END;

CREATE TRIGGER IF NOT EXISTS html_keyword_message_ad AFTER DELETE ON messages BEGIN
    DELETE FROM html_keyword_pending
    WHERE account_id = old.account_id AND message_id = old.message_id;
END;
";

pub(super) fn for_message(message: &Message) -> Option<String> {
    let parts = message.parts.as_ref()?;
    let html = parts.html.as_deref().filter(|_| parts.plain.is_none())?;
    from_html(html, message.body_text.as_deref(), &message.snippet)
}

fn from_html(html: &str, body: Option<&str>, snippet: &str) -> Option<String> {
    use mail_parser::decoders::html::html_to_text;

    // A list echo can supply supplemental HTML for a different stored
    // body. Only replace the index when this is the source of its text.
    let flat = html_to_text(html);
    if let Some(body) = body
        && !same_text(body, &flat)
    {
        let (part, decoded) = canonical_html_part(html, body, &flat)?;
        return with_block_spacing(part, &decoded, body);
    }
    if body.is_none() && snippet != crate::imap::rfc822::snippet(&flat) {
        let preview = crate::imap::html_snippet_text(html)?;
        if snippet != crate::imap::cap_snippet(&preview) {
            return None;
        }
    }
    with_block_spacing(html, &flat, body.unwrap_or(snippet))
}

fn canonical_html_part<'a>(html: &'a str, body: &str, flat: &str) -> Option<(&'a str, String)> {
    // Sync stores the first textual MIME body, while the cached HTML joins
    // the reader's parts on newlines. Verify a prefix ending at a possible
    // join before using its markup. Later parts must stay out of the index.
    let mut decoded = non_whitespace(flat);
    let mut canonical_count = 0;
    for ch in non_whitespace(body) {
        if decoded.next() != Some(ch) {
            return None;
        }
        canonical_count += 1;
    }
    if canonical_count == 0 {
        return None;
    }

    use mail_parser::decoders::html::html_to_text;
    let ends: Vec<_> = html.match_indices('\n').map(|(at, _)| at).collect();
    let index = ends.partition_point(|&end| {
        let prefix = html_to_text(&html[..end]);
        non_whitespace(&prefix).count() < canonical_count
    });
    let part = &html[..*ends.get(index)?];
    let decoded = html_to_text(part);
    same_text(body, &decoded).then_some((part, decoded))
}

/// The foreground fetch already decoded this HTML into the canonical body.
pub(super) fn from_decoded_body(html: &str, body: &str) -> Option<String> {
    with_block_spacing(html, body, body)
}

fn with_block_spacing(html: &str, flat: &str, indexed: &str) -> Option<String> {
    let spaced = mail_parser::decoders::html::html_to_text(&space_blocks(html)?);
    // The renderer can omit preheaders and add alt text or list markers.
    // Keep the mail decoder's characters and only use the inserted spacing.
    (same_text(flat, &spaced) && !indexed.split_whitespace().eq(spaced.split_whitespace()))
        .then_some(spaced)
}

fn same_text(left: &str, right: &str) -> bool {
    left == right || non_whitespace(left).eq(non_whitespace(right))
}

fn non_whitespace(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().filter(|ch| !ch.is_whitespace())
}

/// Give the decoder an explicit break after each block tag. It can ignore
/// whitespace between adjacent tags. Leave inline markup alone.
fn space_blocks(html: &str) -> Option<String> {
    let mut spaced = String::new();
    let mut at = 0;
    let mut from = 0;
    let mut hidden = [false; 4];
    while let Some(offset) = html[at..].find('<') {
        at += offset + 1;
        let rest = &html[at..];
        if let Some(comment) = rest.strip_prefix("!--") {
            let Some(end) = comment.find("-->") else {
                break;
            };
            at += end + 6;
            continue;
        }
        let closing = rest.starts_with('/');
        let name = rest.strip_prefix('/').unwrap_or(rest);
        let len = name
            .bytes()
            .take_while(|byte| !matches!(byte, b'<' | b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n'))
            .count();
        if len == 0 || !name.as_bytes()[0].is_ascii_alphabetic() {
            continue;
        }
        let name = &name[..len];
        // Match the mail decoder, which ends a tag on the first angle
        // bracket even in malformed attributes. A new '<' starts over.
        let Some(end) = rest.find(['<', '>']) else {
            break;
        };
        at += end;
        if html.as_bytes()[at] == b'<' {
            continue;
        }
        at += 1;
        if let Some(element) = ["head", "script", "style", "template"]
            .iter()
            .position(|tag| name.eq_ignore_ascii_case(tag))
        {
            hidden[element] = !closing;
            continue;
        }
        if !hidden.contains(&true) && BLOCK_TAGS.iter().any(|tag| name.eq_ignore_ascii_case(tag)) {
            spaced.push_str(&html[from..at]);
            spaced.push_str("<br>");
            from = at;
        }
    }
    (from != 0).then(|| {
        spaced.push_str(&html[from..]);
        spaced
    })
}

const BLOCK_TAGS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "br",
    "caption",
    "center",
    "dd",
    "details",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "li",
    "main",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "summary",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "tr",
    "ul",
];

pub(super) fn fts_rebuilt(conn: &Connection, has_messages: bool) -> Result<()> {
    if has_messages {
        // A rebuild can reassign row IDs. Restart an unfinished scan.
        conn.execute(
            "DELETE FROM meta WHERE key = ?1 AND CAST(value AS INTEGER) >= 0",
            [CURSOR],
        )?;
    } else {
        // New stores have no legacy mail to scan.
        conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, -1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [CURSOR],
        )?;
    }
    Ok(())
}

fn progress(conn: &Connection) -> Result<i64> {
    Ok(conn
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM meta WHERE key = ?1",
            [CURSOR],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

struct Candidate {
    fts_id: Option<i64>,
    account: String,
    message: String,
    body: Option<String>,
    snippet: String,
    stamp: Option<Vec<u8>>,
    replacement: Option<String>,
}

pub(super) fn maintain(store: &Store) -> Result<bool> {
    let conn = &store.conn;
    let cursor = progress(conn)?;
    let (next, candidates) = read_batch(conn, cursor)?;
    if next == cursor && candidates.is_empty() {
        return Ok(false);
    }
    let tx = store.begin_sync_write()?;
    if progress(&tx)? != cursor {
        return Ok(true);
    }
    for candidate in candidates {
        apply(&tx, &candidate)?;
    }
    if cursor != next {
        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![CURSOR, next],
        )?;
    }
    tx.commit()?;
    Ok(true)
}

fn read_batch(conn: &Connection, cursor: i64) -> Result<(i64, Vec<Candidate>)> {
    // Scan at most BATCH FTS row IDs, even when no mail in the batch has
    // HTML. Existing FTS rows have their own IDs, separate from messages.
    let source = if cursor >= 0 {
        "SELECT rowid, account_id, message_id FROM messages_fts WHERE rowid > ?2 ORDER BY rowid LIMIT ?1"
    } else {
        "SELECT NULL AS rowid, account_id, message_id FROM html_keyword_pending
         WHERE ?2 < 0 ORDER BY account_id, message_id LIMIT ?1"
    };
    let mut stmt = conn.prepare_cached(&format!(
        "WITH batch AS MATERIALIZED ({source})
         SELECT batch.rowid, batch.account_id, batch.message_id,
                m.body_text, m.snippet, s.stamp, b.codec, b.html
         FROM batch
         LEFT JOIN messages m USING (account_id, message_id)
         LEFT JOIN message_bodies b ON b.account_id = m.account_id AND b.message_id = m.message_id
              AND b.plain IS NULL AND m.keyword_body IS NULL
         LEFT JOIN message_body_stamps s ON s.account_id = b.account_id AND s.message_id = b.message_id
         ORDER BY batch.rowid"
    ))?;
    let mut rows = stmt.query(params![BATCH, cursor])?;
    let mut next = -1;
    let mut candidates = Vec::new();
    while let Some(row) = rows.next()? {
        let fts_id: Option<i64> = row.get(0)?;
        if let Some(fts_id) = fts_id {
            next = fts_id;
        }
        let html: Option<Vec<u8>> = row.get(7)?;
        if html.is_none() && cursor >= 0 {
            continue;
        }
        let account = row.get(1)?;
        let message = row.get(2)?;
        let body: Option<String> = row.get(3)?;
        let snippet: Option<String> = row.get(4)?;
        let stamp = row.get(5)?;
        let replacement = if let (Some(html), Some(snippet)) = (html, snippet.as_deref()) {
            let codec: i64 = row.get(6)?;
            (codec == bodies::CODEC_DEFLATE)
                .then(|| bodies::decompress(&html).ok())
                .flatten()
                .and_then(|html| from_html(&html, body.as_deref(), snippet))
        } else {
            None
        };
        // Pending bodies are exceptional, for example an undo after the
        // scan. Resolve their FTS IDs on the read side as well.
        let fts_id = match (fts_id, &replacement) {
            (None, Some(_)) => conn
                .prepare_cached(
                    "SELECT rowid FROM messages_fts
                     WHERE account_id = ?1 AND message_id = ?2 LIMIT 1",
                )?
                .query_row(params![account, message], |row| row.get(0))
                .optional()?,
            (fts_id, _) => fts_id,
        };
        candidates.push(Candidate {
            fts_id,
            account,
            message,
            body,
            snippet: snippet.unwrap_or_default(),
            stamp,
            replacement,
        });
    }
    Ok((next, candidates))
}

fn apply(conn: &Connection, candidate: &Candidate) -> Result<()> {
    let Candidate {
        fts_id,
        account,
        message,
        body,
        snippet,
        stamp,
        replacement,
    } = candidate;
    // A concurrent fetch or undo can change the source after decoding. The
    // stamps and canonical text identify the input; keep the new work queued.
    let unchanged: bool = conn
        .prepare_cached(
            "SELECT EXISTS(
            SELECT 1 FROM messages m
            LEFT JOIN message_bodies b USING (account_id, message_id)
            LEFT JOIN message_body_stamps s USING (account_id, message_id)
            WHERE m.account_id = ?1 AND m.message_id = ?2 AND m.body_text IS ?3 AND m.snippet = ?4
             AND (CASE WHEN b.plain IS NULL AND m.keyword_body IS NULL THEN s.stamp END) IS ?5
         )",
        )?
        .query_row(params![account, message, body, snippet, stamp], |row| {
            row.get(0)
        })?;
    if !unchanged {
        // The sweep can move past a stale candidate even when only a body
        // header changed. Requeue HTML that still needs indexing.
        conn.prepare_cached(
            "INSERT INTO html_keyword_pending
             SELECT m.account_id, m.message_id
             FROM messages m JOIN message_bodies b USING (account_id, message_id)
             WHERE m.account_id = ?1 AND m.message_id = ?2 AND m.keyword_body IS NULL
               AND b.html IS NOT NULL AND b.plain IS NULL
             ON CONFLICT(account_id, message_id) DO NOTHING",
        )?
        .execute(params![account, message])?;
        conn.prepare_cached(
            "DELETE FROM html_keyword_pending WHERE account_id = ?1 AND message_id = ?2
             AND NOT EXISTS (SELECT 1 FROM messages WHERE account_id = ?1 AND message_id = ?2)",
        )?
        .execute(params![account, message])?;
        return Ok(());
    }
    if let (Some(replacement), Some(fts_id)) = (replacement, fts_id) {
        let updated = conn
            .prepare_cached(
                "UPDATE messages_fts SET body = ?1
                 WHERE rowid = ?2 AND account_id = ?3 AND message_id = ?4",
            )?
            .execute(params![replacement, fts_id, account, message])?;
        if updated == 0 {
            // A normal write moved the FTS row after the snapshot. Retry
            // from the queue without scanning for the new ID under a lock.
            conn.prepare_cached(
                "INSERT INTO html_keyword_pending VALUES (?1, ?2)
                 ON CONFLICT(account_id, message_id) DO NOTHING",
            )?
            .execute(params![account, message])?;
            return Ok(());
        }
        let stored = conn.prepare_cached(&format!(
            "SELECT {ARRIVAL_COLS} FROM messages m WHERE m.account_id = ?1 AND m.message_id = ?2"
        ))?.query_row(params![account, message], map_arrival)?;
        // This field alone has no FTS trigger. The update above uses the
        // scan's FTS row ID, so reindexing doesn't scan the table per message.
        conn.prepare_cached(
            "UPDATE messages SET keyword_body = ?3 WHERE account_id = ?1 AND message_id = ?2",
        )?
        .execute(params![account, message, replacement])?;
        let old = terms_for_indexed(stored.indexed_text(&stored.body));
        let new = terms_for_indexed(stored.indexed_text(replacement));
        sync_terms(conn, account, &old, &new)?;
    }
    conn.prepare_cached(
        "DELETE FROM html_keyword_pending WHERE account_id = ?1 AND message_id = ?2",
    )?
    .execute(params![account, message])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::{account, msg};
    use crate::store::{
        DROP_FTS_TRIGGERS, FTS_TRIGGERS, immediate_transaction, insert_new, message_fingerprint,
    };

    fn html_message(id: &str) -> Message {
        let html = "<h1>Quasar</h1><p>Junction report</p>";
        let flat = mail_parser::decoders::html::html_to_text(html);
        assert!(flat.contains("QuasarJunction"));
        let mut message = msg(id, None, None, "Field notes", &flat);
        message.snippet = "Quasar Junction report".into();
        message.parts = Some(crate::MessageParts {
            html: Some(html.into()),
            ..Default::default()
        });
        message
    }

    fn hits(store: &Store, phrase: &str) -> i64 {
        // Query the postings directly, since public search can apply spelling
        // correction when the original phrase produces no hits.
        store
            .conn
            .query_row(
                "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH ?1",
                [crate::search::fts5_phrase(phrase)],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn frequency(store: &Store, term: &str) -> Option<i64> {
        store
            .conn
            .query_row(
                "SELECT df FROM search_terms WHERE account_id = 'a1' AND term = ?1",
                [term],
                |row| row.get(0),
            )
            .optional()
            .unwrap()
    }

    #[test]
    fn html_keyword_spacing_keeps_adjacent_block_tokens_apart() {
        let html = "<h1>Quasar</h1><p>Junction report</p>";
        let flat = mail_parser::decoders::html::html_to_text(html);
        assert!(flat.contains("QuasarJunction"));
        let spaced = from_html(html, Some(&flat), "").unwrap();
        assert_eq!(
            spaced.split_whitespace().collect::<Vec<_>>(),
            ["Quasar", "Junction", "report"],
        );
    }

    #[test]
    fn html_keyword_spacing_preserves_hidden_text_and_inline_words() {
        let html = r#"<div style="display:none">Order 88213 shipped</div>
            <h1 title=">">Quasar<img alt="brand"></h1><!-- <h2> -->
            <p>Junction re<b>port</b></p>"#
            .replace("\n            ", "");
        let flat = mail_parser::decoders::html::html_to_text(&html);
        let spaced = from_html(&html, Some(&flat), "").unwrap();
        assert_eq!(
            spaced
                .split(|ch: char| !ch.is_alphanumeric())
                .filter(|token| !token.is_empty())
                .collect::<Vec<_>>(),
            ["Order", "88213", "shipped", "Quasar", "Junction", "report"],
        );
        assert!(same_text(&flat, &spaced));
    }

    #[test]
    fn html_keyword_spacing_leaves_words_intact_around_malformed_and_hidden_markup() {
        let html = r#"<div title=don't>Order</div><p>Can't track your ship<b>ment</b></p>
            <p>Ship<script>"<div>unused</div>"</script>ment.</p><p>Ship<p.class>ment!</p>"#;
        let flat = mail_parser::decoders::html::html_to_text(html);
        let spaced = from_html(html, Some(&flat), "").unwrap();
        assert_eq!(
            spaced.split_whitespace().collect::<Vec<_>>(),
            [
                "Order",
                "Can't",
                "track",
                "your",
                "shipment",
                "Shipment.",
                "Shipment!"
            ],
        );
    }

    #[test]
    fn html_keyword_boundaries_apply_on_insert_and_follow_body_replacement() {
        let store = Store::open_in_memory().unwrap();
        store.upsert_account(&account()).unwrap();
        let mut mail = html_message("fresh@x");
        store.upsert_message(&mail).unwrap();
        assert_eq!(hits(&store, "quasar"), 1);
        assert_eq!(hits(&store, "junction"), 1);
        assert_eq!(hits(&store, "quasarjunction"), 0);
        assert_eq!(frequency(&store, "junction"), Some(1));
        assert_eq!(frequency(&store, "quasarjunction"), None);
        let suggestion = store.search(&mail.account_id, "junciton").unwrap();
        assert_eq!(suggestion.did_you_mean.as_deref(), Some("junction"));
        assert_eq!(suggestion.hits.len(), 1);

        mail.parts.as_mut().unwrap().plain = Some("observatory".into());
        mail.body_text = Some("observatory".into());
        mail.snippet = "observatory".into();
        store.upsert_message(&mail).unwrap();
        while store.maintain_html_keywords().unwrap() {}
        assert_eq!(hits(&store, "quasar"), 0);
        assert_eq!(frequency(&store, "junction"), None);
        assert_eq!(hits(&store, "observatory"), 1);
    }

    #[test]
    fn html_keyword_boundaries_survive_legacy_fts_trigger_upgrade() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mail.sqlite");
        let account = account();
        let legacy = html_message("legacy@x");
        {
            let store = Store::open(&path).unwrap();
            store.upsert_account(&account).unwrap();
            store.conn.execute_batch(DROP_FTS_TRIGGERS).unwrap();
            store
                .conn
                .execute_batch(&FTS_TRIGGERS.replace(
                    "COALESCE(new.keyword_body, new.body_text, new.snippet)",
                    "COALESCE(new.body_text, new.snippet)",
                ))
                .unwrap();
            insert_new(
                &store.conn,
                &legacy,
                &message_fingerprint(&legacy),
                None,
                None,
            )
            .unwrap();
            assert_eq!(hits(&store, "junction"), 0);
            assert_eq!(hits(&store, "quasarjunction"), 1);
        }

        let store = Store::open(&path).unwrap();
        store
            .apply_delta(
                &account.id,
                &crate::MailboxDelta {
                    messages: vec![html_message("synced@x")],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            hits(&store, "junction"),
            1,
            "sync uses the upgraded insert trigger"
        );
        while store.maintain_html_keywords().unwrap() {}
        assert_eq!(hits(&store, "junction"), 2);

        store
            .conn
            .execute(
                "UPDATE messages SET snippet = 'Updated preview' WHERE message_id = ?1",
                [legacy.headers.message_id.as_str()],
            )
            .unwrap();
        assert_eq!(
            hits(&store, "junction"),
            2,
            "the update trigger keeps repaired keywords"
        );
        assert_eq!(hits(&store, "quasarjunction"), 0);
    }

    #[test]
    fn html_keyword_resync_keeps_a_repaired_body_when_parts_are_omitted() {
        let store = Store::open_in_memory().unwrap();
        let account = account();
        store.upsert_account(&account).unwrap();
        let mut mail = html_message("resynced@x");
        insert_new(&store.conn, &mail, &message_fingerprint(&mail), None, None).unwrap();
        while store.maintain_html_keywords().unwrap() {}
        assert_eq!(hits(&store, "junction"), 1);

        mail.parts = None;
        mail.headers.subject = "Updated field notes".into();
        store
            .apply_delta(
                &account.id,
                &crate::MailboxDelta {
                    messages: vec![mail],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(hits(&store, "junction"), 1);
        assert_eq!(hits(&store, "quasarjunction"), 0);
        assert_eq!(frequency(&store, "junction"), Some(1));
    }

    #[test]
    fn html_keyword_backfill_rejects_replaced_html_with_the_same_text() {
        let store = Store::open_in_memory().unwrap();
        let account = account();
        store.upsert_account(&account).unwrap();
        let mail = html_message("replaced@x");
        insert_new(&store.conn, &mail, &message_fingerprint(&mail), None, None).unwrap();
        let (_, candidates) = read_batch(&store.conn, -1).unwrap();
        let [stale] = candidates.as_slice() else {
            panic!("expected one pending HTML candidate");
        };
        assert!(stale.replacement.is_some());

        // Another writer accepts different markup whose flattened text is
        // unchanged, while the backfill is between decoding and writing.
        let html = "<p>QuasarJunction report</p>";
        let parts = crate::MessageParts {
            html: Some(html.into()),
            ..Default::default()
        };
        assert!(same_text(
            mail.body_text.as_deref().unwrap(),
            &mail_parser::decoders::html::html_to_text(html),
        ));
        bodies::write(
            &store.conn,
            &account.id,
            "replaced@x",
            &bodies::StoredParts::new(&parts),
            bodies::Write::Replace,
        )
        .unwrap();

        apply(&store.conn, stale).unwrap();
        assert_eq!(hits(&store, "junction"), 0);
        assert_eq!(hits(&store, "quasarjunction"), 1);
        assert!(
            store.maintain_html_keywords().unwrap(),
            "retry the new HTML"
        );
        assert!(!store.maintain_html_keywords().unwrap());
        assert_eq!(hits(&store, "junction"), 0);
        assert_eq!(hits(&store, "quasarjunction"), 1);
    }

    #[test]
    fn html_keyword_spacing_uses_the_canonical_part_of_joined_html() {
        let raw = concat!(
            "From: survey@example.test\r\nSubject: Field notes\r\nMessage-ID: <multipart@x>\r\n",
            "Content-Type: multipart/mixed; boundary=parts\r\n\r\n",
            "--parts\r\nContent-Type: text/html\r\n\r\n",
            "<h1>Quasar</h1><p>Junction</p>\r\n",
            "--parts\r\nContent-Type: text/html\r\n\r\n",
            "<p>Footer</p>\r\n--parts--\r\n",
        );
        let account = account();
        let mail =
            crate::imap::to_message(&account.id, "INBOX", "INBOX", 7, 1, &[], raw.as_bytes());
        assert_eq!(mail.body_text.as_deref().unwrap().trim(), "QuasarJunction");
        assert!(
            mail.parts
                .as_ref()
                .unwrap()
                .html
                .as_ref()
                .unwrap()
                .contains("Footer")
        );

        for legacy in [false, true] {
            let store = Store::open_in_memory().unwrap();
            store.upsert_account(&account).unwrap();
            if legacy {
                insert_new(&store.conn, &mail, &message_fingerprint(&mail), None, None).unwrap();
                while store.maintain_html_keywords().unwrap() {}
            } else {
                store.upsert_message(&mail).unwrap();
            }
            assert_eq!(hits(&store, "quasar"), 1, "legacy={legacy}");
            assert_eq!(hits(&store, "junction"), 1);
            assert_eq!(hits(&store, "quasarjunction"), 0);
            assert_eq!(
                hits(&store, "footer"),
                0,
                "only the canonical body is indexed"
            );
            assert_eq!(frequency(&store, "junction"), Some(1));
            let stored = store
                .message(&account.id, &mail.headers.message_id)
                .unwrap()
                .unwrap();
            assert_eq!(stored.body_text, mail.body_text);
        }
    }

    #[test]
    fn html_keyword_backfill_retries_a_concurrent_body_metadata_write() {
        let store = Store::open_in_memory().unwrap();
        let account = account();
        store.upsert_account(&account).unwrap();
        let mail = html_message("attested@x");
        insert_new(&store.conn, &mail, &message_fingerprint(&mail), None, None).unwrap();
        store
            .conn
            .execute("DELETE FROM html_keyword_pending", [])
            .unwrap();
        let (_, candidates) = read_batch(&store.conn, 0).unwrap();
        assert_eq!(candidates.len(), 1);

        let changed = crate::MessageParts {
            trusted_sender_delivery: true,
            bulk_headers: vec![(
                crate::message::VERIFIED_SENDER_HEADER.into(),
                "survey@example.test".into(),
            )],
            ..Default::default()
        };
        bodies::refresh_sender_attestation(
            &store.conn,
            &account.id,
            "attested@x",
            &bodies::StoredParts::new(&changed),
        )
        .unwrap();
        apply(&store.conn, &candidates[0]).unwrap();
        assert_eq!(hits(&store, "junction"), 0, "discard the stale candidate");
        assert!(
            store.maintain_html_keywords().unwrap(),
            "retry from the pending queue after the scan"
        );
        assert_eq!(hits(&store, "junction"), 1);
    }

    #[test]
    fn html_keyword_backfill_reaches_an_fts_row_moved_behind_its_cursor() {
        let store = Store::open_in_memory().unwrap();
        store.upsert_account(&account()).unwrap();
        let mail = html_message("moved@x");
        let tx = immediate_transaction(&store.conn).unwrap();
        insert_new(&tx, &mail, &message_fingerprint(&mail), None, None).unwrap();
        tx.execute("DELETE FROM html_keyword_pending", []).unwrap();
        tx.execute("UPDATE messages_fts SET rowid = 9", []).unwrap();
        tx.execute("UPDATE meta SET value = '8' WHERE key = ?1", [CURSOR])
            .unwrap();

        // A metadata-only rewrite can reuse a lower FTS row ID.
        tx.execute("UPDATE messages SET subject = 'Survey notes'", [])
            .unwrap();
        let rowid: i64 = tx
            .query_row("SELECT rowid FROM messages_fts", [], |row| row.get(0))
            .unwrap();
        assert!(rowid <= 8);
        tx.commit().unwrap();

        while store.maintain_html_keywords().unwrap() {}
        assert_eq!(hits(&store, "junction"), 1);
        assert_eq!(frequency(&store, "quasarjunction"), None);
    }

    #[test]
    fn html_keyword_backfill_resumes_without_changing_body_or_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail.db");
        let ids: Vec<_> = (0..=BATCH).map(|i| format!("cached-{i}@x")).collect();
        {
            let store = Store::open(&path).unwrap();
            store.upsert_account(&account()).unwrap();
            let tx = immediate_transaction(&store.conn).unwrap();
            // Simulate an existing index built from the legacy flattened text.
            for id in &ids {
                let mail = html_message(id);
                insert_new(&tx, &mail, &message_fingerprint(&mail), None, None).unwrap();
            }
            tx.commit().unwrap();
            store
                .conn
                .execute("DELETE FROM html_keyword_pending", [])
                .unwrap();
            store
                .conn
                .execute("DELETE FROM meta WHERE key = ?1", [CURSOR])
                .unwrap();
            assert_eq!(hits(&store, "quasarjunction"), BATCH + 1);
            assert!(store.maintain_html_keywords().unwrap());
            assert_eq!(hits(&store, "junction"), BATCH);
        }
        let store = Store::open(&path).unwrap();
        while store.maintain_html_keywords().unwrap() {}
        assert_eq!(hits(&store, "quasar"), BATCH + 1);
        assert_eq!(hits(&store, "quasarjunction"), 0);
        assert_eq!(frequency(&store, "junction"), Some(BATCH + 1));
        assert_eq!(frequency(&store, "quasarjunction"), None);
        assert!(!store.maintain_html_keywords().unwrap());

        let mail = html_message(&ids[0]);
        let (body, fingerprint): (Option<String>, String) = store
            .conn
            .query_row(
                "SELECT body_text, body_fingerprint FROM messages WHERE message_id = ?1",
                [&ids[0]],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(body, mail.body_text);
        assert_eq!(fingerprint, message_fingerprint(&mail));
    }
}
