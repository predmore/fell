//! An account-scoped, reproducible selection of mail for AI tasks.

use rusqlite::params;
use sha2::{Digest, Sha256};

use crate::{AccountId, BodyState, Error, FolderRole, MessageId, Result, Store, ThreadId};

pub const DEFAULT_CONTEXT_TOKENS: usize = 12_000;
pub const MAX_CONTEXT_TOKENS: usize = 32_000;
const MAX_CONTEXT_ITEMS: usize = 64;
const MAX_PLAIN_INPUT_BYTES: usize = 64 * 1024;
const CONTEXT_COLUMNS: &str = "m.message_id, m.from_email, m.date_unix, m.subject,
    coalesce(substr(m.body_text, 1, ?3), ''),
    coalesce(length(CAST(m.body_text AS BLOB)) > ?3, 0),
    EXISTS(SELECT 1 FROM message_bodies b
        WHERE b.account_id = m.account_id AND b.message_id = m.message_id
        AND b.html IS NOT NULL AND b.plain IS NULL),
    m.folders";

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
        let thread_size = snapshot.query_row(
            "SELECT count(*) FROM messages WHERE account_id = ?1 AND thread_id = ?2",
            params![account.as_str(), thread.as_str()],
            |row| row.get::<_, i64>(0),
        )? as usize;
        if thread_size == 0 {
            return Err(Error::UnknownThread);
        }
        let roles = self.store.folder_roles(account)?;
        let target_id = reply_to
            .map(|id| {
                super::canonical_id_on(&snapshot, account, id)?.ok_or(Error::ReplyTargetUnavailable)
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
        let mut target_row = target_rows.next()?;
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
        let mut context = AiContext::default();
        let mut remaining = options.budget_tokens.min(MAX_CONTEXT_TOKENS);
        loop {
            let row = match target_row.take() {
                Some(row) => row,
                None if remaining > 0 => match rows.next()? {
                    Some(row) => row,
                    None => break,
                },
                None => break,
            };
            let message_id = MessageId(row.get(0)?);
            let subject: String = row.get(3)?;
            let html_only: bool = row.get(6)?;
            let html = if html_only {
                super::bodies::read_body_text(&snapshot, account, message_id.as_str())?
                    .and_then(|parts| parts.html)
            } else {
                None
            };
            let (body, is_html, mut truncated) = match html {
                Some(html) => (html, true, false),
                None => (row.get::<_, String>(4)?, false, row.get::<_, bool>(5)?),
            };
            let body_state = if body.is_empty() {
                super::bodies::reader_states(&snapshot, account, message_id.as_str())?.0
            } else {
                BodyState::Stored
            };
            let paragraphs = if is_html {
                // Stored parts already have a decompressed size limit. Parse
                // the whole part so a long stylesheet or quote cannot hide
                // a short, complete reply from the budget.
                fell_render::authored_html_paragraphs(&body, &subject)
            } else {
                let body = &body[..body.floor_char_boundary(MAX_PLAIN_INPUT_BYTES)];
                fell_render::authored_paragraphs(body, &subject)
            };
            let newest = context.items.is_empty();
            let (text, clipped) = fit_paragraphs(&paragraphs, remaining, newest);
            truncated |= clipped;
            if text.is_empty() && truncated && !newest {
                continue;
            }
            remaining -= text.len();
            context.omitted.truncated += usize::from(truncated);
            let folders = row.get::<_, String>(7)?;
            let has_role = |role| folders.split('\u{1e}').any(|folder| roles.is(role, folder));
            context.items.push(ContextItem {
                citation_key: format!("m{}", context.items.len() + 1),
                message_id,
                thread_id: thread.clone(),
                sender: row.get(1)?,
                date_unix: row.get(2)?,
                role: ContextRole::Thread,
                reasons: vec![ContextReason::SameThread],
                draft: has_role(FolderRole::Drafts) && !has_role(FolderRole::Sent),
                body_state,
                text,
                truncated,
            });
        }
        context.omitted.thread = thread_size - context.items.len();
        Ok(context)
    }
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
}
