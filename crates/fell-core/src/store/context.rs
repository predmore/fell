//! An account-scoped, reproducible selection of mail for AI tasks.

use rusqlite::params;
use sha2::{Digest, Sha256};

use crate::{AccountId, Error, MessageId, Result, Store, ThreadId};

pub const DEFAULT_CONTEXT_TOKENS: usize = 12_000;
pub const MAX_CONTEXT_TOKENS: usize = 32_000;
const MAX_CONTEXT_ITEMS: usize = 64;
const MAX_INPUT_BYTES: usize = 64 * 1024;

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
        let snapshot = self.store.conn.unchecked_transaction()?;
        let thread_size: usize = snapshot.query_row(
            "SELECT count(*) FROM messages WHERE account_id = ?1 AND thread_id = ?2",
            params![account.as_str(), thread.as_str()],
            |row| row.get(0),
        )?;
        if thread_size == 0 {
            return Err(Error::UnknownThread);
        }
        let mut statement = snapshot.prepare(
            "SELECT m.message_id, m.from_email, m.date_unix, m.subject,
                    coalesce(substr(m.body_text, 1, ?3), ''),
                    coalesce(length(CAST(m.body_text AS BLOB)) > ?3, 0),
                    EXISTS(SELECT 1 FROM message_bodies b
                        WHERE b.account_id = m.account_id AND b.message_id = m.message_id
                        AND b.html IS NOT NULL AND b.plain IS NULL)
             FROM messages m
             WHERE m.account_id = ?1 AND m.thread_id = ?2
             ORDER BY m.date_unix DESC, m.rowid DESC LIMIT ?4",
        )?;
        let mut rows = statement.query(params![
            account.as_str(),
            thread.as_str(),
            MAX_INPUT_BYTES,
            MAX_CONTEXT_ITEMS
        ])?;
        let mut context = AiContext::default();
        let mut remaining = options.budget_tokens.min(MAX_CONTEXT_TOKENS);
        while remaining > 0
            && let Some(row) = rows.next()?
        {
            let message_id = MessageId(row.get(0)?);
            let subject: String = row.get(3)?;
            let html_only: bool = row.get(6)?;
            let html = if html_only {
                super::bodies::read_body_text(&snapshot, account, message_id.as_str())?
                    .and_then(|parts| parts.html)
            } else {
                None
            };
            let (body, mut truncated) = match html {
                Some(html) => {
                    let truncated = html.len() > MAX_INPUT_BYTES;
                    (html, truncated)
                }
                None => (row.get::<_, String>(4)?, row.get::<_, bool>(5)?),
            };
            let body = &body[..body.floor_char_boundary(MAX_INPUT_BYTES)];
            let paragraphs = fell_render::authored_paragraphs(body, &subject);
            let newest = context.items.is_empty();
            let (text, clipped) = fit_paragraphs(&paragraphs, remaining, newest);
            truncated |= clipped;
            if text.is_empty() && truncated && !newest {
                continue;
            }
            remaining -= text.len();
            context.omitted.truncated += usize::from(truncated);
            context.items.push(ContextItem {
                citation_key: format!("m{}", context.items.len() + 1),
                message_id,
                thread_id: thread.clone(),
                sender: row.get(1)?,
                date_unix: row.get(2)?,
                role: ContextRole::Thread,
                reasons: vec![ContextReason::SameThread],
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
}
