//! An account-scoped, reproducible selection of mail for AI tasks.

use std::collections::HashSet;

use rusqlite::{Connection, Row, params};
use sha2::{Digest, Sha256};

use crate::message::decode_addresses;
use crate::{
    AccountId, BodyState, Error, FolderRole, FolderRoles, MessageId, Result, Store, ThreadId,
};

pub const DEFAULT_CONTEXT_TOKENS: usize = 12_000;
pub const MAX_CONTEXT_TOKENS: usize = 32_000;
pub const MAX_RELATED_CONTEXT_ITEMS: usize = 20;
const MAX_CONTEXT_ITEMS: usize = 64;
const MAX_PLAIN_INPUT_BYTES: usize = 64 * 1024;
const MAX_PARTICIPANT_CANDIDATES: usize = 2_000;
const MAX_PARTICIPANT_SCAN_ROWS: usize = 4_000;
const MAX_RELATED_BODY_CANDIDATES: usize = 2 * MAX_RELATED_CONTEXT_ITEMS;
const CONTEXT_COLUMNS: &str = "m.message_id, m.from_email, m.date_unix, m.subject,
    coalesce(substr(m.body_text, 1, ?3), ''),
    coalesce(length(CAST(m.body_text AS BLOB)) > ?3, 0),
    EXISTS(SELECT 1 FROM message_bodies b
        WHERE b.account_id = m.account_id AND b.message_id = m.message_id
        AND b.html IS NOT NULL AND b.plain IS NULL),
    m.folders, m.thread_id";

#[derive(Debug, Clone, Copy)]
pub struct ContextOptions {
    /// The hard budget for body text, estimated conservatively as one token per
    /// UTF-8 byte. Capped at [`MAX_CONTEXT_TOKENS`].
    pub budget_tokens: usize,
    pub include_related: bool,
    pub related_limit: usize,
}

impl Default for ContextOptions {
    fn default() -> Self {
        Self {
            budget_tokens: DEFAULT_CONTEXT_TOKENS,
            include_related: true,
            related_limit: 8,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextRole {
    Thread,
    Related,
}

impl ContextRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Thread => "thread",
            Self::Related => "related",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextReason {
    SameThread,
    SharedParticipant,
    Semantic,
    ReplyChain,
}

impl ContextReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SameThread => "same_thread",
            Self::SharedParticipant => "shared_participant",
            Self::Semantic => "semantic",
            Self::ReplyChain => "reply_chain",
        }
    }
}

/// A message in the context. All mail-derived fields are untrusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextItem {
    pub citation_key: String,
    pub message_id: MessageId,
    pub thread_id: ThreadId,
    pub sender: String,
    pub date_unix: i64,
    pub role: ContextRole,
    pub reasons: Vec<ContextReason>,
    pub draft: bool,
    pub body_state: BodyState,
    pub text: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OmittedSummary {
    pub thread: usize,
    pub related: usize,
    pub truncated: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AiContext {
    pub items: Vec<ContextItem>,
    pub omitted: OmittedSummary,
}

impl AiContext {
    pub fn estimated_tokens(&self) -> usize {
        self.items.iter().map(|item| item.text.len()).sum()
    }

    /// Neutralize selected bodies and enforce their byte budget again, since
    /// breaking instruction markers can expand the text.
    pub fn neutralize_bodies(&mut self, budget_tokens: usize) {
        let mut remaining = budget_tokens;
        for item in self
            .items
            .iter_mut()
            .filter(|item| item.body_state == BodyState::Stored)
        {
            let mut text = crate::untrusted_mail::neutralize(&item.text);
            let clipped = text.len() > remaining;
            text.truncate(text.floor_char_boundary(remaining));
            remaining -= text.len();
            self.omitted.truncated += usize::from(clipped && !item.truncated);
            item.truncated |= clipped;
            item.text = text;
        }
    }

    /// Includes omissions so a newly synced message can invalidate cached
    /// summaries even when the message itself falls outside the budget.
    pub fn content_hash(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"fell-context-v1\0");
        for item in &self.items {
            hash.update(
                serde_json::json!([
                    item.citation_key,
                    item.message_id.as_str(),
                    item.thread_id.as_str(),
                    item.sender,
                    item.date_unix,
                    item.role.as_str(),
                    item.reasons
                        .iter()
                        .map(|reason| reason.as_str())
                        .collect::<Vec<_>>(),
                    item.draft,
                    item.body_state == BodyState::Pending,
                    item.body_state == BodyState::TooLarge,
                    item.text,
                    item.truncated,
                ])
                .to_string(),
            );
        }
        hash.update(
            serde_json::json!([
                self.omitted.thread,
                self.omitted.related,
                self.omitted.truncated
            ])
            .to_string(),
        );
        hash.finalize().into()
    }
}

/// Encode a context hash for the scoped MCP launch arguments.
pub fn format_context_hash(hash: [u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    hash.into_iter()
        .flat_map(|byte| {
            [
                HEX[(byte >> 4) as usize] as char,
                HEX[(byte & 15) as usize] as char,
            ]
        })
        .collect()
}

pub struct ContextBuilder<'a> {
    store: &'a Store,
}

impl<'a> ContextBuilder<'a> {
    pub fn new(store: &'a Store) -> Self {
        Self { store }
    }

    /// Read one SQLite snapshot, newest first. For equal dates, use the
    /// stored row order. Related mail uses the space left by the thread.
    pub fn build(
        &self,
        account: &AccountId,
        thread: &ThreadId,
        options: ContextOptions,
    ) -> Result<AiContext> {
        self.build_context(account, thread, options, None)
    }

    /// Build and budget the exact text a summary task receives through MCP.
    pub fn build_for_summary(&self, account: &AccountId, thread: &ThreadId) -> Result<AiContext> {
        let snapshot = self.store.conn.unchecked_transaction()?;
        self.build_for_summary_in(&snapshot, account, thread)
    }

    pub(crate) fn build_for_summary_in(
        &self,
        snapshot: &Connection,
        account: &AccountId,
        thread: &ThreadId,
    ) -> Result<AiContext> {
        self.build_task_context(snapshot, account, thread, true)
    }

    /// Build the exact same-thread text a triage task receives through MCP.
    pub fn build_for_triage(&self, account: &AccountId, thread: &ThreadId) -> Result<AiContext> {
        let snapshot = self.store.conn.unchecked_transaction()?;
        self.build_for_triage_in(&snapshot, account, thread)
    }

    pub(crate) fn build_for_triage_in(
        &self,
        snapshot: &Connection,
        account: &AccountId,
        thread: &ThreadId,
    ) -> Result<AiContext> {
        self.build_task_context(snapshot, account, thread, false)
    }

    fn build_task_context(
        &self,
        snapshot: &Connection,
        account: &AccountId,
        thread: &ThreadId,
        include_related: bool,
    ) -> Result<AiContext> {
        let options = ContextOptions {
            include_related,
            ..ContextOptions::default()
        };
        let mut context = self.build_in(snapshot, account, thread, options, None)?;
        context.neutralize_bodies(options.budget_tokens);
        Ok(context)
    }

    /// Read the reply target first, then other messages from the same thread.
    /// The target takes the first item and gets first use of the body budget.
    pub fn build_for_reply(
        &self,
        account: &AccountId,
        thread: &ThreadId,
        reply_to: &MessageId,
        budget_tokens: usize,
    ) -> Result<AiContext> {
        let options = ContextOptions {
            budget_tokens,
            include_related: false,
            ..ContextOptions::default()
        };
        self.build_context(account, thread, options, Some(reply_to))
    }

    fn build_context(
        &self,
        account: &AccountId,
        thread: &ThreadId,
        options: ContextOptions,
        reply_to: Option<&MessageId>,
    ) -> Result<AiContext> {
        let snapshot = self.store.conn.unchecked_transaction()?;
        self.build_in(&snapshot, account, thread, options, reply_to)
    }

    fn build_in(
        &self,
        snapshot: &Connection,
        account: &AccountId,
        thread: &ThreadId,
        options: ContextOptions,
        reply_to: Option<&MessageId>,
    ) -> Result<AiContext> {
        let (thread_size, earliest): (i64, Option<i64>) = snapshot.query_row(
            "SELECT count(*), min(nullif(date_unix, 0))
             FROM messages WHERE account_id = ?1 AND thread_id = ?2",
            params![account.as_str(), thread.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if thread_size == 0 {
            return Err(Error::UnknownThread);
        }
        let roles = self.store.folder_roles(account)?;
        let target_id = reply_to
            .map(|id| {
                super::canonical_id_on(snapshot, account, id)?.ok_or(Error::ReplyTargetUnavailable)
            })
            .transpose()?;
        let mut target = snapshot.prepare_cached(&format!(
            "SELECT {CONTEXT_COLUMNS} FROM messages m
             WHERE m.account_id = ?1 AND m.thread_id = ?2 AND m.message_id = ?4",
        ))?;
        let mut target_rows = target.query(params![
            account.as_str(),
            thread.as_str(),
            MAX_PLAIN_INPUT_BYTES as i64,
            target_id,
        ])?;
        let target_row = target_rows.next()?;
        if target_id.is_some() && target_row.is_none() {
            return Err(Error::ReplyTargetUnavailable);
        }
        let mut statement = snapshot.prepare(&format!(
            "SELECT {CONTEXT_COLUMNS} FROM messages m
             WHERE m.account_id = ?1 AND m.thread_id = ?2 AND m.message_id IS NOT ?5
             ORDER BY m.date_unix DESC, m.rowid DESC LIMIT ?4",
        ))?;
        let mut rows = statement.query(params![
            account.as_str(),
            thread.as_str(),
            MAX_PLAIN_INPUT_BYTES as i64,
            (MAX_CONTEXT_ITEMS - usize::from(target_id.is_some())) as i64,
            target_id,
        ])?;
        let mut reader = ContextRead {
            conn: snapshot,
            account,
            roles: &roles,
            remaining: options.budget_tokens.min(MAX_CONTEXT_TOKENS),
            context: AiContext::default(),
        };
        if let Some(row) = target_row {
            reader.append(row, ContextRole::Thread, ContextReason::SameThread)?;
        }
        while reader.has_room()
            && let Some(row) = rows.next()?
        {
            reader.append(row, ContextRole::Thread, ContextReason::SameThread)?;
        }
        reader.context.omitted.thread = thread_size as usize - reader.context.items.len();
        if options.include_related
            && options.related_limit > 0
            && reader.has_room()
            && let Some(before) = earliest
        {
            let people = reader.thread_people(thread, self.store.delivery_addresses(account)?)?;
            if !people.is_empty() {
                reader.append_earlier(
                    thread,
                    before,
                    options.related_limit.min(MAX_RELATED_CONTEXT_ITEMS),
                    &people,
                )?;
            }
        }
        Ok(reader.context)
    }
}

struct ContextRead<'a> {
    conn: &'a Connection,
    account: &'a AccountId,
    roles: &'a FolderRoles,
    remaining: usize,
    context: AiContext,
}

impl ContextRead<'_> {
    fn has_room(&self) -> bool {
        self.remaining > 0 && self.context.items.len() < MAX_CONTEXT_ITEMS
    }

    fn append(&mut self, row: &Row<'_>, role: ContextRole, reason: ContextReason) -> Result<()> {
        let message_id = MessageId(row.get(0)?);
        let subject: String = row.get(3)?;
        let html = if row.get::<_, bool>(6)? {
            super::bodies::read_body_text(self.conn, self.account, message_id.as_str())?
                .and_then(|parts| parts.html)
        } else {
            None
        };
        let (body, is_html, mut truncated) = match html {
            Some(html) => (html, true, false),
            None => (row.get::<_, String>(4)?, false, row.get::<_, bool>(5)?),
        };
        let body_state = if body.is_empty() {
            super::bodies::reader_states(self.conn, self.account, message_id.as_str())?.0
        } else {
            BodyState::Stored
        };
        let paragraphs = if is_html {
            // Parse the stored part before budgeting its authored text.
            fell_render::authored_html_paragraphs(&body, &subject)
        } else {
            let body = &body[..body.floor_char_boundary(MAX_PLAIN_INPUT_BYTES)];
            fell_render::authored_paragraphs(body, &subject)
        };
        let newest = self.context.items.is_empty();
        let (text, clipped) = fit_paragraphs(&paragraphs, self.remaining, newest);
        truncated |= clipped;
        if text.is_empty() && (role == ContextRole::Related || (truncated && !newest)) {
            return Ok(());
        }
        self.remaining -= text.len();
        self.context.omitted.truncated += usize::from(truncated);
        let folders = row.get::<_, String>(7)?;
        let has_role = |role| {
            folders
                .split('\u{1e}')
                .any(|folder| self.roles.is(role, folder))
        };
        self.context.items.push(ContextItem {
            citation_key: format!("m{}", self.context.items.len() + 1),
            message_id,
            thread_id: ThreadId(row.get(8)?),
            sender: row.get(1)?,
            date_unix: row.get(2)?,
            role,
            reasons: vec![reason],
            draft: has_role(FolderRole::Drafts) && !has_role(FolderRole::Sent),
            body_state,
            text,
            truncated,
        });
        Ok(())
    }

    fn thread_people(
        &self,
        thread: &ThreadId,
        delivery_addresses: Vec<String>,
    ) -> Result<HashSet<String>> {
        let address: String = self.conn.query_row(
            "SELECT email FROM accounts WHERE id = ?1",
            [self.account.as_str()],
            |row| row.get(0),
        )?;
        let mut own: HashSet<_> = delivery_addresses.into_iter().collect();
        own.insert(address.trim().to_ascii_lowercase());
        let mut people = HashSet::new();
        let mut statement = self.conn.prepare_cached(
            "SELECT from_email, to_line, cc_line, arrived_via, folders FROM messages
             WHERE account_id = ?1 AND thread_id = ?2
            ORDER BY date_unix DESC, rowid DESC",
        )?;
        let mut rows = statement.query(params![self.account.as_str(), thread.as_str()])?;
        let mut participants_left = MAX_CONTEXT_ITEMS;
        // Older messages can establish an alias even after the recent
        // participant window is full. This query reads only headers.
        while let Some(row) = rows.next()? {
            own.extend(
                super::split_field(&row.get::<_, String>(3)?)
                    .into_iter()
                    .map(|address| address.trim().to_ascii_lowercase()),
            );
            let folders = row.get::<_, String>(4)?;
            if folders.split('\u{1e}').any(|folder| {
                matches!(
                    self.roles.role_of(folder),
                    Some(FolderRole::Sent | FolderRole::Drafts)
                )
            }) {
                own.insert(row.get::<_, String>(0)?.trim().to_ascii_lowercase());
            }
            if participants_left > 0 {
                people.extend(participants(row, 0)?);
                participants_left -= 1;
            }
        }
        people.retain(|address| !own.contains(address));
        Ok(people)
    }

    fn earlier_ids(
        &self,
        thread: &ThreadId,
        before: i64,
        people: &HashSet<String>,
    ) -> Result<Vec<MessageId>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT message_id, from_email, to_line, cc_line, folders FROM messages
             WHERE account_id = ?1 AND thread_id <> ?2 AND date_unix <> 0 AND date_unix < ?3
             ORDER BY date_unix DESC, rowid DESC LIMIT ?4",
        )?;
        let mut rows = statement.query(params![
            self.account.as_str(),
            thread.as_str(),
            before,
            MAX_PARTICIPANT_SCAN_ROWS as i64
        ])?;
        let mut ids = Vec::new();
        let mut eligible = 0;
        while ids.len() < MAX_RELATED_BODY_CANDIDATES
            && eligible < MAX_PARTICIPANT_CANDIDATES
            && let Some(row) = rows.next()?
        {
            let folders = row.get::<_, String>(4)?;
            let excluded = folders.split('\u{1e}').any(|folder| {
                matches!(
                    self.roles.role_of(folder),
                    Some(FolderRole::Trash | FolderRole::Junk | FolderRole::Drafts)
                )
            });
            if excluded {
                continue;
            }
            eligible += 1;
            if participants(row, 1)?.any(|address| people.contains(&address)) {
                ids.push(MessageId(row.get(0)?));
            }
        }
        Ok(ids)
    }

    fn append_earlier(
        &mut self,
        thread: &ThreadId,
        before: i64,
        limit: usize,
        people: &HashSet<String>,
    ) -> Result<()> {
        let candidates = self.earlier_ids(thread, before, people)?;
        let previous = self.context.items.len();
        let conn = self.conn;
        let mut statement = conn.prepare_cached(&format!(
            "SELECT {CONTEXT_COLUMNS} FROM messages m
             WHERE m.account_id = ?1 AND m.message_id = ?2",
        ))?;
        let mut tried = 0;
        for id in &candidates {
            if !self.has_room() || self.context.items.len() - previous >= limit {
                break;
            }
            tried += 1;
            let mut rows = statement.query(params![
                self.account.as_str(),
                id.as_str(),
                MAX_PLAIN_INPUT_BYTES as i64
            ])?;
            if let Some(row) = rows.next()? {
                self.append(row, ContextRole::Related, ContextReason::SharedParticipant)?;
            }
        }
        let included = self.context.items.len() - previous;
        let remaining_slots = limit - included;
        self.context.omitted.related =
            tried - included + remaining_slots.min(candidates.len() - tried);
        Ok(())
    }
}

fn participants(row: &Row<'_>, from_column: usize) -> Result<impl Iterator<Item = String> + use<>> {
    let from = row.get::<_, String>(from_column)?;
    let to = row.get::<_, String>(from_column + 1)?;
    let cc = row.get::<_, String>(from_column + 2)?;
    Ok(std::iter::once(from)
        .chain(
            decode_addresses(&to)
                .into_iter()
                .chain(decode_addresses(&cc))
                .map(|address| address.email),
        )
        .map(|address| address.trim().to_ascii_lowercase())
        .filter(|address| !address.is_empty()))
}

fn fit_paragraphs(paragraphs: &[String], budget: usize, keep_prefix: bool) -> (String, bool) {
    let mut text = String::new();
    for paragraph in paragraphs {
        let separator = if text.is_empty() { "" } else { "\n\n" };
        if separator.len() + paragraph.len() > budget - text.len() {
            if text.is_empty() && keep_prefix {
                text.push_str(paragraph[..paragraph.floor_char_boundary(budget)].trim_end());
            }
            return (text, true);
        }
        text.push_str(separator);
        text.push_str(paragraph);
    }
    (text, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        store: Store,
        account: AccountId,
        thread: ThreadId,
    }

    impl Fixture {
        fn new() -> Self {
            let store = Store::open_in_memory().unwrap();
            let account = crate::test_support::mailbox::account();
            store.upsert_account(&account).unwrap();
            Self {
                store,
                account: account.id,
                thread: ThreadId("fixture-thread".into()),
            }
        }

        fn insert(&self, id: &str, date: i64, body: &str) {
            self.store.conn.execute(
                "INSERT INTO messages (account_id, message_id, remote_id, thread_id, references_header,
                 from_email, subject, date_unix, snippet, body_text)
                 VALUES (?1, ?2, ?2, ?3, '', 'ada@example.test', 'Project notes', ?4, '', ?5)",
                params![self.account.as_str(), id, self.thread.as_str(), date, body],
            ).unwrap();
        }

        fn build(&self, budget_tokens: usize) -> AiContext {
            ContextBuilder::new(&self.store)
                .build(
                    &self.account,
                    &self.thread,
                    ContextOptions {
                        budget_tokens,
                        ..ContextOptions::default()
                    },
                )
                .unwrap()
        }

        fn store_html(&self, id: &str, html: String) {
            use crate::store::bodies::{StoredParts, Write, write};

            let parts = crate::MessageParts {
                html: Some(html),
                ..crate::MessageParts::default()
            };
            write(
                &self.store.conn,
                &self.account,
                id,
                &StoredParts::new(&parts),
                Write::Replace,
            )
            .unwrap();
        }
    }

    #[test]
    fn newest_wins_and_body_budget_is_hard() {
        let fixture = Fixture::new();
        fixture.insert("older@example.test", 1, "Original line");
        fixture.insert("newest@example.test", 2, "你好朋友\n\nSecond paragraph");
        for budget in 1..80 {
            let context = fixture.build(budget);
            assert!(context.estimated_tokens() <= budget);
            assert_eq!(context.items[0].message_id.as_str(), "newest@example.test");
        }
        let short = fixture.build(7);
        assert_eq!(short.items[0].text, "你好");
        assert!(short.items[0].truncated);
        assert_eq!(short.omitted.thread, 1);
        assert_eq!(fixture.build(13).items[0].text, "你好朋友");
        assert_eq!(fixture.build(0).omitted.thread, 2);
    }

    #[test]
    fn reply_target_wins_over_newer_messages_and_can_be_a_stored_alias() {
        let fixture = Fixture::new();
        fixture.insert("target@example.test", 0, "你好朋友");
        for index in 1..=MAX_CONTEXT_ITEMS {
            fixture.insert(
                &format!("newer-{index}@example.test"),
                index as i64,
                "Newer",
            );
        }
        fixture
            .store
            .conn
            .execute(
                "INSERT INTO message_aliases (account_id, message_id, canonical_message_id)
             VALUES (?1, 'alias@example.test', 'target@example.test')",
                [fixture.account.as_str()],
            )
            .unwrap();
        let builder = ContextBuilder::new(&fixture.store);
        let target = MessageId::new("alias@example.test");
        let build = |budget| {
            builder
                .build_for_reply(&fixture.account, &fixture.thread, &target, budget)
                .unwrap()
        };
        let full = build(2_000);
        assert_eq!(full.items.len(), MAX_CONTEXT_ITEMS);
        assert_eq!(full.omitted.thread, 1);
        assert_eq!(full.items[0].message_id.as_str(), "target@example.test");
        assert_eq!(full.items[0].citation_key, "m1");
        assert_eq!(full.items[1].date_unix, MAX_CONTEXT_ITEMS as i64);
        let short = build(7);
        assert_eq!(short.items.len(), 1);
        assert_eq!(short.items[0].text, "你好");
        assert!(short.items[0].truncated);
    }

    #[test]
    fn reply_target_must_be_in_the_selected_thread() {
        let fixture = Fixture::new();
        fixture.insert("root@example.test", 0, "Root");
        fixture.insert("other@example.test", 1, "Other");
        fixture.store.conn.execute(
            "UPDATE messages SET thread_id = 'other-thread' WHERE message_id = 'other@example.test'",
            [],
        ).unwrap();
        let builder = ContextBuilder::new(&fixture.store);
        for id in ["other@example.test", "missing@example.test"] {
            assert!(matches!(
                builder.build_for_reply(
                    &fixture.account,
                    &fixture.thread,
                    &MessageId::new(id),
                    200
                ),
                Err(Error::ReplyTargetUnavailable)
            ));
        }
    }

    #[test]
    fn context_is_deterministic_and_drops_reply_history() {
        let fixture = Fixture::new();
        fixture.insert("older@example.test", 1, "Original line");
        fixture.insert(
            "newest@example.test",
            1,
            "On Monday, Ada wrote:\r\n> Original line\r\nYes.\r\n\r\n-- \r\n\r\nPrivate signature",
        );
        let context = fixture.build(200);
        assert_eq!(context.items[0].citation_key, "m1");
        assert_eq!(context.items[0].text, "Yes.");
        assert_eq!(context.items[1].citation_key, "m2");
        assert_eq!(context.items[1].text, "Original line");
        assert_eq!(context.items[0].reasons, vec![ContextReason::SameThread]);
        assert_eq!(context, fixture.build(200));
        assert_eq!(context.content_hash(), fixture.build(200).content_hash());
        let tight = fixture.build(4).content_hash();
        fixture.insert("backfill@example.test", 0, "Backfill");
        assert_ne!(tight, fixture.build(4).content_hash());
        assert!(matches!(
            ContextBuilder::new(&fixture.store).build(
                &AccountId("other".into()),
                &fixture.thread,
                ContextOptions::default(),
            ),
            Err(Error::UnknownThread)
        ));
    }

    #[test]
    fn stored_html_and_mail_state_are_preserved_in_context() {
        use crate::store::bodies::mark_withheld;

        let fixture = Fixture::new();
        let conn = &fixture.store.conn;
        fixture.insert(
            "html@example.test",
            1,
            "Thanks! On Monday, Ada wrote: Lunch?",
        );
        fixture.store_html(
            "html@example.test",
            "Thanks!<br><div class=\"gmail_quote\">On Monday, Ada wrote:\
             <blockquote>Lunch?</blockquote></div>"
                .into(),
        );
        fixture.insert("missing@example.test", 2, "");
        conn.execute(
            "UPDATE messages SET body_text = NULL, folders = 'Drafts'
             WHERE message_id = 'missing@example.test'",
            [],
        )
        .unwrap();
        mark_withheld(conn, &fixture.account, "missing@example.test").unwrap();

        let context = fixture.build(200);
        assert_eq!(context.items[0].body_state, BodyState::TooLarge);
        assert!(context.items[0].draft);
        assert_eq!(context.items[1].text, "Thanks!");
    }

    #[test]
    fn html_styles_and_quotes_do_not_consume_the_body_budget() {
        let fixture = Fixture::new();
        fixture.insert("html@example.test", 1, "Thanks!");
        fixture.store_html(
            "html@example.test",
            format!(
                "<html><head><style>/* {} */</style></head><body><p>Thanks!</p><blockquote>{}</blockquote></body></html>",
                "x".repeat(MAX_PLAIN_INPUT_BYTES),
                "Old reply ".repeat(MAX_PLAIN_INPUT_BYTES / 10),
            ),
        );
        let context = fixture.build("Thanks!".len());
        assert_eq!(context.items[0].text, "Thanks!");
        assert!(!context.items[0].truncated);
        assert_eq!(context.omitted.truncated, 0);
    }

    #[test]
    fn earlier_public_participants_fill_the_budget_after_the_thread() {
        let fixture = Fixture::new();
        fixture.insert("new@example.test", 10, "Here");
        fixture.insert("sender@example.test", 3, "Older sender mail");
        fixture.insert("recipient@example.test", 4, "Older recipient mail");
        fixture.insert("bcc@example.test", 5, "Private recipient only");
        fixture.insert("own@example.test", 6, "Only the mailbox matches");
        fixture.insert("trash@example.test", 7, "Trashed mail");
        fixture.insert("future@example.test", 11, "Later mail");
        let conn = &fixture.store.conn;
        conn.execute_batch(
            "UPDATE messages SET thread_id = 'earlier-threads' WHERE message_id <> 'new@example.test';
             UPDATE messages SET from_email = 'other@example.test', to_line = 'me@bench.test'
             WHERE message_id IN ('recipient@example.test', 'own@example.test', 'bcc@example.test');
             UPDATE messages SET to_line = 'Ada' || char(31) || 'ADA@example.test'
             WHERE message_id = 'recipient@example.test';
             UPDATE messages SET bcc_line = 'ada@example.test' WHERE message_id = 'bcc@example.test';
             UPDATE messages SET to_line = 'me@bench.test' WHERE message_id = 'new@example.test';
             UPDATE messages SET folders = 'Trash' WHERE message_id = 'trash@example.test';",
        )
        .unwrap();

        let context = fixture.build(500);
        assert_eq!(
            context
                .items
                .iter()
                .map(|item| item.message_id.as_str())
                .collect::<Vec<_>>(),
            [
                "new@example.test",
                "recipient@example.test",
                "sender@example.test"
            ],
        );
        for item in &context.items[1..] {
            assert_eq!(item.role, ContextRole::Related);
            assert_eq!(item.reasons, [ContextReason::SharedParticipant]);
            assert_eq!(item.thread_id.as_str(), "earlier-threads");
        }
        assert_eq!(context.content_hash(), fixture.build(500).content_hash());
        assert_eq!(fixture.build(4).items.len(), 1);
        let builder = ContextBuilder::new(&fixture.store);
        for (include_related, related_limit, expected) in [(false, 20, 1), (true, 1, 2)] {
            assert_eq!(
                builder
                    .build(
                        &fixture.account,
                        &fixture.thread,
                        ContextOptions {
                            include_related,
                            related_limit,
                            ..ContextOptions::default()
                        },
                    )
                    .unwrap()
                    .items
                    .len(),
                expected,
            );
        }
    }

    #[test]
    fn related_limit_counts_messages_with_usable_text() {
        let fixture = Fixture::new();
        fixture.insert("current@example.test", 10, "Here");
        fixture.insert("missing@example.test", 7, "");
        fixture.insert("quoted@example.test", 6, "> Just quoted history");
        fixture.insert("earlier@example.test", 5, "Earlier authored message");
        fixture
            .store
            .conn
            .execute_batch(
                "UPDATE messages SET thread_id = 'earlier-thread' WHERE date_unix < 10;
                 UPDATE messages SET body_text = NULL WHERE message_id = 'missing@example.test';",
            )
            .unwrap();
        let context = ContextBuilder::new(&fixture.store)
            .build(
                &fixture.account,
                &fixture.thread,
                ContextOptions {
                    related_limit: 1,
                    ..ContextOptions::default()
                },
            )
            .unwrap();
        assert_eq!(context.items.len(), 2);
        assert_eq!(context.items[1].message_id.as_str(), "earlier@example.test");
        assert_eq!(context.omitted.related, 2);
    }

    #[test]
    fn an_own_alias_does_not_make_unrelated_mail_a_participant_match() {
        let fixture = Fixture::new();
        fixture.insert("sent@example.test", 11, "Sent from my alias");
        fixture.insert("draft@example.test", 14, "Draft from another alias");
        fixture.insert("reply@example.test", 15, "Thanks");
        // The older Sent copy falls outside the recent participant and body
        // windows. The long messages leave enough budget for related mail.
        let long = "x".repeat(600);
        for index in 0..MAX_CONTEXT_ITEMS {
            fixture.insert(&format!("long-{index}@example.test"), 13, &long);
        }
        fixture.insert("shared@example.test", 3, "Earlier conversation with Bob");
        fixture.insert(
            "send-alias@example.test",
            4,
            "Only the sender alias matches",
        );
        fixture.insert(
            "delivery-alias@example.test",
            5,
            "Only the delivery alias matches",
        );
        fixture.insert(
            "draft-alias@example.test",
            7,
            "Only the draft alias matches",
        );
        fixture.insert(
            "evidence@example.test",
            6,
            "Shows the other delivery address",
        );
        fixture.store.conn.execute_batch(
            "UPDATE messages SET thread_id = 'other-thread', from_email = 'unrelated@example.test'
             WHERE date_unix < 10;
             UPDATE messages SET from_email = 'bob@example.test'
             WHERE message_id IN ('reply@example.test', 'shared@example.test');
             UPDATE messages SET from_email = 'ME@sent-alias.test', folders = 'Sent',
                    to_line = 'bob@example.test' WHERE message_id = 'sent@example.test';
             UPDATE messages SET from_email = 'me@draft-alias.test', folders = 'Drafts'
             WHERE message_id = 'draft@example.test';
             UPDATE messages SET cc_line = 'me@sent-alias.test'
             WHERE message_id = 'reply@example.test';
             UPDATE messages SET to_line = 'me@sent-alias.test'
             WHERE message_id = 'send-alias@example.test';
             UPDATE messages SET to_line = 'me@draft-alias.test'
             WHERE message_id = 'draft-alias@example.test';
             UPDATE messages SET to_line = 'me@delivery-alias.test'
             WHERE message_id IN ('reply@example.test', 'delivery-alias@example.test');
             UPDATE messages SET arrived_via = '  ME@Delivery-Alias.test  '
             WHERE message_id = 'evidence@example.test';",
        ).unwrap();

        let context = fixture.build(500);
        assert_eq!(
            context
                .items
                .iter()
                .map(|item| item.message_id.as_str())
                .collect::<Vec<_>>(),
            [
                "reply@example.test",
                "draft@example.test",
                "shared@example.test"
            ],
        );
    }

    #[test]
    fn only_eligible_mail_counts_as_a_candidate_and_the_scan_stays_bounded() {
        let fixture = Fixture::new();
        fixture.insert(
            "anchor@example.test",
            MAX_PARTICIPANT_SCAN_ROWS as i64 + 10,
            "Here",
        );
        fixture.insert("outside-scan@example.test", 1, "Very old mail");
        fixture.insert(
            "inside-scan@example.test",
            (MAX_PARTICIPANT_SCAN_ROWS - MAX_PARTICIPANT_CANDIDATES) as i64 + 1,
            "Earlier conversation",
        );
        fixture
            .store
            .conn
            .execute(
                "UPDATE messages SET thread_id = 'old-thread' WHERE message_id IN
             ('outside-scan@example.test', 'inside-scan@example.test')",
                [],
            )
            .unwrap();
        fixture
            .store
            .conn
            .execute(
                "WITH RECURSIVE dates(day) AS (
                 SELECT 2 UNION ALL SELECT day + 1 FROM dates WHERE day <= ?2
             )
             INSERT INTO messages (account_id, message_id, remote_id, thread_id, references_header,
                   from_email, subject, date_unix, snippet, body_text)
             SELECT ?1, 'filler-' || day, 'filler-' || day, 'filler-thread', '',
                    'other@example.test', '', day, '', NULL FROM dates",
                params![fixture.account.as_str(), MAX_PARTICIPANT_SCAN_ROWS as i64],
            )
            .unwrap();
        let context = fixture.build(500);
        assert_eq!(context.items.len(), 1);
        assert_eq!(context.items[0].message_id.as_str(), "anchor@example.test");

        fixture
            .store
            .conn
            .execute(
                "UPDATE messages SET folders = 'Junk' WHERE thread_id = 'filler-thread'",
                [],
            )
            .unwrap();
        let context = fixture.build(500);
        assert_eq!(context.items.len(), 2);
        assert_eq!(
            context.items[1].message_id.as_str(),
            "inside-scan@example.test"
        );
    }
}
