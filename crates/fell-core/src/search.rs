//! Local-store search: keyword, and hybrid when a local model is installed.
//!
//! `execute` reads SQLite only. It does not call a mail backend, so a result
//! changes only when the store changes. Keyword hits are one per thread,
//! ordered by the best BM25 score of a message that matched every term and
//! operator.
//!
//! With a sentence model installed (`fell embeddings install`), the words of
//! the query are also embedded and matched against the stored body vectors
//! ([`semantic`]). The operators filter that side too. Both lists are grouped
//! per thread and merged by reciprocal rank fusion. A thread only the vectors
//! found is marked [`SearchHit::semantic_only`]. Without a model, or with
//! [`SearchOptions::semantic`] off, search is keyword search alone.
//!
//! Exact text uses FTS5 (`unicode61`) with `bm25`. `from:`, `to:`, and
//! `subject:` are column filters. `in:`, `label:`, `has:attachment`,
//! `is:unread`, `before:`, and `after:` filter the message row. When the
//! exact query matches nothing, a character-trigram index of indexed words
//! proposes corrections and Damerau-Levenshtein confirms them. If the
//! corrected query matches, those hits are returned with `did_you_mean`.

use std::collections::{HashMap, HashSet};

#[cfg(test)]
use std::cell::Cell;

use rusqlite::types::{Value, ValueRef};
use rusqlite::{Connection, OptionalExtension, params_from_iter};

use crate::account::AccountId;
use crate::message::MessageId;
use crate::store::views;
use crate::threading::ThreadId;
use crate::triage_suggestions::{TriageCategory, TriagePriority};
use crate::{Error, Result};

mod plan;
pub(crate) mod semantic;

pub use plan::{Operator, PlanCandidate, PlanOutcome, QueryPlan, plan};

#[cfg(test)]
mod hybrid_tests;

/// One search hit. The UI and MCP both consume this; they do not query SQLite themselves.
///
/// Hits are grouped by thread: at most one row per conversation, ranked by the
/// best BM25 score of its messages, or by fusion with the semantic ranking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub message_id: MessageId,
    pub thread_id: ThreadId,
    pub subject: String,
    pub snippet: String,
    /// Address only. The display name stays out of search hits.
    pub sender_email: String,
    pub date_unix: i64,
    /// No message in this thread matched the words; its body is only close
    /// in meaning to the query. Always `false` for keyword search. The UI
    /// marks these hits "related".
    pub semantic_only: bool,
}

/// Search against the local store.
///
/// `hits` is empty when nothing matches. `did_you_mean` is set only when the
/// typed query matched nothing and a trigram correction did; in that case
/// the keyword hits are the corrected results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResults {
    pub hits: Vec<SearchHit>,
    pub did_you_mean: Option<String>,
}

/// A short excerpt from an indexed field, with byte ranges of the FTS matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPreview {
    pub text: String,
    pub highlights: Vec<std::ops::Range<usize>>,
}

/// Scope of a ranked result's normal conversation actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchLocation {
    pub muted: bool,
    pub folder: Option<String>,
    pub unread: bool,
    pub starred: bool,
    pub sender_name: Option<String>,
    pub message_count: usize,
    pub labels: Vec<String>,
    pub has_attachment: bool,
}

/// One message that matches the effective query inside a ranked thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatch {
    pub message: MessageId,
    pub preview: Option<SearchPreview>,
}

const EXCERPT: &str = "snippet(messages_fts, -1, char(1), char(2), '…', 18)";
const COMPLETION_MESSAGES: i64 = 4096;

pub(crate) fn locations(
    conn: &Connection,
    account: &AccountId,
    query: &str,
    current_folder: &str,
    roles: &crate::FolderRoles,
    hits: &[SearchHit],
) -> Result<HashMap<MessageId, SearchLocation>> {
    let inbox = roles.name(crate::FolderRole::Inbox);
    let requested = parse_query(query)?.folders;
    let use_open_folder = requested.is_empty();
    let preferred = if use_open_folder {
        vec![current_folder.to_owned(), inbox.to_owned()]
    } else {
        let catalog = folder_catalog(conn, account)?;
        requested
            .iter()
            .flat_map(|name| matching_folders(&catalog, name).map(|folder| folder.name.clone()))
            .collect()
    };
    let preferred: Vec<_> = preferred
        .into_iter()
        .map(|name| {
            let folded = name.to_lowercase();
            (name, folded)
        })
        .collect();
    let scopes = views::scopes("m");
    let has_view_copy = views::has_view_copy("m");
    let starred_scopes = views::scopes("f");
    let starred_has_view_copy = views::has_view_copy("f");
    let mut locations = HashMap::with_capacity(hits.len());
    for chunk in hits.chunks(128) {
        let marks = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT m.message_id, m.folders, m.archived, m.unread, m.starred,
                    (SELECT group_concat(f.folder_key, char(30)) FROM thread_folders f
                     WHERE f.account_id = m.account_id AND f.thread_id = m.thread_id AND f.unread = 1),
                    (SELECT group_concat(
                        CASE WHEN f.folders = '' AND f.archived = 0 AND NOT ({starred_has_view_copy})
                             THEN ? ELSE f.folders END
                        || char(30) || COALESCE(({starred_scopes}), ''),
                        char(30))
                     FROM messages f
                     WHERE f.account_id = m.account_id AND f.thread_id = m.thread_id AND f.starred = 1),
                    m.from_name,
                    (SELECT count(*) FROM messages f
                     WHERE f.account_id = m.account_id AND f.thread_id = m.thread_id),
                    EXISTS (SELECT 1 FROM messages f
                            WHERE f.account_id = m.account_id AND f.thread_id = m.thread_id
                              AND f.has_attachment = 1),
                    ({scopes}), ({has_view_copy}),
                    (SELECT group_concat(f.labels, char(30)) FROM messages f
                     WHERE f.account_id = m.account_id AND f.thread_id = m.thread_id),
                    EXISTS (SELECT 1 FROM thread_folders f
                            WHERE f.account_id = m.account_id AND f.thread_id = m.thread_id
                              AND f.folder_key = char(31) || 'muted')
             FROM messages m
             WHERE m.account_id = ? AND m.message_id IN ({marks})"
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let params = [inbox, account.as_str()]
            .into_iter()
            .chain(chunk.iter().map(|hit| hit.message_id.as_str()));
        let mut rows = stmt.query(params_from_iter(params))?;
        while let Some(row) = rows.next()? {
            let mut folders = crate::store::split_field(&row.get::<_, String>(1)?);
            if folders.is_empty() && !row.get::<_, bool>(2)? && !row.get::<_, bool>(11)? {
                folders.push(inbox.to_owned());
            }
            if let Some(scopes) = row.get::<_, Option<String>>(10)? {
                folders.extend(crate::store::split_field(&scopes));
            }
            let fallback = if use_open_folder {
                folders.first()
            } else {
                None
            };
            // Try each preference in order, using its stored identity when
            // distinct folders share a Unicode lowercase spelling.
            let folder = preferred
                .iter()
                .find_map(|(name, folded)| {
                    folders
                        .iter()
                        .find(|stored| stored.eq_ignore_ascii_case(name))
                        .or_else(|| {
                            folders.iter().find(|stored| {
                                stored.eq_ignore_ascii_case(folded)
                                    || (!stored.is_ascii() && stored.to_lowercase() == *folded)
                            })
                        })
                })
                .or(fallback)
                .cloned();
            let (unread, starred) = if let Some(folder) = &folder {
                let includes_folder = |tokens: Option<String>| {
                    tokens.is_some_and(|tokens| {
                        tokens
                            .split('\u{1e}')
                            .any(|name| name.eq_ignore_ascii_case(folder))
                    })
                };
                (includes_folder(row.get(5)?), includes_folder(row.get(6)?))
            } else {
                (row.get(3)?, row.get(4)?)
            };
            locations.insert(
                MessageId(row.get(0)?),
                SearchLocation {
                    muted: row.get(13)?,
                    folder,
                    unread,
                    starred,
                    sender_name: row.get(7)?,
                    message_count: row.get::<_, i64>(8)? as usize,
                    has_attachment: row.get(9)?,
                    labels: crate::store::split_field(&row.get::<_, String>(12)?),
                },
            );
        }
    }
    Ok(locations)
}

/// The search values available for autocomplete from the local mailbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchField {
    Folder,
    Label,
    Sender,
    Recipient,
}

struct SearchFolder {
    name: String,
    folded: String,
    label: String,
    is_view: bool,
}

fn folder_catalog(conn: &Connection, account: &AccountId) -> Result<Vec<SearchFolder>> {
    let names = crate::store::message_folder_names(conn, account)?;
    let scopes = views::scope_names(conn, account)?;
    let roles = crate::store::listed_folder_roles(conn, account)?;
    Ok(names
        .into_iter()
        .map(|name| (name, false))
        .chain(scopes.into_iter().map(|name| (name, true)))
        .map(|(name, is_view)| SearchFolder {
            label: roles
                .as_ref()
                .map_or_else(|| name.clone(), |roles| roles.label(&name)),
            folded: name.to_lowercase(),
            name,
            is_view,
        })
        .collect())
}

fn matching_folders<'a>(
    catalog: &'a [SearchFolder],
    name: &str,
) -> impl Iterator<Item = &'a SearchFolder> {
    let folded = name.to_lowercase();
    let use_name = catalog.iter().any(|folder| folder.folded == folded);
    catalog.iter().filter(move |folder| {
        if use_name {
            folder.folded == folded
        } else {
            folder.label.to_lowercase() == folded
        }
    })
}

pub(crate) fn folder_suggestions(
    conn: &Connection,
    account: &AccountId,
    prefix: &str,
    limit: usize,
) -> Result<Vec<String>> {
    let catalog = folder_catalog(conn, account)?;
    let prefix = prefix.to_lowercase();
    let mut seen = HashSet::new();
    Ok(catalog
        .iter()
        .filter_map(|folder| {
            let use_label = folder.label.to_lowercase().starts_with(&prefix)
                && matching_folders(&catalog, &folder.label)
                    .all(|matched| matched.folded == folder.folded);
            if use_label {
                Some(&folder.label)
            } else if folder.folded.starts_with(&prefix) {
                Some(&folder.name)
            } else {
                None
            }
        })
        .filter(|name| seen.insert(name.to_lowercase()))
        .take(limit)
        .cloned()
        .collect())
}

pub(crate) fn previews(
    conn: &Connection,
    account: &AccountId,
    query: &str,
    messages: &[MessageId],
) -> Result<HashMap<MessageId, SearchPreview>> {
    let snapshot = semantic::Snapshot::begin(conn)?;
    let parsed = parse_search_query(conn, account, query)?;
    if no_match_possible(&parsed) {
        return Ok(HashMap::new());
    }
    let Some(fts) = fts_match(&parsed).filter(|_| !messages.is_empty()) else {
        return Ok(HashMap::new());
    };
    let mut sql = format!("SELECT m.message_id, {}", excerpt_columns());
    let mut params = matching_rows(&mut sql, account, &parsed, Some(&fts), true);
    sql.push_str(" AND m.message_id IN (");
    for (index, message) in messages.iter().enumerate() {
        sql.push_str(if index == 0 { "?" } else { ",?" });
        params.push(Value::Text(message.0.clone()));
    }
    sql.push(')');
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params), |row| {
        let marked: String = row.get(1)?;
        Ok((MessageId(row.get(0)?), preview_from_row(row, &marked)?))
    })?;
    let previews = rows.collect::<rusqlite::Result<_>>()?;
    snapshot.commit()?;
    Ok(previews)
}

fn excerpt_columns() -> String {
    // Preserve FTS5's choice of field. Only repair an excerpt that came from
    // the body of an HTML-only message.
    format!(
        "{EXCERPT},
         CASE WHEN m.keyword_body IS NULL AND b.html IS NOT NULL
                   AND {EXCERPT} = snippet(messages_fts, 3, char(1), char(2), '…', 18)
              THEN b.html END,
         b.codec"
    )
}

fn preview_from_row(row: &rusqlite::Row<'_>, marked: &str) -> rusqlite::Result<SearchPreview> {
    let mut preview = preview_from_marked(marked);
    if let ValueRef::Blob(html) = row.get_ref(2)?
        && let Some(native) = crate::store::html_excerpt_text(row.get(3)?, html)
    {
        restore_html_spacing(&mut preview, &native);
    }
    Ok(preview)
}

fn restore_html_spacing(preview: &mut SearchPreview, native: &str) {
    // FTS can add a leading or trailing ellipsis. Leave it outside the
    // alignment and only add spaces between text already in the excerpt.
    let tail = preview.text.trim_start_matches('…');
    let offset = preview.text.len() - tail.len();
    let excerpt = tail.trim_end_matches('…');
    if native.contains(excerpt) {
        return;
    }
    let needle: String = excerpt.split_whitespace().collect();
    let Some(first_char) = needle.chars().next() else {
        return;
    };
    let compact: String = native.split_whitespace().collect();
    let Some(start) = compact.find(&needle) else {
        return;
    };
    // The HTML renderer may omit hidden preheaders or include image alt
    // text. Only use it when the excerpt maps to a unique run of characters.
    if compact[start + first_char.len_utf8()..].contains(&needle) {
        return;
    }
    let mut position = 0;
    let breaks: Vec<_> = native
        .split_whitespace()
        .map(|word| {
            let before_word = position;
            position += word.len();
            before_word
        })
        .skip_while(|&before_word| before_word <= start)
        .take_while(|&before_word| before_word < start + needle.len())
        .map(|before_word| before_word - start)
        .collect();

    let mut seen = 0;
    let mut previous_end = 0;
    let mut insertions = Vec::new();
    for (at, ch) in excerpt.char_indices().filter(|(_, ch)| !ch.is_whitespace()) {
        if at == previous_end && breaks.binary_search(&seen).is_ok() {
            insertions.push(offset + at);
        }
        seen += ch.len_utf8();
        previous_end = at + ch.len_utf8();
    }
    if insertions.is_empty() {
        return;
    }
    let mut repaired = String::with_capacity(preview.text.len() + insertions.len());
    let mut from = 0;
    for &at in &insertions {
        repaired.push_str(&preview.text[from..at]);
        repaired.push(' ');
        from = at;
    }
    repaired.push_str(&preview.text[from..]);
    preview.text = repaired;
    for range in &mut preview.highlights {
        range.start += insertions.partition_point(|&at| at <= range.start);
        range.end += insertions.partition_point(|&at| at < range.end);
    }
}

fn preview_from_marked(marked: &str) -> SearchPreview {
    let mut text = String::with_capacity(marked.len());
    let mut highlights = Vec::new();
    let mut start = None;
    let has_lines = marked.contains('\n');
    let excerpt = marked.split_inclusive('\n').flat_map(|line| {
        // Plain mail can represent list items with a line-leading star.
        // Drop that decoration before assigning the highlight byte offsets.
        let item = line.trim_start_matches([' ', '\t']);
        let line = if has_lines {
            match item {
                "*\n" => "\n",
                "*…" => "…",
                _ => item.strip_prefix("* ").unwrap_or(line),
            }
        } else {
            line
        };
        line.chars()
    });
    for ch in excerpt {
        match ch {
            '\u{1}' => start = Some(text.len()),
            '\u{2}' => {
                if let Some(from) = start.take().filter(|from| *from < text.len()) {
                    highlights.push(from..text.len());
                }
            }
            ch if ch.is_whitespace() => {
                if !text.is_empty() && !text.ends_with(' ') {
                    text.push(' ');
                }
            }
            ch if !ch.is_control() => text.push(ch),
            _ => {}
        }
    }
    SearchPreview { text, highlights }
}

#[cfg(test)]
#[test]
fn excerpts_hide_plain_list_markers_and_keep_the_highlight() {
    let preview = preview_from_marked("…go:\n\n* Bring a \u{1}headlamp\u{2}.\n*…");
    assert_eq!(preview.text, "…go: Bring a headlamp. …");
    assert_eq!(&preview.text[preview.highlights[0].clone()], "headlamp");
    assert_eq!(preview_from_marked("Use 2 * 3").text, "Use 2 * 3");
}

#[cfg(test)]
#[test]
fn html_excerpt_spacing_moves_highlight_edges_past_inserted_spaces() {
    let mut preview = preview_from_marked("…pré\u{1}fixTerm\u{2}end…");
    restore_html_spacing(&mut preview, "before pré fixTerm end after");
    assert_eq!(preview.text, "…pré fixTerm end…");
    assert_eq!(&preview.text[preview.highlights[0].clone()], "fixTerm");
}

pub(crate) fn thread_matches(
    conn: &Connection,
    account: &AccountId,
    query: &str,
    thread: &ThreadId,
) -> Result<Vec<SearchMatch>> {
    let snapshot = semantic::Snapshot::begin(conn)?;
    let parsed = parse_search_query(conn, account, query)?;
    if query.trim().is_empty() || no_match_possible(&parsed) {
        return Ok(Vec::new());
    }
    let fts = fts_match(&parsed);
    let columns = if fts.is_some() {
        excerpt_columns()
    } else {
        "NULL".into()
    };
    let mut sql = format!("SELECT m.message_id, {columns}");
    let mut params = matching_rows(&mut sql, account, &parsed, fts.as_deref(), fts.is_some());
    sql.push_str(" AND m.thread_id = ?");
    params.push(Value::Text(thread.0.clone()));
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params), |row| {
        Ok(SearchMatch {
            message: MessageId(row.get(0)?),
            preview: row
                .get::<_, Option<String>>(1)?
                .as_deref()
                .map(|marked| preview_from_row(row, marked))
                .transpose()?,
        })
    })?;
    let matches = rows.collect::<rusqlite::Result<_>>()?;
    snapshot.commit()?;
    Ok(matches)
}

fn matching_rows(
    sql: &mut String,
    account: &AccountId,
    parsed: &ParsedQuery,
    fts: Option<&str>,
    with_excerpt: bool,
) -> Vec<Value> {
    let mut params = vec![Value::Text(account.0.clone())];
    if let Some(fts) = fts {
        sql.push_str(
            " FROM messages_fts JOIN messages m
                      ON m.account_id = messages_fts.account_id
                     AND m.message_id = messages_fts.message_id",
        );
        if with_excerpt {
            sql.push_str(
                " LEFT JOIN message_bodies b ON b.account_id = m.account_id
                       AND b.message_id = m.message_id AND b.plain IS NULL",
            );
        }
        sql.push_str(" WHERE m.account_id = ? AND messages_fts MATCH ?");
        params.push(Value::Text(fts.to_owned()));
    } else {
        sql.push_str(" FROM messages m WHERE m.account_id = ?");
    }
    append_filters(sql, &mut params, parsed);
    params
}

pub(crate) fn label_suggestions(
    conn: &Connection,
    account: &AccountId,
    prefix: &str,
    limit: usize,
) -> Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT labels FROM messages WHERE account_id = ?1 ORDER BY date_unix DESC LIMIT ?2",
    )?;
    let mut rows = stmt.query(rusqlite::params![account.as_str(), COMPLETION_MESSAGES])?;
    let prefix = prefix.to_lowercase();
    let mut values = std::collections::BTreeSet::new();
    while let Some(row) = rows.next()? {
        for label in crate::store::split_field(&row.get::<_, String>(0)?) {
            if label.to_lowercase().starts_with(&prefix) {
                values.insert(label);
            }
        }
    }
    Ok(values.into_iter().take(limit).collect())
}

/// How [`crate::Store::search_with`] searches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchOptions {
    /// Rank with the local sentence model as well as the words, when one is
    /// installed. `false` is keyword search only. Without a model this
    /// changes nothing.
    pub semantic: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self { semantic: true }
    }
}

/// Reciprocal rank fusion constant: a hit at rank `r` on one side adds
/// `1 / (RRF_K + r)`. 60 is the value from the original paper.
const RRF_K: f64 = 60.0;

/// Quote a user query as an FTS5 phrase so operators in the input are literal.
pub(crate) fn fts5_phrase(raw: &str) -> String {
    let trimmed = raw.trim();
    let escaped = trimmed.replace('"', "\"\"");
    format!("\"{escaped}\"")
}

const TERM_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS search_terms (
    account_id TEXT NOT NULL,
    term TEXT NOT NULL,
    df INTEGER NOT NULL,
    PRIMARY KEY (account_id, term)
);

CREATE TABLE IF NOT EXISTS search_trigrams (
    account_id TEXT NOT NULL,
    trigram TEXT NOT NULL,
    term TEXT NOT NULL,
    PRIMARY KEY (account_id, trigram, term)
);
"#;

pub(crate) fn ensure_vocabulary(conn: &Connection) -> Result<()> {
    conn.execute_batch(TERM_SCHEMA)?;
    Ok(())
}

/// Fill the trigram vocabulary from messages already stored before the table existed.
///
/// Rows are read one at a time inside a transaction. If that transaction does
/// not commit, the partial vocabulary is removed so the next open retries.
pub(crate) fn rebuild_vocabulary_if_empty(conn: &Connection) -> Result<()> {
    let terms: i64 = conn.query_row("SELECT COUNT(*) FROM search_terms", [], |row| row.get(0))?;
    if terms > 0 {
        return Ok(());
    }
    let messages: i64 = conn.query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))?;
    if messages == 0 {
        return Ok(());
    }
    let outcome = {
        let tx = crate::store::begin_immediate(conn)?;
        match rebuild_vocabulary_rows(&tx) {
            Ok(()) => tx.commit().map_err(crate::Error::from),
            Err(err) => {
                let _ = tx.rollback();
                Err(err)
            }
        }
    };
    if let Err(err) = outcome {
        clear_vocabulary(conn)?;
        return Err(err);
    }
    Ok(())
}

fn rebuild_vocabulary_rows(conn: &Connection) -> Result<()> {
    let mut id_stmt = conn.prepare("SELECT rowid FROM messages ORDER BY rowid")?;
    let ids = id_stmt.query_map([], |row| row.get::<_, i64>(0))?;
    let mut rowids = Vec::new();
    for id in ids {
        rowids.push(id?);
    }
    drop(id_stmt);
    for (index, rowid) in rowids.into_iter().enumerate() {
        interrupt_vocabulary_rebuild(index)?;
        let row = conn.query_row(
            "SELECT account_id, subject, from_name, from_email,
                    COALESCE(keyword_body, body_text, snippet), to_line, cc_line, bcc_line, folders, labels
             FROM messages WHERE rowid = ?1",
            rusqlite::params![rowid],
            |row| {
                Ok(StoredText {
                    account_id: row.get(0)?,
                    subject: row.get(1)?,
                    from_name: row.get(2)?,
                    from_email: row.get(3)?,
                    body: row.get(4)?,
                    to_line: row.get(5)?,
                    cc_line: row.get(6)?,
                    bcc_line: row.get(7)?,
                    folders: row.get(8)?,
                    labels: row.get(9)?,
                })
            },
        )?;
        let terms = terms_for_indexed(IndexedText {
            subject: &row.subject,
            from_name: row.from_name.as_deref(),
            from_email: &row.from_email,
            body: &row.body,
            to_line: &row.to_line,
            cc_line: &row.cc_line,
            bcc_line: &row.bcc_line,
            folders: &row.folders,
            labels: &row.labels,
        });
        sync_terms(conn, &row.account_id, &HashSet::new(), &terms)?;
    }
    Ok(())
}

fn interrupt_vocabulary_rebuild(index: usize) -> Result<()> {
    #[cfg(test)]
    if stop_vocabulary_rebuild_at(index) {
        return Err(Error::Search("vocabulary rebuild interrupted".into()));
    }
    #[cfg(not(test))]
    let _ = index;
    Ok(())
}

fn clear_vocabulary(conn: &Connection) -> Result<()> {
    conn.execute("DELETE FROM search_trigrams", [])?;
    conn.execute("DELETE FROM search_terms", [])?;
    Ok(())
}

#[cfg(test)]
thread_local! {
    static REBUILD_STOP_AT: Cell<Option<usize>> = const { Cell::new(None) };
}

#[cfg(test)]
fn stop_vocabulary_rebuild_at(index: usize) -> bool {
    REBUILD_STOP_AT.with(|cell| cell.get() == Some(index))
}

/// Test hook. `Some(n)` makes the vocabulary rebuild fail before message `n`.
#[cfg(test)]
pub(crate) fn testing_stop_vocabulary_rebuild_at(index: Option<usize>) {
    REBUILD_STOP_AT.with(|cell| cell.set(index));
}

struct StoredText {
    account_id: String,
    subject: String,
    from_name: Option<String>,
    from_email: String,
    body: String,
    to_line: String,
    cc_line: String,
    bcc_line: String,
    folders: String,
    labels: String,
}

pub(crate) struct IndexedText<'a> {
    pub subject: &'a str,
    pub from_name: Option<&'a str>,
    pub from_email: &'a str,
    pub body: &'a str,
    pub to_line: &'a str,
    pub cc_line: &'a str,
    pub bcc_line: &'a str,
    pub folders: &'a str,
    pub labels: &'a str,
}

pub(crate) fn terms_for_indexed(parts: IndexedText<'_>) -> HashSet<String> {
    let mut text = String::new();
    push_piece(&mut text, parts.subject);
    if let Some(name) = parts.from_name {
        push_piece(&mut text, name);
    }
    push_piece(&mut text, parts.from_email);
    push_piece(&mut text, parts.body);
    push_piece(&mut text, parts.to_line);
    push_piece(&mut text, parts.cc_line);
    push_piece(&mut text, parts.bcc_line);
    push_piece(&mut text, parts.folders);
    push_piece(&mut text, parts.labels);
    tokenize(&text)
}

fn push_piece(buf: &mut String, piece: &str) {
    buf.push_str(piece);
    buf.push(' ');
}

pub(crate) fn sync_terms(
    conn: &Connection,
    account_id: &str,
    old_terms: &HashSet<String>,
    new_terms: &HashSet<String>,
) -> Result<()> {
    for term in old_terms.difference(new_terms) {
        adjust_term(conn, account_id, term, -1)?;
    }
    for term in new_terms.difference(old_terms) {
        adjust_term(conn, account_id, term, 1)?;
    }
    Ok(())
}

fn adjust_term(conn: &Connection, account_id: &str, term: &str, delta: i64) -> Result<()> {
    let df: i64 = conn
        .query_row(
            "SELECT df FROM search_terms WHERE account_id = ?1 AND term = ?2",
            rusqlite::params![account_id, term],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let next = df + delta;
    if next <= 0 {
        conn.execute(
            "DELETE FROM search_terms WHERE account_id = ?1 AND term = ?2",
            rusqlite::params![account_id, term],
        )?;
        conn.execute(
            "DELETE FROM search_trigrams WHERE account_id = ?1 AND term = ?2",
            rusqlite::params![account_id, term],
        )?;
        return Ok(());
    }
    if df == 0 {
        conn.execute(
            "INSERT INTO search_terms (account_id, term, df) VALUES (?1, ?2, ?3)",
            rusqlite::params![account_id, term, next],
        )?;
        for trigram in trigrams(term) {
            conn.execute(
                "INSERT OR IGNORE INTO search_trigrams (account_id, trigram, term)
                 VALUES (?1, ?2, ?3)",
                rusqlite::params![account_id, trigram, term],
            )?;
        }
    } else {
        conn.execute(
            "UPDATE search_terms SET df = ?1 WHERE account_id = ?2 AND term = ?3",
            rusqlite::params![next, account_id, term],
        )?;
    }
    Ok(())
}

/// Keyword search, fused with the semantic side when `semantic` is a loaded
/// model. With `None` this is keyword search exactly. The caller runs it in
/// one read transaction, with `semantic` refreshed in that same snapshot, so
/// the scan, the operators and the rows it returns all see one state.
pub(crate) fn execute(
    conn: &Connection,
    account_id: &AccountId,
    query: &str,
    semantic: Option<&mut semantic::Ready>,
) -> Result<SearchResults> {
    let keyword = execute_keyword(conn, account_id, query)?;
    let Some(ready) = semantic else {
        return Ok(keyword);
    };
    let query = query.trim();
    if query.is_empty() {
        return Ok(keyword);
    }
    // When the keyword side corrected the query, its hits are for the
    // correction, so the semantic side embeds and filters that too.
    let parsed = parse_search_query(
        conn,
        account_id,
        keyword.did_you_mean.as_deref().unwrap_or(query),
    )?;
    if no_match_possible(&parsed) || parsed.text_phrases.is_empty() {
        return Ok(keyword);
    }
    let related = semantic_threads(conn, account_id, &parsed, ready)?;
    if related.is_empty() {
        return Ok(keyword);
    }
    Ok(SearchResults {
        hits: fuse(keyword.hits, related),
        did_you_mean: keyword.did_you_mean,
    })
}

fn execute_keyword(
    conn: &Connection,
    account_id: &AccountId,
    query: &str,
) -> Result<SearchResults> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(SearchResults {
            hits: Vec::new(),
            did_you_mean: None,
        });
    }
    let parsed = parse_search_query(conn, account_id, query)?;
    let hits = run(conn, account_id, &parsed)?;
    if !hits.is_empty() {
        return Ok(SearchResults {
            hits,
            did_you_mean: None,
        });
    }
    let Some(suggestion) = suggest_query(conn, account_id, query, &parsed)? else {
        return Ok(SearchResults {
            hits,
            did_you_mean: None,
        });
    };
    if suggestion.eq_ignore_ascii_case(query) {
        return Ok(SearchResults {
            hits: Vec::new(),
            did_you_mean: None,
        });
    }
    let mut reparsed = match parse_query(&suggestion) {
        Ok(parsed) => parsed,
        Err(_) => {
            return Ok(SearchResults {
                hits: Vec::new(),
                did_you_mean: None,
            });
        }
    };
    resolve_query_filters(conn, account_id, &mut reparsed)?;
    let corrected = run(conn, account_id, &reparsed)?;
    if corrected.is_empty() {
        return Ok(SearchResults {
            hits: Vec::new(),
            did_you_mean: None,
        });
    }
    Ok(SearchResults {
        hits: corrected,
        did_you_mean: Some(suggestion),
    })
}

/// A missing folder or label, unknown flag, or empty date range matches nothing.
fn no_match_possible(parsed: &ParsedQuery) -> bool {
    parsed.unmatched_flag
        || parsed.folder_keys.iter().any(Vec::is_empty)
        || parsed.label_keys.iter().any(Vec::is_empty)
        || matches!((parsed.after, parsed.before), (Some(after), Some(before)) if after >= before)
}

fn run(conn: &Connection, account_id: &AccountId, parsed: &ParsedQuery) -> Result<Vec<SearchHit>> {
    if no_match_possible(parsed) {
        return Ok(Vec::new());
    }
    match fts_match(parsed) {
        Some(match_query) => run_fts(conn, account_id, parsed, &match_query),
        None => run_filtered(conn, account_id, parsed),
    }
}

fn run_fts(
    conn: &Connection,
    account_id: &AccountId,
    parsed: &ParsedQuery,
    match_query: &str,
) -> Result<Vec<SearchHit>> {
    // bm25() is only valid in the SELECT of the MATCH query, not in a window.
    let mut sql = String::from(
        "SELECT message_id, thread_id, subject, snippet, from_email, date_unix FROM (
            SELECT
                message_id,
                thread_id,
                subject,
                snippet,
                from_email,
                date_unix,
                score,
                ROW_NUMBER() OVER (
                    PARTITION BY thread_id
                    ORDER BY score ASC, date_unix DESC, message_id ASC
                ) AS rn
            FROM (
                SELECT
                    m.message_id AS message_id,
                    m.thread_id AS thread_id,
                    m.subject AS subject,
                    m.snippet AS snippet,
                    m.from_email AS from_email,
                    m.date_unix AS date_unix,
                    bm25(messages_fts, 8.0, 4.0, 2.0, 1.0) AS score",
    );
    let params = matching_rows(&mut sql, account_id, parsed, Some(match_query), false);
    sql.push_str(")) WHERE rn = 1 ORDER BY score ASC, thread_id ASC");
    query_hits(conn, &sql, params)
}

fn run_filtered(
    conn: &Connection,
    account_id: &AccountId,
    parsed: &ParsedQuery,
) -> Result<Vec<SearchHit>> {
    // Rank only the keys. The first message in a thread already has its
    // largest matching date. Fetch the display fields once per ranked hit.
    let mut sql = String::from(
        "SELECT m.message_id, ranked.thread_id, m.subject, m.snippet, m.from_email, ranked.date_unix
         FROM (
             SELECT m.rowid, m.thread_id, m.date_unix,
                 ROW_NUMBER() OVER (
                     PARTITION BY m.thread_id
                     ORDER BY m.date_unix DESC, m.message_id ASC
                 ) AS rn",
    );
    let params = matching_rows(&mut sql, account_id, parsed, None, false);
    sql.push_str(
        ") ranked JOIN messages m ON m.rowid = ranked.rowid
         WHERE rn = 1 ORDER BY ranked.date_unix DESC, ranked.thread_id ASC",
    );
    query_hits(conn, &sql, params)
}

fn parse_search_query(conn: &Connection, account: &AccountId, query: &str) -> Result<ParsedQuery> {
    let mut parsed = parse_query(query)?;
    resolve_query_filters(conn, account, &mut parsed)?;
    Ok(parsed)
}

/// Message-level keyword paging for MCP. Free text keeps the phrase
/// matching and ordering this endpoint has used for its cursors.
pub(crate) fn page_hits(
    conn: &Connection,
    account: &AccountId,
    query: &str,
    limit: i64,
    offset: i64,
) -> Result<Vec<SearchHit>> {
    let snapshot = conn.unchecked_transaction()?;
    let mut saw_operator = false;
    let mut parsed = if query.contains(':') {
        match parse_query_marking_operators(query, &mut saw_operator) {
            Ok(parsed) => parsed,
            Err(Error::Search(_)) if !saw_operator => ParsedQuery::default(),
            Err(error) => return Err(error),
        }
    } else {
        ParsedQuery::default()
    };
    resolve_query_filters(&snapshot, account, &mut parsed)?;
    if no_match_possible(&parsed) {
        return Ok(Vec::new());
    }
    let fts = if has_filters(&parsed) {
        fts_match(&parsed)
    } else {
        Some(fts5_phrase(query))
    };

    let mut sql = String::from(
        "SELECT m.message_id, m.thread_id, m.subject, m.snippet, m.from_email, m.date_unix",
    );
    let mut params = matching_rows(&mut sql, account, &parsed, fts.as_deref(), false);
    if fts.is_some() {
        sql.push_str(" ORDER BY rank, m.message_id");
    } else {
        sql.push_str(" ORDER BY m.date_unix DESC, m.message_id");
    }
    sql.push_str(" LIMIT ? OFFSET ?");
    params.extend([Value::Integer(limit), Value::Integer(offset)]);
    let hits = query_hits(&snapshot, &sql, params)?;
    snapshot.commit()?;
    Ok(hits)
}

fn resolve_query_filters(
    conn: &Connection,
    account: &AccountId,
    parsed: &mut ParsedQuery,
) -> Result<()> {
    if !parsed.labels.is_empty() {
        let catalog = crate::store::label_names(conn, account)?;
        parsed.label_keys = parsed
            .labels
            .iter()
            .map(|label| {
                let folded = label.to_lowercase();
                // Match each catalog spelling by its stored identity. SQLite's
                // lower() folds only ASCII, so use that same fold in the SQL key.
                let mut keys: Vec<_> = catalog
                    .iter()
                    .filter(|name| name.to_lowercase() == folded)
                    .map(|name| format!("\u{1e}{}\u{1e}", name.to_ascii_lowercase()))
                    .collect();
                keys.sort_unstable();
                keys.dedup();
                keys
            })
            .collect();
    }
    if parsed.folders.is_empty() {
        return Ok(());
    }
    // Resolve display names and Unicode spelling once. The message query
    // can then use SQLite's ASCII fold on the stored identities.
    let catalog = folder_catalog(conn, account)?;
    parsed.folder_keys = parsed
        .folders
        .iter()
        .map(|folder| {
            matching_folders(&catalog, folder)
                .map(|folder| {
                    let key = folder.name.to_ascii_lowercase();
                    (format!("\u{1e}{key}\u{1e}"), folder.is_view)
                })
                .collect()
        })
        .collect();
    Ok(())
}

fn append_filters(sql: &mut String, params: &mut Vec<Value>, parsed: &ParsedQuery) {
    if parsed.is_unread {
        sql.push_str(" AND m.unread = 1");
    }
    if parsed.has_attachment {
        sql.push_str(" AND m.has_attachment = 1");
    }
    if parsed.has_suggestions {
        sql.push_str(
            " AND m.thread_id IN (
            SELECT thread_id FROM pending_thread_note_suggestions WHERE account_id = m.account_id
        )",
        );
    }
    if parsed.has_triage_filters() {
        sql.push_str(
            " AND EXISTS (SELECT 1 FROM current_triage_suggestions s
                WHERE s.account_id = m.account_id AND s.thread_id = m.thread_id",
        );
        if parsed.needs_reply {
            sql.push_str(" AND s.needs_reply = 1");
        }
        for (column, values) in [
            ("priority", &parsed.priorities),
            ("category", &parsed.categories),
        ] {
            for value in values {
                sql.push_str(" AND s.");
                sql.push_str(column);
                sql.push_str(" = ?");
                params.push(Value::Text((*value).to_owned()));
            }
        }
        sql.push(')');
    }
    if let Some(after) = parsed.after {
        sql.push_str(" AND m.date_unix >= ?");
        params.push(Value::Integer(after));
    }
    if let Some(before) = parsed.before {
        sql.push_str(" AND m.date_unix < ?");
        params.push(Value::Integer(before));
    }
    for keys in &parsed.folder_keys {
        sql.push_str(" AND (");
        for (index, (key, is_view)) in keys.iter().enumerate() {
            if index > 0 {
                sql.push_str(" OR ");
            }
            sql.push_str("instr(char(30) || lower(");
            if *is_view {
                sql.push('(');
                sql.push_str(&views::scopes("m"));
                sql.push(')');
            } else {
                sql.push_str("m.folders");
            }
            sql.push_str(") || char(30), ?) > 0");
            params.push(Value::Text(key.clone()));
        }
        sql.push(')');
    }
    for keys in &parsed.label_keys {
        if let [key] = keys.as_slice() {
            sql.push_str(" AND instr(char(30) || lower(m.labels) || char(30), ?) > 0");
            params.push(Value::Text(key.clone()));
        } else {
            sql.push_str(
                " AND EXISTS (SELECT 1 FROM json_each(?) AS label_key
                    WHERE instr(char(30) || lower(m.labels) || char(30), label_key.value) > 0)",
            );
            params.push(Value::Text(serde_json::json!(keys).to_string()));
        }
    }
}

fn query_hits(conn: &Connection, sql: &str, params: Vec<Value>) -> Result<Vec<SearchHit>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
        Ok(SearchHit {
            message_id: MessageId(row.get(0)?),
            thread_id: ThreadId(row.get(1)?),
            subject: row.get(2)?,
            snippet: row.get(3)?,
            sender_email: row.get(4)?,
            date_unix: row.get(5)?,
            semantic_only: false,
        })
    })?;
    let mut hits = Vec::new();
    for row in rows {
        hits.push(row?);
    }
    Ok(hits)
}

/// True when the query has an operator that narrows which messages match.
fn has_filters(parsed: &ParsedQuery) -> bool {
    !parsed.from.is_empty()
        || !parsed.to.is_empty()
        || !parsed.subject.is_empty()
        || !parsed.folders.is_empty()
        || !parsed.labels.is_empty()
        || parsed.has_attachment
        || parsed.has_suggestions
        || parsed.is_unread
        || parsed.has_triage_filters()
        || parsed.before.is_some()
        || parsed.after.is_some()
}

/// Threads whose messages are nearest the query's words in meaning, best
/// first, one hit per thread, at most [`semantic::SEMANTIC_THREADS`]. Only
/// messages that pass every operator take part.
fn semantic_threads(
    conn: &Connection,
    account_id: &AccountId,
    parsed: &ParsedQuery,
    ready: &semantic::Ready,
) -> Result<Vec<SearchHit>> {
    let text = parsed.text_phrases.join(" ");
    let Some(query) = ready.embed_query(&text) else {
        return Ok(Vec::new());
    };
    let filtered = has_filters(parsed);
    // With common filters, checking the best candidates by message id can
    // fill the result without reading every message in the account. Bound
    // this probe so a selective filter still takes the bulk path below.
    // Header MATCH operators can scan FTS postings on each lookup, so keep
    // those on the bulk path from the start.
    let probe =
        filtered && parsed.from.is_empty() && parsed.to.is_empty() && parsed.subject.is_empty();
    let allowed_rows = || -> Result<Vec<bool>> {
        let ids = filtered_message_ids(conn, account_id, parsed)?;
        Ok(ready
            .index
            .rows_of(account_id.as_str(), ids.iter().map(String::as_str)))
    };
    let allowed = (filtered && !probe).then(allowed_rows).transpose()?;
    reached(Step::Filtered);
    let mut nearest = ready
        .index
        .nearest(account_id.as_str(), &query, allowed.as_deref());
    let mut hits = Vec::new();
    if probe {
        hits = semantic_hits(
            conn,
            account_id,
            parsed,
            &mut nearest,
            SEMANTIC_PROBE_BATCHES,
            hits,
        )?;
        if hits.len() == semantic::SEMANTIC_THREADS || nearest.is_empty() {
            return Ok(hits);
        }
        // Apply the bulk filter to the remaining scores and keep the hits
        // already checked in the same snapshot.
        nearest.retain_allowed(&allowed_rows()?);
    }
    semantic_hits(conn, account_id, parsed, &mut nearest, usize::MAX, hits)
}

fn semantic_hits(
    conn: &Connection,
    account_id: &AccountId,
    parsed: &ParsedQuery,
    nearest: &mut semantic::Nearest<'_>,
    batches: usize,
    mut hits: Vec<SearchHit>,
) -> Result<Vec<SearchHit>> {
    reached(Step::Scanned);
    let mut threads: HashSet<_> = hits.iter().map(|hit| hit.thread_id.clone()).collect();
    for _ in 0..batches {
        // Read one batch at a time. A run of near-identical replies
        // may all belong to one thread.
        let batch: Vec<_> = nearest
            .by_ref()
            .take(SEMANTIC_LOOKUP_BATCH)
            .map(|(message_id, _)| message_id)
            .collect();
        if batch.is_empty() {
            break;
        }
        let mut found = semantic_rows(conn, account_id, parsed, &batch)?;
        for message_id in batch {
            let Some(mut hit) = found.remove(message_id) else {
                continue;
            };
            if threads.insert(hit.thread_id.clone()) {
                hit.semantic_only = true;
                hits.push(hit);
                if hits.len() == semantic::SEMANTIC_THREADS {
                    return Ok(hits);
                }
            }
        }
    }
    Ok(hits)
}

/// Every message of the account that passes the query's operators, ignoring
/// its free words.
fn filtered_message_ids(
    conn: &Connection,
    account_id: &AccountId,
    parsed: &ParsedQuery,
) -> Result<Vec<String>> {
    let (sql, params) = filtered_select(account_id, parsed, "m.message_id");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |row| row.get(0))?;
    rows.collect::<rusqlite::Result<Vec<String>>>()
        .map_err(Into::into)
}

/// One batch of candidates in the message lookup.
const SEMANTIC_LOOKUP_BATCH: usize = 100;
/// Most common filters have enough matches in the first few batches.
const SEMANTIC_PROBE_BATCHES: usize = 4;

/// The hits for `messages`, by message id, with the query's operators applied.
fn semantic_rows(
    conn: &Connection,
    account_id: &AccountId,
    parsed: &ParsedQuery,
    messages: &[&str],
) -> Result<HashMap<String, SearchHit>> {
    let (mut sql, mut params) = filtered_select(
        account_id,
        parsed,
        "m.message_id, m.thread_id, m.subject, m.snippet, m.from_email, m.date_unix",
    );
    sql.push_str(" AND m.message_id IN (");
    for (index, message_id) in messages.iter().enumerate() {
        if index > 0 {
            sql.push(',');
        }
        sql.push('?');
        params.push(Value::Text((*message_id).to_string()));
    }
    sql.push(')');
    Ok(query_hits(conn, &sql, params)?
        .into_iter()
        .map(|hit| (hit.message_id.as_str().to_string(), hit))
        .collect())
}

/// `SELECT columns` over the account's messages that pass every operator
/// of `parsed`, ignoring its free words. `from:`, `to:` and `subject:` are
/// a column `MATCH`; the rest are [`append_filters`].
fn filtered_select(
    account_id: &AccountId,
    parsed: &ParsedQuery,
    columns: &str,
) -> (String, Vec<Value>) {
    let operators = ParsedQuery {
        from: parsed.from.clone(),
        to: parsed.to.clone(),
        subject: parsed.subject.clone(),
        ..ParsedQuery::default()
    };
    let mut params = vec![Value::Text(account_id.as_str().to_string())];
    let mut sql = format!("SELECT {columns} ");
    match fts_match(&operators) {
        Some(match_query) => {
            params.push(Value::Text(match_query));
            sql.push_str(
                "FROM messages_fts
                 JOIN messages m
                   ON m.account_id = messages_fts.account_id
                  AND m.message_id = messages_fts.message_id
                 WHERE m.account_id = ? AND messages_fts MATCH ?",
            );
        }
        None => sql.push_str("FROM messages m WHERE m.account_id = ?"),
    }
    append_filters(&mut sql, &mut params, parsed);
    (sql, params)
}

/// Points inside one search, for tests that write from another connection
/// between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// The vector matrix was brought up to date.
    Refreshed,
    /// The scan is about to run, with preliminary operator matches if needed.
    Filtered,
    /// The scan chose its messages; their rows are read next.
    Scanned,
}

#[cfg(test)]
type StepHook = Box<dyn FnMut(Step)>;

#[cfg(test)]
thread_local! {
    static STEP_HOOK: std::cell::RefCell<Option<StepHook>> = const { std::cell::RefCell::new(None) };
}

/// Tests: run `hook` at each [`Step`] of searches on this thread.
#[cfg(test)]
pub(crate) fn testing_on_step(hook: Option<StepHook>) {
    STEP_HOOK.with(|cell| *cell.borrow_mut() = hook);
}

pub(crate) fn reached(step: Step) {
    #[cfg(test)]
    {
        let hook = STEP_HOOK.with(|cell| cell.borrow_mut().take());
        if let Some(mut hook) = hook {
            hook(step);
            STEP_HOOK.with(|cell| {
                let mut slot = cell.borrow_mut();
                if slot.is_none() {
                    *slot = Some(hook);
                }
            });
        }
    }
    #[cfg(not(test))]
    let _ = step;
}

/// Merge the keyword and semantic thread lists by reciprocal rank fusion.
///
/// A thread on both lists keeps its keyword hit. Ties keep keyword order,
/// then semantic order.
fn fuse(keyword: Vec<SearchHit>, semantic: Vec<SearchHit>) -> Vec<SearchHit> {
    struct Fused {
        score: f64,
        keyword_rank: usize,
        semantic_rank: usize,
        hit: SearchHit,
    }
    let rrf = |rank: usize| 1.0 / (RRF_K + rank as f64 + 1.0);
    let mut by_thread: HashMap<ThreadId, usize> = HashMap::new();
    let mut fused: Vec<Fused> = Vec::with_capacity(keyword.len() + semantic.len());
    for (rank, hit) in keyword.into_iter().enumerate() {
        by_thread.insert(hit.thread_id.clone(), fused.len());
        fused.push(Fused {
            score: rrf(rank),
            keyword_rank: rank,
            semantic_rank: usize::MAX,
            hit,
        });
    }
    for (rank, hit) in semantic.into_iter().enumerate() {
        match by_thread.get(&hit.thread_id) {
            Some(&at) => {
                fused[at].score += rrf(rank);
                fused[at].semantic_rank = rank;
            }
            None => {
                by_thread.insert(hit.thread_id.clone(), fused.len());
                fused.push(Fused {
                    score: rrf(rank),
                    keyword_rank: usize::MAX,
                    semantic_rank: rank,
                    hit,
                });
            }
        }
    }
    fused.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(a.keyword_rank.cmp(&b.keyword_rank))
            .then(a.semantic_rank.cmp(&b.semantic_rank))
            .then_with(|| a.hit.thread_id.as_str().cmp(b.hit.thread_id.as_str()))
    });
    fused.into_iter().map(|entry| entry.hit).collect()
}

fn fts_match(parsed: &ParsedQuery) -> Option<String> {
    let mut parts = Vec::new();
    for phrase in &parsed.text_phrases {
        parts.push(format!("({})", fts5_phrase(phrase)));
    }
    for phrase in &parsed.subject {
        parts.push(format!("(subject : {})", fts5_phrase(phrase)));
    }
    for phrase in &parsed.from {
        parts.push(format!("(sender : {})", fts5_phrase(phrase)));
    }
    for phrase in &parsed.to {
        parts.push(format!("(recipients : {})", fts5_phrase(phrase)));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" AND "))
    }
}

#[derive(Default)]
struct ParsedQuery {
    text_phrases: Vec<String>,
    from: Vec<String>,
    to: Vec<String>,
    subject: Vec<String>,
    folders: Vec<String>,
    folder_keys: Vec<Vec<(String, bool)>>,
    labels: Vec<String>,
    label_keys: Vec<Vec<String>>,
    has_attachment: bool,
    has_suggestions: bool,
    is_unread: bool,
    needs_reply: bool,
    priorities: Vec<&'static str>,
    categories: Vec<&'static str>,
    before: Option<i64>,
    after: Option<i64>,
    unmatched_flag: bool,
    corrections: Vec<Correction>,
}

impl ParsedQuery {
    fn has_triage_filters(&self) -> bool {
        self.needs_reply || !self.priorities.is_empty() || !self.categories.is_empty()
    }
}

struct Correction {
    start: usize,
    end: usize,
    kind: CorrectionKind,
}

enum CorrectionKind {
    Words,
    Flag(&'static [&'static str]),
}

fn parse_query(input: &str) -> Result<ParsedQuery> {
    parse_query_marking_operators(input, &mut false)
}

fn parse_query_marking_operators(input: &str, saw_operator: &mut bool) -> Result<ParsedQuery> {
    let mut parsed = ParsedQuery::default();
    scan_query_marking_operators(
        input,
        |token| {
            if let Some(key) = token.operator {
                apply_operator(
                    &mut parsed,
                    key,
                    &token.value,
                    token.correction.start,
                    token.correction.end,
                )
            } else {
                parsed.text_phrases.push(token.value.into_owned());
                push_word_correction(&mut parsed, token.source.start, token.source.end);
                Ok(())
            }
        },
        saw_operator,
    )?;
    Ok(parsed)
}

struct QueryToken<'a> {
    operator: Option<&'a str>,
    value: std::borrow::Cow<'a, str>,
    source: std::ops::Range<usize>,
    correction: std::ops::Range<usize>,
}

fn scan_query<'a>(input: &'a str, visit: impl FnMut(QueryToken<'a>) -> Result<()>) -> Result<()> {
    scan_query_marking_operators(input, visit, &mut false)
}

fn scan_query_marking_operators<'a>(
    input: &'a str,
    mut visit: impl FnMut(QueryToken<'a>) -> Result<()>,
    saw_operator: &mut bool,
) -> Result<()> {
    let mut i = 0;
    while i < input.len() {
        i = input.len() - input[i..].trim_start().len();
        if i == input.len() {
            break;
        }
        let start = i;
        if input.as_bytes()[i] == b'"' {
            let (end, phrase) = read_quoted(input, i)?;
            let phrase = phrase.trim();
            if phrase.is_empty() {
                return Err(Error::Search("empty phrase".into()));
            }
            visit(QueryToken {
                operator: None,
                value: phrase.to_owned().into(),
                source: start..end,
                correction: start..end,
            })?;
            i = end;
            continue;
        }

        i = input[start..]
            .find(|ch: char| ch.is_whitespace() || ch == '"')
            .map_or(input.len(), |offset| start + offset);
        let raw = &input[start..i];
        let Some((key, value)) = raw.split_once(':').filter(|(key, _)| {
            plan::OPERATORS
                .iter()
                .any(|op| key.eq_ignore_ascii_case(op))
        }) else {
            visit(QueryToken {
                operator: None,
                value: raw.into(),
                source: start..i,
                correction: start..i,
            })?;
            continue;
        };

        let (value, correction): (std::borrow::Cow<'_, str>, _) =
            if value.is_empty() && input.as_bytes().get(i) == Some(&b'"') {
                let (end, phrase) = read_quoted(input, i)?;
                let phrase = phrase.trim();
                let interior = i + 1..end - 1;
                let correction = if &input[interior.clone()] == phrase {
                    interior
                } else {
                    i..end
                };
                i = end;
                (phrase.to_owned().into(), correction)
            } else {
                (value.into(), start + key.len() + 1..i)
            };
        if value.is_empty() {
            return Err(Error::Search(format!("missing value for {key}:")));
        }
        *saw_operator = true;
        visit(QueryToken {
            operator: Some(key),
            value,
            source: start..i,
            correction,
        })?;
    }
    Ok(())
}

fn apply_operator(
    parsed: &mut ParsedQuery,
    key: &str,
    value: &str,
    value_start: usize,
    value_end: usize,
) -> Result<()> {
    if value.is_empty() {
        return Err(Error::Search(format!("missing value for {key}:")));
    }
    match key.to_ascii_lowercase().as_str() {
        "from" => {
            parsed.from.push(value.to_string());
            push_word_correction(parsed, value_start, value_end);
        }
        "to" => {
            parsed.to.push(value.to_string());
            push_word_correction(parsed, value_start, value_end);
        }
        "subject" => {
            parsed.subject.push(value.to_string());
            push_word_correction(parsed, value_start, value_end);
        }
        "in" => {
            parsed.folders.push(value.to_string());
            push_word_correction(parsed, value_start, value_end);
        }
        "label" => {
            parsed.labels.push(value.to_string());
            push_word_correction(parsed, value_start, value_end);
        }
        name @ ("has" | "is" | "priority" | "category") => {
            let choices = operator_values(name);
            let chosen = choices
                .iter()
                .find(|choice| value.eq_ignore_ascii_case(choice))
                .copied();
            match (name, chosen) {
                ("has", Some("attachment")) => parsed.has_attachment = true,
                ("has", Some("suggestions")) => parsed.has_suggestions = true,
                ("is", Some("unread")) => parsed.is_unread = true,
                ("is", Some("needs-reply")) => parsed.needs_reply = true,
                ("priority", Some(value)) => parsed.priorities.push(value),
                ("category", Some(value)) => parsed.categories.push(value),
                _ => parsed.unmatched_flag = true,
            }
            parsed.corrections.push(Correction {
                start: value_start,
                end: value_end,
                kind: CorrectionKind::Flag(choices),
            });
        }
        "before" => {
            let bound = parse_date_bound(value)?;
            parsed.before = Some(match parsed.before {
                Some(existing) => existing.min(bound),
                None => bound,
            });
        }
        "after" => {
            let bound = parse_date_bound(value)?;
            parsed.after = Some(match parsed.after {
                Some(existing) => existing.max(bound),
                None => bound,
            });
        }
        _ => {
            return Err(Error::Search(format!("unknown operator {key}:")));
        }
    }
    Ok(())
}

/// Fixed values for a lowercase search operator, used by spelling correction,
/// plan validation and completion.
pub fn operator_values(operator: &str) -> &'static [&'static str] {
    const PRIORITIES: &[&str] = &[
        TriagePriority::Urgent.as_str(),
        TriagePriority::Normal.as_str(),
        TriagePriority::Low.as_str(),
    ];
    const CATEGORIES: &[&str] = &[
        TriageCategory::People.as_str(),
        TriageCategory::Work.as_str(),
        TriageCategory::Finance.as_str(),
        TriageCategory::Travel.as_str(),
        TriageCategory::Orders.as_str(),
        TriageCategory::Newsletters.as_str(),
        TriageCategory::Notifications.as_str(),
        TriageCategory::Other.as_str(),
    ];
    match operator {
        "has" => &["attachment", "suggestions"],
        "is" => &["unread", "needs-reply"],
        "priority" => PRIORITIES,
        "category" => CATEGORIES,
        _ => &[],
    }
}

fn push_word_correction(parsed: &mut ParsedQuery, start: usize, end: usize) {
    parsed.corrections.push(Correction {
        start,
        end,
        kind: CorrectionKind::Words,
    });
}

fn read_quoted(input: &str, start: usize) -> Result<(usize, String)> {
    let bytes = input.as_bytes();
    let mut i = start + 1;
    let mut out = String::new();
    while i < bytes.len() {
        if bytes[i] == b'"' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                out.push('"');
                i += 2;
                continue;
            }
            return Ok((i + 1, out));
        }
        let ch = input[i..].chars().next().unwrap_or('\u{fffd}');
        out.push(ch);
        i += ch.len_utf8();
    }
    Err(Error::Search("unterminated quote".into()))
}

// Typed date filters keep their legacy UTC interpretation. A generated
// local range uses two explicit offsets, which can differ across DST.
fn parse_date_bound(value: &str) -> Result<i64> {
    if value.as_bytes().get(10) == Some(&b'T') {
        let date = value
            .parse::<jiff::Timestamp>()
            .ok()
            .filter(|date| date.subsec_nanosecond() == 0)
            .ok_or_else(|| Error::Search("invalid search timestamp".into()))?;
        return Ok(date.as_second());
    }
    parse_ymd(value)
}

pub(crate) fn parse_ymd(value: &str) -> Result<i64> {
    let parts: Vec<&str> = value.split('-').collect();
    if parts.len() != 3 || parts[0].len() != 4 || parts[1].len() != 2 || parts[2].len() != 2 {
        return Err(Error::Search(format!("expected YYYY-MM-DD, got {value}")));
    }
    let year: i32 = parts[0]
        .parse()
        .map_err(|_| Error::Search(format!("expected YYYY-MM-DD, got {value}")))?;
    let month: u32 = parts[1]
        .parse()
        .map_err(|_| Error::Search(format!("expected YYYY-MM-DD, got {value}")))?;
    let day: u32 = parts[2]
        .parse()
        .map_err(|_| Error::Search(format!("expected YYYY-MM-DD, got {value}")))?;
    if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return Err(Error::Search(format!("expected YYYY-MM-DD, got {value}")));
    }
    Ok(civil_to_unix(year, month, day))
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn is_leap(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// Howard Hinnant's civil-from-days, inverted. `1970-01-01` is `0`.
fn civil_to_unix(year: i32, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u32;
    let month_prime = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * month_prime + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = i64::from(era) * 146097 + i64::from(doe) - 719468;
    days * 86400
}

fn suggest_query(
    conn: &Connection,
    account_id: &AccountId,
    raw: &str,
    parsed: &ParsedQuery,
) -> Result<Option<String>> {
    let mut replacements = Vec::new();
    for correction in &parsed.corrections {
        match correction.kind {
            CorrectionKind::Flag(options) => {
                let value = &raw[correction.start..correction.end];
                if let Some(suggestion) = suggest_fixed(value, options) {
                    replacements.push((correction.start, correction.end, suggestion));
                }
            }
            CorrectionKind::Words => {
                correct_words(
                    conn,
                    account_id,
                    raw,
                    correction.start,
                    correction.end,
                    &mut replacements,
                )?;
            }
        }
    }
    if replacements.is_empty() {
        return Ok(None);
    }
    replacements.sort_by_key(|(start, _, _)| *start);
    let mut out = raw.to_string();
    for (start, end, text) in replacements.into_iter().rev() {
        out.replace_range(start..end, &text);
    }
    if out == raw { Ok(None) } else { Ok(Some(out)) }
}

fn correct_words(
    conn: &Connection,
    account_id: &AccountId,
    raw: &str,
    start: usize,
    end: usize,
    replacements: &mut Vec<(usize, usize, String)>,
) -> Result<()> {
    let mut i = start;
    while i < end {
        let Some(ch) = raw[i..end].chars().next() else {
            break;
        };
        if !ch.is_alphanumeric() {
            i += ch.len_utf8();
            continue;
        }
        let word_start = i;
        let mut word = String::new();
        while i < end {
            let Some(next) = raw[i..end].chars().next() else {
                break;
            };
            if !next.is_alphanumeric() {
                break;
            }
            word.push(next);
            i += next.len_utf8();
        }
        if let Some(suggestion) = suggest_word(conn, account_id, &word)?
            && suggestion != word.to_lowercase()
        {
            replacements.push((word_start, i, suggestion));
        }
    }
    Ok(())
}

fn suggest_fixed(word: &str, options: &[&str]) -> Option<String> {
    let term = word.to_lowercase();
    if options.iter().any(|option| *option == term) {
        return None;
    }
    let max_distance = max_distance(term.chars().count());
    let mut best: Option<(usize, &str)> = None;
    for option in options {
        let distance = damerau_levenshtein(&term, option);
        if distance == 0 || distance > max_distance {
            continue;
        }
        let replace = match best {
            None => true,
            Some((best_distance, best_term)) => {
                distance < best_distance || (distance == best_distance && *option < best_term)
            }
        };
        if replace {
            best = Some((distance, option));
        }
    }
    best.map(|(_, option)| option.to_string())
}

fn suggest_word(conn: &Connection, account_id: &AccountId, word: &str) -> Result<Option<String>> {
    let term = word.to_lowercase();
    let len = term.chars().count();
    if !(3..=64).contains(&len) || term.chars().all(|ch| ch.is_ascii_digit()) {
        return Ok(None);
    }
    if term_df(conn, account_id, &term)? > 0 {
        return Ok(None);
    }
    let mut best: Option<Candidate> = None;
    if term.is_ascii() {
        let variants: Vec<String> = edit1(&term).into_iter().collect();
        for (found, df) in terms_present(conn, account_id, &variants)? {
            consider(
                &mut best,
                Candidate {
                    term: found,
                    distance: 1,
                    df,
                },
            );
        }
    }
    if best.is_none() {
        for candidate in trigram_candidates(conn, account_id, &term)? {
            let distance = damerau_levenshtein(&term, &candidate.term);
            let max_distance = max_distance(len);
            if distance == 0 || distance > max_distance {
                continue;
            }
            let query_trigrams = trigrams(&term).len();
            if distance == 1 && candidate.overlap < 1 {
                continue;
            }
            if distance == 2 && (candidate.overlap < 2 || candidate.overlap * 2 < query_trigrams) {
                continue;
            }
            consider(
                &mut best,
                Candidate {
                    term: candidate.term,
                    distance,
                    df: candidate.df,
                },
            );
        }
    }
    Ok(best.map(|candidate| candidate.term))
}

struct Candidate {
    term: String,
    distance: usize,
    df: i64,
}

fn consider(best: &mut Option<Candidate>, next: Candidate) {
    let replace = match best {
        None => true,
        Some(current) => {
            next.distance < current.distance
                || (next.distance == current.distance && next.df > current.df)
                || (next.distance == current.distance
                    && next.df == current.df
                    && next.term < current.term)
        }
    };
    if replace {
        *best = Some(next);
    }
}

fn max_distance(len: usize) -> usize {
    if len <= 4 { 1 } else { 2 }
}

fn term_df(conn: &Connection, account_id: &AccountId, term: &str) -> Result<i64> {
    let df: Option<i64> = conn
        .query_row(
            "SELECT df FROM search_terms WHERE account_id = ?1 AND term = ?2",
            rusqlite::params![account_id.as_str(), term],
            |row| row.get(0),
        )
        .optional()?;
    Ok(df.unwrap_or(0))
}

fn terms_present(
    conn: &Connection,
    account_id: &AccountId,
    words: &[String],
) -> Result<Vec<(String, i64)>> {
    let mut found = Vec::new();
    for chunk in words.chunks(200) {
        if chunk.is_empty() {
            continue;
        }
        let mut sql =
            String::from("SELECT term, df FROM search_terms WHERE account_id = ? AND term IN (");
        for (index, _) in chunk.iter().enumerate() {
            if index > 0 {
                sql.push(',');
            }
            sql.push('?');
        }
        sql.push(')');
        let mut params = Vec::with_capacity(chunk.len() + 1);
        params.push(Value::Text(account_id.as_str().to_string()));
        for word in chunk {
            params.push(Value::Text(word.clone()));
        }
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        for row in rows {
            found.push(row?);
        }
    }
    Ok(found)
}

struct TrigramHit {
    term: String,
    overlap: usize,
    df: i64,
}

fn trigram_candidates(
    conn: &Connection,
    account_id: &AccountId,
    term: &str,
) -> Result<Vec<TrigramHit>> {
    let grams = trigrams(term);
    if grams.is_empty() {
        return Ok(Vec::new());
    }
    let mut sql = String::from(
        "SELECT g.term, COUNT(*) AS overlap, t.df
         FROM search_trigrams g
         JOIN search_terms t
           ON t.account_id = g.account_id AND t.term = g.term
         WHERE g.account_id = ? AND g.trigram IN (",
    );
    for (index, _) in grams.iter().enumerate() {
        if index > 0 {
            sql.push(',');
        }
        sql.push('?');
    }
    sql.push_str(") GROUP BY g.term ORDER BY overlap DESC, t.df DESC LIMIT 200");
    let mut params = Vec::with_capacity(grams.len() + 1);
    params.push(Value::Text(account_id.as_str().to_string()));
    for gram in grams {
        params.push(Value::Text(gram));
    }
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
        Ok(TrigramHit {
            term: row.get(0)?,
            overlap: row.get::<_, i64>(1)? as usize,
            df: row.get(2)?,
        })
    })?;
    let mut hits = Vec::new();
    for row in rows {
        hits.push(row?);
    }
    Ok(hits)
}

fn tokenize(text: &str) -> HashSet<String> {
    let mut terms = HashSet::new();
    let mut current = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            current.push(ch);
        } else {
            push_term(&mut terms, &current);
            current.clear();
        }
    }
    push_term(&mut terms, &current);
    terms
}

fn push_term(terms: &mut HashSet<String>, token: &str) {
    let term = token.to_lowercase();
    let len = term.chars().count();
    if (3..=64).contains(&len) {
        terms.insert(term);
    }
}

fn trigrams(term: &str) -> Vec<String> {
    let chars: Vec<char> = term.chars().collect();
    if chars.len() < 3 {
        return Vec::new();
    }
    chars
        .windows(3)
        .map(|window| window.iter().collect())
        .collect()
}

fn edit1(word: &str) -> HashSet<String> {
    let chars: Vec<char> = word.chars().collect();
    let n = chars.len();
    let mut out = HashSet::new();
    for i in 0..n {
        let deleted: String = chars[..i].iter().chain(&chars[i + 1..]).collect();
        if deleted.chars().count() >= 3 {
            out.insert(deleted);
        }
    }
    for i in 0..n.saturating_sub(1) {
        let mut swapped = chars.clone();
        swapped.swap(i, i + 1);
        out.insert(swapped.into_iter().collect());
    }
    let alphabet = b"abcdefghijklmnopqrstuvwxyz0123456789";
    for i in 0..n {
        for &byte in alphabet {
            if chars[i] == byte as char {
                continue;
            }
            let mut replaced = chars.clone();
            replaced[i] = byte as char;
            out.insert(replaced.into_iter().collect());
        }
    }
    for i in 0..=n {
        for &byte in alphabet {
            let mut inserted = String::new();
            inserted.extend(chars[..i].iter());
            inserted.push(byte as char);
            inserted.extend(chars[i..].iter());
            out.insert(inserted);
        }
    }
    out.remove(word);
    out
}

fn damerau_levenshtein(left: &str, right: &str) -> usize {
    let a: Vec<char> = left.chars().collect();
    let b: Vec<char> = right.chars().collect();
    let n = a.len();
    let m = b.len();
    if n.abs_diff(m) > 2 {
        return 3;
    }
    let mut rows = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in rows.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in rows[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=n {
        for j in 1..=m {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut value = (rows[i - 1][j] + 1)
                .min(rows[i][j - 1] + 1)
                .min(rows[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                value = value.min(rows[i - 2][j - 2] + 1);
            }
            rows[i][j] = value;
        }
    }
    rows[n][m]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_quotes() {
        assert_eq!(fts5_phrase(r#"foo "bar""#), r#""foo ""bar""""#);
    }

    #[test]
    fn unix_epoch_and_leap_day() {
        assert_eq!(parse_ymd("1970-01-01").unwrap(), 0);
        assert_eq!(parse_ymd("2024-01-01").unwrap(), 1_704_067_200);
        assert!(parse_ymd("2024-02-29").is_ok());
        assert!(parse_ymd("2023-02-29").is_err());
        assert!(parse_ymd("yesterday").is_err());
    }

    #[test]
    fn transposition_is_one_edit() {
        assert_eq!(damerau_levenshtein("invoice", "invioce"), 1);
        assert_eq!(damerau_levenshtein("invoice", "invose"), 2);
    }

    #[test]
    fn parses_operators_and_phrases() {
        let parsed = parse_query(
            r#"from:ada@x.com to:"Bo Lee" subject:"march report" in:INBOX label:work has:attachment is:unread before:2024-02-01 after:2024-01-01 "pay me" leftover"#,
        )
        .unwrap();
        assert_eq!(parsed.from, vec!["ada@x.com"]);
        assert_eq!(parsed.to, vec!["Bo Lee"]);
        assert_eq!(parsed.subject, vec!["march report"]);
        assert_eq!(parsed.folders, vec!["INBOX"]);
        assert_eq!(parsed.labels, vec!["work"]);
        assert!(parsed.has_attachment);
        assert!(parsed.is_unread);
        assert_eq!(parsed.before, Some(parse_ymd("2024-02-01").unwrap()));
        assert_eq!(parsed.after, Some(parse_ymd("2024-01-01").unwrap()));
        assert_eq!(parsed.text_phrases, vec!["pay me", "leftover"]);
        assert!(!parsed.unmatched_flag);
        let Some(match_query) = fts_match(&parsed) else {
            panic!("expected an FTS query");
        };
        assert!(match_query.contains("sender :"));
        assert!(match_query.contains("recipients :"));
        assert!(match_query.contains("subject :"));
        assert!(!match_query.contains("INBOX"));
    }

    #[test]
    fn unknown_flag_is_not_an_fts_injection() {
        let parsed = parse_query("has:nope is:starred").unwrap();
        assert!(parsed.unmatched_flag);
        assert!(fts_match(&parsed).is_none());
    }

    #[test]
    fn rejects_a_bad_date_and_an_open_quote() {
        assert!(parse_query("before:2024-13-01").is_err());
        assert!(parse_query("\"open").is_err());
        assert!(parse_query("from:").is_err());
    }
}
