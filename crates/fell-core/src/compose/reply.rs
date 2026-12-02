//! Reply, reply all and forward: the fields, References, and quoted
//! original a new draft starts from.
//!
//! Nothing here reads or writes the mailbox. The caller looks the parent up
//! and starts the draft.

use std::{collections::HashSet, fmt::Write as _};

use crate::{FolderRole, FolderRoles};

use crate::message::{Address, Message, MessageId};
use fell_render::{QUOTE_PRE, QuoteTable, QuoteTableSlot, write_quote_cell_span};

use super::frontmatter::DraftFields;
use super::markdown::{Block, BlockBody, Inline, escape, html_to_doc};
use super::mime::{parse_quote_date, quote_date_at};

/// Which kind of answer a draft starts as.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReplyKind {
    Reply,
    ReplyAll,
    Forward,
}

/// One selected line and the nesting supplied by the reader. A literal
/// `>` in `text` is part of the selection at this depth.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuoteLine {
    pub depth: u8,
    pub text: String,
}

/// Structure the reader can supply for a selection, including the shared
/// grid for the two MIME representations of a table.
pub enum QuoteBlock {
    Lines(Vec<QuoteLine>),
    Code {
        depth: u8,
        text: String,
    },
    Table {
        depth: u8,
        header: bool,
        grid: QuoteTable<String>,
    },
}

/// What a reply or forward keeps beside its fields. Fell sets these; the
/// draft file does not carry them, so an edit cannot change them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReplyParts {
    /// The sent message's References, oldest first, ending with the parent.
    /// Empty for a new message or a forward.
    pub references: Vec<String>,
    /// The quoted original as plain text. Sent after the body in the
    /// text/plain part.
    pub quote_text: String,
    /// The same quote as HTML. Sent after the body in the HTML part, and
    /// painted collapsed below the draft.
    pub quote_html: String,
    /// The draft was started before the original's Reply-To was verified.
    pub reply_to_unverified: bool,
    /// The quote is a selected excerpt of the original, not all of it.
    pub quote_excerpt: bool,
}

impl ReplyParts {
    pub fn is_empty(&self) -> bool {
        self.references.is_empty()
            && self.quote_text.is_empty()
            && self.quote_html.is_empty()
            && !self.reply_to_unverified
    }

    /// Quote only `excerpt` of `parent`, text the person selected, under
    /// the same "On …, … wrote:" line. A blank excerpt keeps the whole quote.
    pub fn quote_excerpt(&mut self, parent: &Message, offset: i64, excerpt: &[QuoteLine]) {
        self.set_quote_excerpt(parent, offset, excerpt, &[]);
    }

    pub fn set_quote_excerpt(
        &mut self,
        parent: &Message,
        offset: i64,
        excerpt: &[QuoteLine],
        blocks: &[QuoteBlock],
    ) {
        let table_excerpt;
        let excerpt = if blocks
            .iter()
            .any(|block| matches!(block, QuoteBlock::Table { .. }))
        {
            table_excerpt = excerpt_with_tables(blocks);
            &table_excerpt
        } else {
            excerpt
        };
        let Some(first) = excerpt.iter().position(|line| !line.text.trim().is_empty()) else {
            return;
        };
        let last = excerpt
            .iter()
            .rposition(|line| !line.text.trim().is_empty())
            .expect("at least one selected line");
        let excerpt = &excerpt[first..=last];
        let intro = reply_intro(parent, offset);
        let mut text = format!("{intro}\n");
        for line in excerpt {
            text.push('>');
            let start = text.len();
            for _ in 0..line.depth {
                text.push_str("> ");
            }
            if line.text.is_empty() {
                text.truncate(start + text[start..].trim_end().len());
            } else {
                if line.depth == 0 {
                    text.push(' ');
                }
                text.push_str(&line.text);
            }
            text.push('\n');
        }
        self.quote_text = text;
        let intro = escape(&intro);
        self.quote_html = if blocks.is_empty() {
            quote_html(&intro, excerpt_depths(excerpt))
        } else {
            structured_quote(&intro, |out| write_excerpt_blocks(blocks, out))
        };
        self.quote_excerpt = true;
    }

    /// Logical lines shown in the excerpt, including nested quoted text.
    pub(super) fn excerpt_lines(
        &self,
        structured: Option<&fell_render::StyledDocument>,
    ) -> Option<usize> {
        if !self.quote_excerpt {
            return None;
        }
        // The HTML keeps literal `>` lines distinct from quote prefixes.
        let count = if let Some(quote) = structured {
            structured_excerpt_lines(quote.blocks.get(1..)?)
        } else {
            let quote = html_to_doc(&self.quote_html);
            count_excerpt_lines(quote.blocks.get(1..)?)
        };
        (count != 0).then_some(count)
    }
}

fn structured_excerpt_lines(blocks: &[fell_render::Block]) -> usize {
    use fell_render::Block;
    blocks
        .iter()
        .map(|block| match block {
            Block::Quote { blocks } => structured_excerpt_lines(blocks),
            Block::Table { header, rows, .. } => std::iter::once(header)
                .chain(rows)
                .filter(|row| row.iter().any(|cell| !cell.is_empty()))
                .count(),
            _ => fell_render::StyledDocument::blocks_text(std::slice::from_ref(block))
                .lines()
                .filter(|line| !line.trim().is_empty())
                .count(),
        })
        .sum()
}

fn count_excerpt_lines(blocks: &[Block]) -> usize {
    let lines = |text: &str| text.lines().filter(|line| !line.trim().is_empty()).count();
    blocks
        .iter()
        .map(|block| match &block.body {
            BlockBody::Quote { blocks } => count_excerpt_lines(blocks),
            BlockBody::Code { text } => lines(text),
            BlockBody::Paragraph { inlines, .. } => inlines
                .iter()
                .map(|inline| match inline {
                    Inline::Text(text) => lines(text),
                    _ => 0,
                })
                .sum(),
            _ => 0,
        })
        .sum()
}

/// A reply or forward, ready to start as a draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplyStart {
    pub fields: DraftFields,
    pub parts: ReplyParts,
}

/// The most ids a References header keeps. The first (the thread's root)
/// and the newest are kept; ids in between go first.
pub const MAX_REFERENCES: usize = 20;

/// An id longer than this is not a Message-ID worth sending on.
const MAX_ID_LEN: usize = 250;

/// Start a `kind` answer to `parent` from `from`, with the quote's dates in
/// UTC. `own` starts with the account address and includes any aliases to
/// exclude when adding the original recipients.
/// `roles` are the account's folder roles, which say whether `parent` is a
/// Sent copy.
pub fn start_reply(
    kind: ReplyKind,
    parent: &Message,
    from: &str,
    own: &[String],
    roles: &FolderRoles,
) -> ReplyStart {
    start_reply_in_zone(kind, parent, from, own, 0, roles)
}

/// [`start_reply`] with the quote's dates in the person's zone, `offset`
/// seconds east of UTC at the time the original was sent.
pub fn start_reply_in_zone(
    kind: ReplyKind,
    parent: &Message,
    from: &str,
    own: &[String],
    offset: i64,
    roles: &FolderRoles,
) -> ReplyStart {
    let subject = &parent.headers.subject;
    let parent_id = parent.headers.message_id.as_str();
    match kind {
        ReplyKind::Reply | ReplyKind::ReplyAll => {
            let recipients = route_reply(parent, own, kind == ReplyKind::ReplyAll, roles);
            let (quote_text, quote_html) = reply_quote(parent, offset);
            ReplyStart {
                fields: DraftFields {
                    from: from.to_string(),
                    to: recipients.to,
                    cc: recipients.cc,
                    subject: reply_subject(subject),
                    in_reply_to: Some(parent_id.to_string()).filter(|id| !id.is_empty()),
                    ..DraftFields::default()
                },
                parts: ReplyParts {
                    references: reply_references(parent, parent_id),
                    quote_text,
                    quote_html,
                    reply_to_unverified: recipients.withheld,
                    quote_excerpt: false,
                },
            }
        }
        ReplyKind::Forward => {
            let (quote_text, quote_html) = forward_quote(parent, offset);
            ReplyStart {
                fields: DraftFields {
                    from: from.to_string(),
                    subject: forward_subject(subject),
                    ..DraftFields::default()
                },
                parts: ReplyParts {
                    references: Vec::new(),
                    quote_text,
                    quote_html,
                    reply_to_unverified: false,
                    quote_excerpt: false,
                },
            }
        }
    }
}

/// `Re: ` and the subject without its reply and forward markers, so a reply
/// to `Re: Plans` is `Re: Plans`, not `Re: Re: Plans`.
pub fn reply_subject(subject: &str) -> String {
    prefixed("Re:", subject)
}

/// `Fwd: ` and the subject without its reply and forward markers.
pub fn forward_subject(subject: &str) -> String {
    prefixed("Fwd:", subject)
}

fn prefixed(marker: &str, subject: &str) -> String {
    let rest = crate::threading::strip_reply_markers(&one_line(subject));
    if rest.is_empty() {
        marker.to_string()
    } else {
        format!("{marker} {rest}")
    }
}

/// Prefer recorded deliveries to matching recipient headers. The first
/// configured identity is the fallback when the message names none.
pub fn reply_identity<'a>(
    parent: &Message,
    identities: &'a [crate::Identity],
) -> Option<&'a crate::Identity> {
    parent
        .arrived_via
        .iter()
        .map(String::as_str)
        .chain(
            parent
                .to
                .iter()
                .chain(&parent.cc)
                .map(|address| address.email.as_str()),
        )
        .find_map(|address| {
            identities
                .iter()
                .find(|identity| identity.address.eq_ignore_ascii_case(address.trim()))
        })
        .or_else(|| identities.first())
}

/// The person's own addresses for a reply to `parent`: the account's, the
/// aliases this copy arrived through (Delivered-To and the like), and the
/// sender of a copy in Sent, which the person sent from some address of
/// theirs. A mailing list the copy arrived through is not theirs, so a reply
/// all still goes to it.
pub fn own_addresses(parent: &Message, account_email: &str, roles: &FolderRoles) -> Vec<String> {
    let list = parent.list_id.as_deref().map(|id| {
        id.trim()
            .trim_start_matches('<')
            .trim_end_matches('>')
            .to_lowercase()
    });
    let is_list = |email: &str| {
        list.as_deref()
            .is_some_and(|list| !list.is_empty() && email.to_lowercase().replace('@', ".") == list)
    };
    let mut own = vec![account_email.trim().to_string()];
    own.extend(
        parent
            .arrived_via
            .iter()
            .map(|email| email.trim().to_string())
            .filter(|email| email.contains('@') && !is_list(email)),
    );
    if in_sent(parent, roles) {
        own.push(parent.headers.from.email.trim().to_string());
    }
    own
}

/// Whether a copy of `message` is in the account's Sent folder, whatever
/// the server calls it (`Sent Items`, `[Gmail]/Sent Mail`).
fn in_sent(message: &Message, roles: &FolderRoles) -> bool {
    message
        .folders
        .iter()
        .any(|folder| roles.is(FolderRole::Sent, folder))
}

/// To and Cc for a reply to `parent`. To is Reply-To when the message has
/// one, else the sender. Reply all adds the other To recipients to To and
/// keeps Cc as Cc. When incoming mail's Reply-To is unverified, the person
/// chooses all recipients. `own` starts with the account address, followed by
/// aliases to exclude from the original recipients. A message from the account
/// address or with a copy in Sent is answered to its original recipients.
pub fn reply_recipients(
    parent: &Message,
    own: &[String],
    all: bool,
    roles: &FolderRoles,
) -> (Vec<String>, Vec<String>) {
    let recipients = route_reply(parent, own, all, roles);
    (recipients.to, recipients.cc)
}

#[derive(Default)]
struct ReplyRecipients {
    to: Vec<String>,
    cc: Vec<String>,
    withheld: bool,
}

fn route_reply(
    parent: &Message,
    own: &[String],
    all: bool,
    roles: &FolderRoles,
) -> ReplyRecipients {
    let from_me = in_sent(parent, roles)
        || own.first().is_some_and(|account| {
            let account = account.trim();
            !account.is_empty() && account.eq_ignore_ascii_case(parent.headers.from.email.trim())
        });
    let own: HashSet<String> = own
        .iter()
        .map(|email| email.trim().to_lowercase())
        .collect();
    let mine = |address: &Address| own.contains(&address.email.trim().to_lowercase());
    if !from_me && parent.reply_to.is_none() {
        return ReplyRecipients {
            withheld: true,
            ..ReplyRecipients::default()
        };
    }
    let mut seen = HashSet::new();
    let mut take = |addresses: &[Address], exclude_own: bool| -> Vec<String> {
        addresses
            .iter()
            .filter(|address| !address.email.trim().is_empty() && !(exclude_own && mine(address)))
            .filter(|address| seen.insert(address.email.trim().to_lowercase()))
            .map(format_address)
            .collect()
    };
    let mut to = if from_me {
        take(&parent.to, true)
    } else if let Some(addresses) = parent.reply_to.as_ref().filter(|list| !list.is_empty()) {
        take(addresses, true)
    } else {
        take(std::slice::from_ref(&parent.headers.from), false)
    };
    if all && !from_me {
        to.extend(take(&parent.to, true));
    }
    let cc = if all {
        take(&parent.cc, true)
    } else {
        Vec::new()
    };
    if to.is_empty() && cc.is_empty() {
        // Mail the person sent only to themselves: answer the sender.
        let from = &parent.headers.from;
        if !from.email.trim().is_empty() {
            to.push(format_address(from));
        }
    }
    ReplyRecipients {
        to,
        cc,
        withheld: false,
    }
}

/// The References a reply to `parent` sends. Mail synced before In-Reply-To
/// was appended has it in front of the chain it was missing from, so the
/// root may be second: the order stays as sent, and a cap keeps both heads.
/// `parent_id` is the id the reply cites, which may be an alias of the
/// stored row's.
pub fn reply_references(parent: &Message, parent_id: &str) -> Vec<String> {
    let references: Vec<String> = parent
        .headers
        .references
        .iter()
        .map(|id| id.as_str().to_string())
        .collect();
    let head = if references.len() > 1
        && parent
            .headers
            .in_reply_to
            .as_ref()
            .is_some_and(|id| id.as_str() == references[0])
    {
        2
    } else {
        1
    };
    build_references_keeping(&references, parent_id, head)
}

/// References for a reply: the parent's References and then the parent's
/// own Message-ID (RFC 5322 §3.6.4). Repeats and ids that cannot be sent are
/// dropped; a long chain keeps its root and its newest ids, at most
/// [`MAX_REFERENCES`] in all. Ids are bare, without angle brackets.
pub fn build_references(parent_references: &[String], parent_id: &str) -> Vec<String> {
    build_references_keeping(parent_references, parent_id, 1)
}

/// [`build_references`], keeping the first `head` ids when the chain is
/// capped, not just the root.
fn build_references_keeping(
    parent_references: &[String],
    parent_id: &str,
    head: usize,
) -> Vec<String> {
    let clean = |raw: &str| {
        let id = MessageId::new(raw.trim()).as_str().to_string();
        (!id.is_empty()
            && id.len() <= MAX_ID_LEN
            && !id.chars().any(|ch| ch.is_whitespace() || ch.is_control())
            && !id.contains(['<', '>']))
        .then_some(id)
    };
    let parent = clean(parent_id);
    let mut seen = HashSet::new();
    let mut out: Vec<String> = parent_references
        .iter()
        .filter_map(|raw| clean(raw))
        .filter(|id| Some(id) != parent.as_ref())
        .filter(|id| seen.insert(id.clone()))
        .collect();
    out.extend(parent);
    if out.len() > MAX_REFERENCES {
        let head = head.clamp(1, MAX_REFERENCES - 1);
        let newest = out.split_off(out.len() - (MAX_REFERENCES - head));
        out.truncate(head);
        out.extend(newest);
    }
    out
}

/// An address as a draft's To or Cc line holds it: `Name <email>`, with the
/// name in quotes when it has a comma or another special character.
/// Format the account identity for a compose editor.
pub fn configured_from(display_name: &str, email: &str) -> String {
    format_address(&Address {
        name: Some(crate::notes::display_safe(display_name, false)),
        email: email.to_string(),
    })
}

pub(crate) fn format_address(address: &Address) -> String {
    let email = address.email.trim().to_string();
    let name: String = address
        .name
        .as_deref()
        .unwrap_or("")
        .chars()
        .filter(|ch| !ch.is_control() && *ch != '"' && *ch != '\\')
        .collect();
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() || name.eq_ignore_ascii_case(&email) {
        return email;
    }
    if name.contains([',', ';', ':', '<', '>', '@', '(', ')', '[', ']']) {
        format!("\"{name}\" <{email}>")
    } else {
        format!("{name} <{email}>")
    }
}

fn display_address(address: &Address) -> String {
    match address.name.as_deref().map(str::trim) {
        Some(name) if !name.is_empty() && !name.eq_ignore_ascii_case(&address.email) => {
            format!("{} <{}>", one_line(name), address.email.trim())
        }
        _ => address.email.trim().to_string(),
    }
}

/// The sender as a quote's intro names them: the name alone when there is
/// one, so the line never breaks inside an address.
fn intro_name(address: &Address) -> String {
    match address.name.as_deref().map(str::trim) {
        Some(name) if !name.is_empty() => one_line(name),
        _ => address.email.trim().to_string(),
    }
}

fn display_addresses(addresses: &[Address]) -> String {
    addresses
        .iter()
        .map(display_address)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The original's text, as the conversation shows it.
fn original_text(parent: &Message) -> String {
    let body = parent
        .body_text
        .as_deref()
        .filter(|body| !body.trim().is_empty())
        .unwrap_or(&parent.snippet);
    body.replace("\r\n", "\n").replace('\r', "\n")
}

/// "On <date>, <sender> wrote:"
fn reply_intro(parent: &Message, offset: i64) -> String {
    format!(
        "On {}, {} wrote:",
        quote_date_at(parent.headers.date_unix, offset),
        intro_name(&parent.headers.from)
    )
}

/// "On <date>, <sender> wrote:" and the original with `> ` before each line.
fn reply_quote(parent: &Message, offset: i64) -> (String, String) {
    let intro = reply_intro(parent, offset);
    let body = original_text(parent);
    if let Some(source) = parent
        .parts
        .as_ref()
        .and_then(|parts| parts.html.as_deref())
        .and_then(|html| complete_source_quote(html, &body))
    {
        let html = structured_quote(&escape(&intro), |out| out.push_str(&source));
        return (quote_text(&intro, &body), html);
    }
    quote_body(&intro, &body)
}

fn complete_source_quote(source: &str, plain: &str) -> Option<String> {
    let html = fell_render::quote_source_html(source)?;
    // These tags come from the quote serializer. Literal angle brackets in
    // the source text have already been escaped.
    if !["<table ", "<pre ", "<code>", "<ul>", "<ol>", "<ol "]
        .iter()
        .any(|tag| html.contains(tag))
    {
        return None;
    }

    // A multipart message can have more text in its plain alternative.
    // Only use the HTML when it contains the plain body's words in order,
    // ignoring punctuation such as plain-text table and quote markers.
    fn words(text: &str) -> impl Iterator<Item = &str> {
        text.split(|ch: char| !ch.is_alphanumeric())
            .filter(|word| !word.is_empty())
    }
    let visible = fell_render::html_to_quote_document(&html).plain_text();
    let mut visible_words = words(&visible);
    let mut plain_words = words(plain).peekable();
    let complete = if plain_words.peek().is_some() {
        plain_words.all(|word| visible_words.any(|visible| word.eq_ignore_ascii_case(visible)))
    } else {
        plain.trim().is_empty()
    };
    complete.then_some(html)
}

/// `intro`, then `body` with `> ` before each line, as text and as HTML.
fn quote_body(intro: &str, body: &str) -> (String, String) {
    (
        quote_text(intro, body),
        quote_html(&escape(intro), original_lines(body)),
    )
}

fn quote_text(intro: &str, body: &str) -> String {
    let mut text = format!("{intro}\n");
    for line in body.trim_end().lines() {
        if line.is_empty() {
            text.push_str(">\n");
        } else if line.starts_with('>') {
            text.push_str(&format!(">{line}\n"));
        } else {
            text.push_str(&format!("> {line}\n"));
        }
    }
    text
}

pub(super) const QUOTE_WRAPPED: &str = r#"p style="white-space:pre-wrap;overflow-wrap:break-word""#;
pub(super) const STRUCTURED_QUOTE: &str = "blockquote data-fell-structured-quote";
pub(super) const MAX_ORIGINAL_QUOTE_DEPTH: usize = u8::MAX as usize;

pub(super) fn has_structured_quote(html: &str) -> bool {
    html.contains("<blockquote data-fell-structured-quote>")
}

fn structured_quote(intro: &str, write_body: impl FnOnce(&mut String)) -> String {
    let mut out = format!("<p>{intro}</p><{STRUCTURED_QUOTE}>");
    write_body(&mut out);
    out.push_str("</blockquote>");
    out
}

fn excerpt_depths(lines: &[QuoteLine]) -> impl Iterator<Item = (usize, &str)> {
    lines
        .iter()
        .map(|line| (usize::from(line.depth), line.text.as_str()))
}

fn excerpt_with_tables(blocks: &[QuoteBlock]) -> Vec<QuoteLine> {
    let mut lines = Vec::new();
    for block in blocks {
        let depth = match block {
            QuoteBlock::Lines(lines) => lines.first().map_or(0, |line| line.depth),
            QuoteBlock::Code { depth, .. } | QuoteBlock::Table { depth, .. } => *depth,
        };
        if let Some(previous) = lines
            .last()
            .filter(|line: &&QuoteLine| !line.text.is_empty())
        {
            lines.push(QuoteLine {
                depth: depth.min(previous.depth),
                text: String::new(),
            });
        }
        match block {
            QuoteBlock::Lines(group) => lines.extend(group.iter().cloned()),
            QuoteBlock::Code { text, .. } => lines.extend(text.split('\n').map(|text| QuoteLine {
                depth,
                text: text.to_owned(),
            })),
            QuoteBlock::Table { grid, .. } => {
                for row in grid.slots() {
                    use std::borrow::Cow;
                    let values: Vec<_> = row
                        .into_iter()
                        .map(|slot| match slot {
                            QuoteTableSlot::Cell(cell) if cell.position.rowspan() > 1 => {
                                Cow::Owned(cell.value.replace('\n', " "))
                            }
                            QuoteTableSlot::Cell(cell) => Cow::Borrowed(cell.value.as_str()),
                            _ => Cow::Borrowed(""),
                        })
                        .collect();
                    let mut fields: Vec<_> = values.iter().map(|value| value.split('\n')).collect();
                    loop {
                        let mut more = false;
                        let mut text = String::new();
                        for (column, field) in fields.iter_mut().enumerate() {
                            if column > 0 {
                                text.push('\t');
                            }
                            if let Some(value) = field.next() {
                                text.push_str(&value.replace('\t', " "));
                            }
                            more |= field.clone().next().is_some();
                        }
                        lines.push(QuoteLine { depth, text });
                        if !more {
                            break;
                        }
                    }
                }
            }
        }
    }
    lines
}

fn write_excerpt_blocks(blocks: &[QuoteBlock], out: &mut String) {
    let mut depth = 0;
    for block in blocks {
        match block {
            QuoteBlock::Lines(lines) => quoted_paragraphs(excerpt_depths(lines), &mut depth, out),
            QuoteBlock::Code { depth: level, text } => {
                change_quote_depth(out, &mut depth, usize::from(*level));
                // The parser discards the newline following the opening tag.
                write!(out, "<{QUOTE_PRE}>\n{}</pre>", escape(text)).unwrap();
            }
            QuoteBlock::Table {
                depth: level,
                header,
                grid,
            } => {
                change_quote_depth(out, &mut depth, usize::from(*level));
                write!(out, "<{}><tbody>", fell_render::QUOTE_TABLE).unwrap();
                for (index, row) in grid.slots().into_iter().enumerate() {
                    out.push_str("<tr>");
                    let tag = if index == 0 && *header { "th" } else { "td" };
                    for slot in row {
                        match slot {
                            QuoteTableSlot::Cell(cell) => {
                                write!(out, "<{tag}").unwrap();
                                write_quote_cell_span(out, cell.position);
                                write!(
                                    out,
                                    ">{}</{tag}>",
                                    escape(&cell.value).replace('\n', "<br>")
                                )
                                .unwrap();
                            }
                            QuoteTableSlot::Empty => write!(out, "<{tag}></{tag}>").unwrap(),
                            QuoteTableSlot::Covered(_) => {}
                        }
                    }
                    out.push_str("</tr>");
                }
                out.push_str("</tbody></table>");
            }
        }
    }
    change_quote_depth(out, &mut depth, 0);
}

/// Render the depths and line breaks independently of the text content.
fn quote_html<'a>(intro: &str, lines: impl Iterator<Item = (usize, &'a str)>) -> String {
    let mut out = format!("<p>{intro}</p><blockquote>");
    let mut depth = 0;
    quoted_paragraphs(lines, &mut depth, &mut out);
    change_quote_depth(&mut out, &mut depth, 0);
    out.push_str("</blockquote>");
    out
}

fn quoted_paragraphs<'a>(
    lines: impl Iterator<Item = (usize, &'a str)>,
    depth: &mut usize,
    out: &mut String,
) {
    let mut paragraph: Vec<&str> = Vec::new();
    let mut blank_lines = Vec::new();
    let mut preformatted = false;
    let mut lines = lines.peekable();
    while let Some((level, text)) = lines.next() {
        let whitespace = text.trim().is_empty();
        if preformatted && whitespace && level == *depth {
            // Keep blank lines between indented lines at this depth.
            blank_lines.push(text);
            continue;
        }
        let follows_tab_row =
            level == *depth && paragraph.last().is_some_and(|line| line.contains('\t'));
        let tab_row = whitespace
            && text.contains('\t')
            && (follows_tab_row
                || lines
                    .peek()
                    .is_some_and(|(next_level, line)| *next_level == level && line.contains('\t')));
        let blank = whitespace && !tab_row;
        let indented = !tab_row && (text.starts_with("    ") || text.starts_with('\t'));
        if level != *depth || blank || indented != preformatted || (tab_row && !follows_tab_row) {
            render_quote_paragraph(out, &paragraph, preformatted);
            paragraph.clear();
            blank_lines.clear();
        }
        change_quote_depth(out, depth, level);
        if !blank {
            paragraph.append(&mut blank_lines);
            paragraph.push(text);
        }
        preformatted = !blank && indented;
    }
    render_quote_paragraph(out, &paragraph, preformatted);
}

fn change_quote_depth(out: &mut String, depth: &mut usize, level: usize) {
    for _ in *depth..level {
        out.push_str("<blockquote>");
    }
    for _ in level..*depth {
        out.push_str("</blockquote>");
    }
    *depth = level;
}

fn render_quote_paragraph(out: &mut String, lines: &[&str], preformatted: bool) {
    if lines.is_empty() {
        return;
    }
    let (tag, separator, close) = if preformatted {
        (QUOTE_PRE, "\n", "</pre>")
    } else if lines
        .iter()
        .any(|line| line.starts_with(' ') || line.contains('\t'))
    {
        (QUOTE_WRAPPED, "<br>", "</p>")
    } else {
        ("p", "<br>", "</p>")
    };
    write!(out, "<{tag}>").unwrap();
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            out.push_str(separator);
        }
        out.push_str(&escape(if preformatted || line.contains('\t') {
            line
        } else {
            line.trim_end()
        }));
    }
    out.push_str(close);
}

/// A whole plain message has no separate quote structure. Honor its
/// conventional markers, keeping markers inside indented and fenced code.
fn original_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut closers: Vec<[Vec<(usize, usize)>; 2]> = Vec::new();
    let mut matched = Vec::new();
    let mut line_count = 0;
    // Find each opener's nearest closer before rendering any fenced code.
    // The positions are counted backwards from the end of the message.
    for (index, line) in text.lines().rev().enumerate() {
        line_count = index + 1;
        let (depth, text) = quote_level(line);
        // A shallower line ends a fence's enclosing quote.
        closers.truncate(depth + 1);
        let Some((mark, length, can_close)) = fence_marker(text) else {
            continue;
        };
        if closers.len() <= depth {
            closers.resize_with(depth + 1, Default::default);
        }
        let candidates = &mut closers[depth][usize::from(mark == b'~')];
        if let Some(&(_, end)) = candidates.iter().rev().find(|(len, _)| *len >= length) {
            matched.push((index, end, depth));
        }
        if can_close {
            // A nearer closer supersedes every shorter one. Looking for a
            // match can skip at most one candidate per shorter delimiter
            // length, so the search is linear in the source text.
            while candidates.last().is_some_and(|(len, _)| *len <= length) {
                candidates.pop();
            }
            candidates.push((length, index));
        }
    }

    let mut close = None;
    text.lines().enumerate().map(move |(at, line)| {
        let index = line_count - 1 - at;
        if let Some((_, end, depth)) = matched.pop_if(|candidate| candidate.0 == index)
            && close.is_none()
        {
            close = Some((end, depth));
        }
        if let Some((end, depth)) = close {
            if index == end {
                close = None;
            }
            return (
                depth,
                strip_quote_levels(line, depth).expect("in the fenced block"),
            );
        }
        quote_level(line)
    })
}

fn fence_marker(line: &str) -> Option<(u8, usize, bool)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let line = trimmed;
    let mark @ (b'`' | b'~') = line.bytes().next()? else {
        return None;
    };
    let length = line.bytes().take_while(|byte| *byte == mark).count();
    let rest = &line[length..];
    let can_close = rest.trim_matches([' ', '\t']).is_empty();
    (length >= 3 && (mark != b'`' || !rest.contains('`'))).then_some((mark, length, can_close))
}

fn strip_quote_levels(mut line: &str, depth: usize) -> Option<&str> {
    for _ in 0..depth {
        line = after_quote_marker(line)?;
    }
    Some(line)
}

/// How many `>` markers start the line (`>>` and `> >` both count two),
/// and the text after them.
fn quote_level(line: &str) -> (usize, &str) {
    let mut level = 0;
    let mut rest = line;
    while level < MAX_ORIGINAL_QUOTE_DEPTH
        && let Some(text) = after_quote_marker(rest)
    {
        level += 1;
        rest = text;
    }
    (level, rest)
}

fn after_quote_marker(line: &str) -> Option<&str> {
    let text = line.strip_prefix('>')?;
    Some(text.strip_prefix(' ').unwrap_or(text))
}

/// The first line of a forward's header block.
const FORWARD_MARK: &str = "---------- Forwarded message ----------";
/// How the header block names attachments Fell could not carry.
const NOT_FORWARDED: &str = "Attachments (not forwarded): ";

/// A forward, as its compose window names it: whose message, which one,
/// and the attachments that do not go with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardSummary {
    pub sender: String,
    pub subject: String,
    /// When the original was sent, from the block's Date line. That line is
    /// in the zone the forward was written in, so this is its wall-clock
    /// time read as UTC: subtract the local offset to get the instant.
    pub date_wall: Option<i64>,
    /// The names of the original files that were omitted, if any.
    pub not_forwarded: Option<String>,
}

/// Read back the header block [`forward_quote`] wrote. `None` for a reply or
/// a draft that forwards nothing. The block is Fell's own, kept in the
/// mailbox, so a draft edit cannot change it.
pub fn forward_summary(quote_text: &str) -> Option<ForwardSummary> {
    let mut lines = quote_text.lines();
    if lines.next()? != FORWARD_MARK {
        return None;
    }
    let mut summary = ForwardSummary {
        sender: String::new(),
        subject: String::new(),
        date_wall: None,
        not_forwarded: None,
    };
    for line in lines.take_while(|line| !line.is_empty()) {
        if let Some(from) = line.strip_prefix("From: ") {
            // "Maya <maya@x>" reads as "Maya"; a bare address stays.
            summary.sender = match from.rsplit_once(" <") {
                Some((name, _)) if !name.trim().is_empty() => name.trim().to_string(),
                _ => from.trim().to_string(),
            };
        } else if let Some(date) = line.strip_prefix("Date: ") {
            summary.date_wall = parse_quote_date(date);
        } else if let Some(subject) = line.strip_prefix("Subject: ") {
            summary.subject = subject.to_string();
        } else if let Some(names) = line.strip_prefix(NOT_FORWARDED) {
            summary.not_forwarded = Some(names.to_string());
        }
    }
    Some(summary)
}

/// The forwarded header block and the original, unquoted. The caller
/// supplies in the message's attachment fields the files it could not carry.
fn forward_quote(parent: &Message, offset: i64) -> (String, String) {
    let mut header = vec![
        FORWARD_MARK.to_string(),
        format!("From: {}", display_address(&parent.headers.from)),
        format!("Date: {}", quote_date_at(parent.headers.date_unix, offset)),
        format!("Subject: {}", one_line(&parent.headers.subject)),
    ];
    if !parent.to.is_empty() {
        header.push(format!("To: {}", display_addresses(&parent.to)));
    }
    if !parent.cc.is_empty() {
        header.push(format!("Cc: {}", display_addresses(&parent.cc)));
    }
    if let Some(line) = attachment_line(parent) {
        header.push(line);
    }
    let body = original_text(parent);
    let text = format!("{}\n\n{}\n", header.join("\n"), body.trim_end());
    let intro = header
        .iter()
        .map(|line| escape(line))
        .collect::<Vec<_>>()
        .join("<br>");
    let html = quote_html(&intro, original_lines(&body));
    (text, html)
}

/// "Attachments (not forwarded): a.pdf, b.png", when the original had any.
pub fn attachment_line(parent: &Message) -> Option<String> {
    let names: Vec<String> = parent
        .attachment_names
        .iter()
        .map(|name| one_line(name))
        .filter(|name| !name.is_empty())
        .collect();
    if !names.is_empty() {
        Some(format!("{NOT_FORWARDED}{}", names.join(", ")))
    } else if parent.has_attachment {
        Some(format!("{NOT_FORWARDED}the original had attachments"))
    } else {
        None
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccountId, MessageHeaders, RemoteId, ThreadId};

    fn address(name: Option<&str>, email: &str) -> Address {
        Address {
            name: name.map(str::to_string),
            email: email.to_string(),
        }
    }

    fn parent() -> Message {
        let id = MessageId::new("parent@x");
        Message {
            account_id: AccountId("a".into()),
            headers: MessageHeaders {
                message_id: id.clone(),
                proton_conversation_id: None,
                in_reply_to: Some(MessageId::new("middle@x")),
                references: vec![MessageId::new("root@x"), MessageId::new("middle@x")],
                from: address(Some("Ada Lovelace"), "ada@x"),
                subject: "Re: Plans".into(),
                date_unix: 1_700_000_000,
            },
            remote_id: RemoteId("r".into()),
            thread_id: ThreadId::from_message_id(&id),
            snippet: "See you".into(),
            body_text: Some("See you at noon.\n\n> earlier\n".into()),
            unread: false,
            folders: vec!["INBOX".into()],
            labels: Vec::new(),
            arrived_via: Vec::new(),
            to: vec![
                address(Some("Jon"), "jon@example.com"),
                address(Some("Maya"), "maya@x"),
            ],
            cc: vec![
                address(None, "sam@x"),
                address(Some("Ada again"), "ADA@x"),
                address(Some("Jon"), "Jon@Example.com"),
                address(None, "sam@x"),
            ],
            bcc: Vec::new(),
            starred: false,
            has_attachment: false,
            archived: false,
            snooze_until: None,
            list_id: None,
            reply_to: Some(Vec::new()),
            attachment_names: Vec::new(),
            parts: None,
        }
    }

    fn me() -> Vec<String> {
        vec!["jon@example.com".into()]
    }

    fn excerpt<const N: usize>(lines: [(u8, &str); N]) -> [QuoteLine; N] {
        lines.map(|(depth, text)| QuoteLine {
            depth,
            text: text.into(),
        })
    }

    #[test]
    fn reply_and_forward_choose_delivery_then_to_then_cc_then_default() {
        let mut account = crate::AccountConfig::bridge(
            "me@example.com",
            "fixture",
            crate::PasswordSource::Inline("fixture".into()),
        );
        account.identities = ["delivery@example.com", "to@example.com", "cc@example.com"]
            .into_iter()
            .map(|address| crate::Identity {
                address: address.into(),
                name: "Studio".into(),
                signature: None,
            })
            .collect();
        let identities = account.compose_identities();
        let mut parent = parent();
        parent.arrived_via = vec!["other@example.com".into(), "Delivery@Example.com".into()];
        parent.to = vec![address(None, "to@example.com")];
        parent.cc = vec![address(None, "cc@example.com")];
        let own = identities
            .iter()
            .map(|identity| identity.address.clone())
            .collect::<Vec<_>>();
        for kind in [ReplyKind::Reply, ReplyKind::ReplyAll, ReplyKind::Forward] {
            let identity = reply_identity(&parent, &identities).unwrap();
            let start = start_reply(
                kind,
                &parent,
                &identity.from_header(),
                &own,
                &FolderRoles::default(),
            );
            assert_eq!(start.fields.from, "Studio <delivery@example.com>");
            assert!(start.fields.cc.is_empty());
        }
        parent.arrived_via.clear();
        assert_eq!(
            reply_identity(&parent, &identities).unwrap().address,
            "to@example.com"
        );
        parent.to.clear();
        assert_eq!(
            reply_identity(&parent, &identities).unwrap().address,
            "cc@example.com"
        );
        parent.cc.clear();
        assert_eq!(
            reply_identity(&parent, &identities).unwrap().address,
            "me@example.com"
        );
    }

    #[test]
    fn a_reply_goes_to_the_sender_and_never_to_me() {
        let (to, cc) = reply_recipients(&parent(), &me(), false, &FolderRoles::default());
        assert_eq!(to, vec!["Ada Lovelace <ada@x>"]);
        assert!(cc.is_empty());
    }

    #[test]
    fn reply_to_wins_over_the_sender() {
        let mut message = parent();
        message.reply_to = Some(vec![address(Some("Plans list"), "plans@lists.x")]);
        let (to, _) = reply_recipients(&message, &me(), false, &FolderRoles::default());
        assert_eq!(to, vec!["Plans list <plans@lists.x>"]);
        let (to, cc) = reply_recipients(&message, &me(), true, &FolderRoles::default());
        assert_eq!(
            to,
            vec!["Plans list <plans@lists.x>", "Maya <maya@x>"],
            "the sender is not added back beside Reply-To"
        );
        assert_eq!(cc, vec!["sam@x", "Ada again <ADA@x>"]);
    }

    #[test]
    fn reply_all_adds_the_others_once_each_without_me() {
        let (to, cc) = reply_recipients(&parent(), &me(), true, &FolderRoles::default());
        assert_eq!(to, vec!["Ada Lovelace <ada@x>", "Maya <maya@x>"]);
        // Ada is in To already and Jon is me, in any case; Sam is listed twice.
        assert_eq!(cc, vec!["sam@x"]);
    }

    #[test]
    fn mail_i_sent_from_an_alias_is_answered_to_its_recipients() {
        // Sent from me@pm.me while the account is jon@example.com: the
        // Sent copy is mine, so the reply goes to whom it went to, never to
        // the alias.
        let mut message = parent();
        message.folders = vec!["Sent".into()];
        message.headers.from = address(Some("Jon"), "me@pm.me");
        message.to = vec![
            address(Some("Maya"), "maya@x"),
            address(None, "me+lists@pm.me"),
        ];
        message.arrived_via = vec!["me+lists@pm.me".into()];
        let own = own_addresses(&message, "jon@example.com", &FolderRoles::default());
        let (to, _) = reply_recipients(&message, &own, false, &FolderRoles::default());
        assert_eq!(to, vec!["Maya <maya@x>"]);
        let (to, cc) = reply_recipients(&message, &own, true, &FolderRoles::default());
        assert_eq!(to, vec!["Maya <maya@x>"]);
        assert!(!cc.iter().chain(&to).any(|line| line.contains("pm.me")));
    }

    #[test]
    fn an_incoming_alias_sender_does_not_route_the_reply_to_its_recipients() {
        let mut message = parent();
        message.headers.from = address(None, "alias@pm.me");
        message.to = vec![address(None, "victim@example.com")];
        message.cc = vec![address(None, "other-alias@pm.me")];
        message.arrived_via = vec!["alias@pm.me".into()];
        let roles = FolderRoles::default();
        let mut own = own_addresses(&message, "jon@example.com", &roles);
        own.push("other-alias@pm.me".into());
        let (to, cc) = reply_recipients(&message, &own, false, &roles);
        assert_eq!(to, ["alias@pm.me"]);
        assert!(cc.is_empty());
        let (to, cc) = reply_recipients(&message, &own, true, &roles);
        assert_eq!(to, ["alias@pm.me", "victim@example.com"]);
        assert!(cc.is_empty());
    }

    #[test]
    fn a_sent_copy_is_found_by_its_role_not_its_name() {
        // #140: on Fastmail the Sent folder is "Sent Items", on Gmail
        // "[Gmail]/Sent Mail". A reply to a copy there went back to me.
        for sent in ["Sent Items", "[Gmail]/Sent Mail"] {
            let roles = FolderRoles::new(vec![crate::RoleFolder {
                role: FolderRole::Sent,
                name: sent.into(),
                raw: sent.into(),
                source: crate::RoleSource::Server,
            }]);
            let mut message = parent();
            message.folders = vec![sent.into()];
            message.headers.from = address(Some("Jon"), "me@pm.me");
            message.to = vec![address(Some("Maya"), "maya@x")];
            let own = own_addresses(&message, "jon@example.com", &roles);
            assert!(own.contains(&"me@pm.me".to_string()), "{sent}: {own:?}");
            let (to, _) = reply_recipients(&message, &[], false, &roles);
            assert_eq!(to, vec!["Maya <maya@x>"], "{sent}");
            // Without the role, the same folder is not taken for Sent.
            let (to, _) = reply_recipients(&message, &[], false, &FolderRoles::default());
            assert_eq!(to, vec!["Jon <me@pm.me>"], "{sent}");
        }
    }

    #[test]
    fn a_list_the_mail_arrived_through_stays_on_a_reply_all() {
        let mut message = parent();
        message.list_id = Some("<team.lists.x>".into());
        message.arrived_via = vec!["team@lists.x".into(), "jon+team@example.com".into()];
        message.cc.push(address(None, "team@lists.x"));
        message.cc.push(address(None, "jon+team@example.com"));
        let own = own_addresses(&message, "jon@example.com", &FolderRoles::default());
        assert_eq!(own, vec!["jon@example.com", "jon+team@example.com"]);
        let (_, cc) = reply_recipients(&message, &own, true, &FolderRoles::default());
        assert!(cc.contains(&"team@lists.x".to_string()), "{cc:?}");
        assert!(!cc.iter().any(|line| line.contains("jon+team")), "{cc:?}");
    }

    #[test]
    fn a_chain_with_its_parent_in_front_keeps_its_root_when_capped() {
        // Synced before In-Reply-To was appended: [mid, root, ...]. The order
        // stays, and the cap keeps both heads.
        let mut message = parent();
        message.headers.in_reply_to = Some(MessageId::new("mid@x"));
        let mut chain = vec![MessageId::new("mid@x"), MessageId::new("root@x")];
        chain.extend((0..20).map(|n| MessageId::new(format!("m{n}@x"))));
        message.headers.references = chain;
        let start = start_reply_in_zone(
            ReplyKind::Reply,
            &message,
            "jon@example.com",
            &me(),
            0,
            &FolderRoles::default(),
        );
        let refs = &start.parts.references;
        assert_eq!(refs.len(), MAX_REFERENCES);
        assert_eq!(&refs[..2], ["mid@x", "root@x"]);
        assert_eq!(&refs[refs.len() - 2..], ["m19@x", "parent@x"]);
        // A reply to the root that also cites later ids keeps its order.
        message.headers.in_reply_to = Some(MessageId::new("root@x"));
        message.headers.references = vec![MessageId::new("root@x"), MessageId::new("mid@x")];
        let start = start_reply_in_zone(
            ReplyKind::Reply,
            &message,
            "jon@example.com",
            &me(),
            0,
            &FolderRoles::default(),
        );
        assert_eq!(start.parts.references, ["root@x", "mid@x", "parent@x"]);
    }

    #[test]
    fn a_reply_to_my_own_message_goes_to_its_recipients() {
        let mut message = parent();
        message.headers.from = address(Some("Jon"), "JON@example.com");
        let (to, cc) = reply_recipients(&message, &me(), false, &FolderRoles::default());
        assert_eq!(to, vec!["Maya <maya@x>"]);
        assert!(cc.is_empty());
        let (to, cc) = reply_recipients(&message, &me(), true, &FolderRoles::default());
        assert_eq!(to, vec!["Maya <maya@x>"]);
        assert_eq!(cc, vec!["sam@x", "Ada again <ADA@x>"]);
        // A note to myself alone is answered to me.
        message.to = vec![address(None, "jon@example.com")];
        message.cc.clear();
        let (to, _) = reply_recipients(&message, &me(), true, &FolderRoles::default());
        assert_eq!(to, vec!["Jon <JON@example.com>"]);
    }

    #[test]
    fn an_unverified_header_does_not_hold_recipients_of_my_own_mail() {
        let mut message = parent();
        message.reply_to = None;
        let roles = FolderRoles::from_names(&["Sent".into()]);
        let incoming = start_reply(
            ReplyKind::ReplyAll,
            &message,
            "jon@example.com",
            &me(),
            &roles,
        );
        assert!(incoming.parts.reply_to_unverified);
        assert!(incoming.fields.to.is_empty());
        assert!(incoming.fields.cc.is_empty());

        message.folders.push("Sent".into());
        let sent = start_reply(
            ReplyKind::ReplyAll,
            &message,
            "jon@example.com",
            &me(),
            &roles,
        );
        assert!(!sent.parts.reply_to_unverified);
        assert_eq!(sent.fields.to, ["Maya <maya@x>"]);

        message.folders.clear();
        message.headers.from = address(Some("Jon"), "JON@example.com");
        let own = start_reply(ReplyKind::Reply, &message, "jon@example.com", &me(), &roles);
        assert!(!own.parts.reply_to_unverified);
        assert_eq!(own.fields.to, ["Maya <maya@x>"]);
    }

    #[test]
    fn names_with_commas_are_quoted_so_the_line_parses() {
        let mut message = parent();
        message.headers.from = address(Some("Lovelace, \"Ada\""), "ada@x");
        let (to, _) = reply_recipients(&message, &me(), false, &FolderRoles::default());
        assert_eq!(to, vec!["\"Lovelace, Ada\" <ada@x>"]);
        assert_eq!(
            super::super::mailbox_parts(&to[0]),
            Some((Some("Lovelace, Ada".into()), "ada@x".into()))
        );
    }

    #[test]
    fn subjects_get_one_prefix() {
        assert_eq!(reply_subject("Plans"), "Re: Plans");
        assert_eq!(reply_subject("Re: Plans"), "Re: Plans");
        assert_eq!(reply_subject("RE: re: Fwd: Plans"), "Re: Plans");
        assert_eq!(reply_subject("AW: Plans"), "Re: Plans");
        assert_eq!(reply_subject("Re[2]: Plans"), "Re: Plans");
        assert_eq!(reply_subject("回复：计划"), "Re: 计划");
        assert_eq!(reply_subject("[team] Re: Plans"), "Re: [team] Plans");
        assert_eq!(reply_subject("[team] Plans"), "Re: [team] Plans");
        assert_eq!(reply_subject("Ready: launch"), "Re: Ready: launch");
        assert_eq!(reply_subject("  Re:  Two   spaces "), "Re: Two spaces");
        assert_eq!(reply_subject(""), "Re:");
        assert_eq!(forward_subject("Plans"), "Fwd: Plans");
        assert_eq!(forward_subject("Fwd: Plans"), "Fwd: Plans");
        assert_eq!(forward_subject("Re: Plans"), "Fwd: Plans");
    }

    #[test]
    fn references_are_the_parents_and_then_the_parent() {
        let refs = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        assert_eq!(
            build_references(&refs(&["<root@x>", "middle@x"]), "<parent@x>"),
            refs(&["root@x", "middle@x", "parent@x"])
        );
        assert_eq!(build_references(&[], "parent@x"), refs(&["parent@x"]));
        // Repeats go, and the parent comes last even when listed before.
        assert_eq!(
            build_references(
                &refs(&["root@x", "parent@x", "<root@x>", "mid@x", "mid@x"]),
                "parent@x"
            ),
            refs(&["root@x", "mid@x", "parent@x"])
        );
        // Ids that cannot be sent are dropped.
        let long = format!("{}@x", "a".repeat(300));
        assert_eq!(
            build_references(&refs(&["", "has space@x", &long, "ok@x"]), "parent@x"),
            refs(&["ok@x", "parent@x"])
        );
        // A long chain keeps its root and its newest ids.
        let chain: Vec<String> = (0..50).map(|n| format!("m{n}@x")).collect();
        let built = build_references(&chain, "parent@x");
        assert_eq!(built.len(), MAX_REFERENCES);
        assert_eq!(built[0], "m0@x");
        assert_eq!(built[1], "m32@x");
        assert_eq!(built.last().map(String::as_str), Some("parent@x"));
    }

    #[test]
    fn quoted_lines_nest_in_the_html_in_order() {
        let body =
            "Yes.\n\n-- \nJon\n\n> Can we?\n> Why not.\n>> One folder.\n> > Still here.\n<b>&";
        let mut html = String::new();
        let mut depth = 0;
        quoted_paragraphs(original_lines(body), &mut depth, &mut html);
        change_quote_depth(&mut html, &mut depth, 0);
        assert_eq!(
            html,
            "<p>Yes.</p><p>--<br>Jon</p>\
             <blockquote><p>Can we?<br>Why not.</p>\
             <blockquote><p>One folder.<br>Still here.</p></blockquote></blockquote>\
             <p>&lt;b&gt;&amp;</p>"
        );
        assert_eq!(quote_level("  > >x"), (0, "  > >x"));
        assert_eq!(quote_level("a > b"), (0, "a > b"));
    }

    #[test]
    fn an_excerpt_with_quote_markers_keeps_every_level_in_the_reply() {
        let mut start = start_reply_in_zone(
            ReplyKind::Reply,
            &parent(),
            "jon@example.com",
            &me(),
            0,
            &FolderRoles::default(),
        );
        // What the reader gives for a selection running from plain text
        // into a quote two deep.
        start.parts.quote_excerpt(
            &parent(),
            0,
            &excerpt([(0, "Yes."), (0, ""), (2, "Who is around?")]),
        );
        assert_eq!(
            start.parts.quote_text,
            "On Tue, 14 Nov 2023 at 22:13, Ada Lovelace wrote:\n\
             > Yes.\n\
             >\n\
             >> > Who is around?\n"
        );
        assert_eq!(
            start.parts.quote_html,
            "<p>On Tue, 14 Nov 2023 at 22:13, Ada Lovelace wrote:</p><blockquote>\
             <p>Yes.</p>\
             <blockquote><blockquote><p>Who is around?</p></blockquote></blockquote></blockquote>"
        );
    }

    #[test]
    fn a_selected_excerpt_is_quoted_alone_under_the_same_intro() {
        let mut start = start_reply_in_zone(
            ReplyKind::ReplyAll,
            &parent(),
            "jon@example.com",
            &me(),
            0,
            &FolderRoles::default(),
        );
        let whole = start.clone();
        start.parts.quote_excerpt(
            &parent(),
            0,
            &excerpt([
                (0, ""),
                (0, "The second shift starts at 7."),
                (0, ""),
                (1, "Can you send the rota?"),
                (2, "Who is around?"),
                (0, ""),
            ]),
        );
        assert_eq!(
            start.parts.quote_text,
            "On Tue, 14 Nov 2023 at 22:13, Ada Lovelace wrote:\n\
             > The second shift starts at 7.\n\
             >\n\
             >> Can you send the rota?\n\
             >> > Who is around?\n"
        );
        assert_eq!(
            start.parts.quote_html,
            "<p>On Tue, 14 Nov 2023 at 22:13, Ada Lovelace wrote:</p><blockquote>\
             <p>The second shift starts at 7.</p>\
             <blockquote><p>Can you send the rota?</p>\
             <blockquote><p>Who is around?</p></blockquote></blockquote></blockquote>"
        );
        assert!(start.parts.quote_excerpt);
        assert!(!whole.parts.quote_excerpt);
        assert_eq!(start.parts.excerpt_lines(None), Some(3));
        assert_eq!(whole.parts.excerpt_lines(None), None);
        // Everything else is the reply's as before.
        assert_eq!(start.fields, whole.fields);
        assert_eq!(start.parts.references, whole.parts.references);
        assert_eq!(
            start.parts.reply_to_unverified,
            whole.parts.reply_to_unverified
        );
        // A blank selection keeps the whole quote.
        let mut blank = whole.clone();
        blank
            .parts
            .quote_excerpt(&parent(), 0, &excerpt([(0, " "), (1, "")]));
        assert_eq!(blank, whole);
    }

    #[test]
    fn a_whole_quote_preserves_the_plain_mime_and_code_and_table_layout_in_html() {
        let body = "Here:\r\n    if x < 3:\r\n        > threshold\r\n\r\nA\t\tC\r\n\r\n```sh\r\n> & hi\r\n```\r\n";
        let (text, html) = quote_body("On a day, Ada wrote:", &body.replace("\r\n", "\n"));
        assert_eq!(
            text,
            "On a day, Ada wrote:\n> Here:\n>     if x < 3:\n>         > threshold\n>\n> A\t\tC\n>\n> ```sh\n>> & hi\n> ```\n"
        );
        assert!(html.contains("    if x &lt; 3:\n        &gt; threshold</pre>"));
        assert!(html.contains(&format!("<{QUOTE_WRAPPED}>A\t\tC</p>")));
        assert!(html.contains("<p>```sh<br>&gt; &amp; hi<br>```</p>"));
        assert_eq!(html.matches("<blockquote>").count(), 1);
        let doc = super::super::html_to_doc(&html);
        let super::super::BlockBody::Quote { blocks } = &doc.blocks[1].body else {
            panic!("preformatted lines should stay inside the quote");
        };
        assert!(matches!(
            blocks[1].body,
            super::super::BlockBody::Code { .. }
        ));
    }

    #[test]
    fn a_literal_greater_than_sign_keeps_its_text_at_the_readers_depth() {
        let mut reply = ReplyParts::default();
        reply.quote_excerpt(
            &parent(),
            0,
            &excerpt([(0, "> & literal"), (1, "> < in history"), (1, "A\t\tC")]),
        );
        assert!(
            reply
                .quote_html
                .contains("<blockquote><p>&gt; &amp; literal</p><blockquote>")
        );
        assert!(
            reply
                .quote_html
                .contains("&gt; &lt; in history<br>A\t\tC</p>")
        );
        assert_eq!(reply.quote_html.matches("<blockquote>").count(), 2);
        assert!(reply.quote_excerpt);
    }

    #[test]
    fn tabbed_history_retains_its_depth_and_unmatched_fences_do_not_hide_it() {
        for delimiter in ["```cargo test``` fails", "~~~~~~~~"] {
            let body = format!("{delimiter}\n\n> Name:\tAda\n> Role:\tLead");
            let (_, html) = quote_body("On a day, Ada wrote:", &body);
            assert!(html.contains(&format!(
                "<blockquote><{QUOTE_WRAPPED}>Name:\tAda<br>Role:\tLead</p></blockquote>"
            )));
        }
    }

    #[test]
    fn indented_delimiters_do_not_open_or_close_a_fence() {
        for indent in ["    ", "\t", "  \t"] {
            let body = format!("{indent}```sh\n> Older reply\n```");
            let (_, html) = quote_body("On a day, Ada wrote:", &body);
            assert!(html.contains("<blockquote><p>Older reply</p></blockquote>"));

            let body = format!("```sh\n> Older reply\n{indent}```");
            let (_, html) = quote_body("On a day, Ada wrote:", &body);
            assert!(html.contains("<blockquote><p>Older reply</p></blockquote>"));
        }
    }

    #[test]
    fn a_stray_delimiter_does_not_hide_a_later_closed_fence() {
        for (stray, fence) in [("```", "~~~"), ("````", "```")] {
            let body = format!("{stray}\n> Older reply\n   {fence}sh\n> & output\n   {fence}");
            let (_, html) = quote_body("On a day, Ada wrote:", &body);
            assert!(html.contains("<blockquote><p>Older reply</p></blockquote>"));
            assert!(html.contains(&format!("   {fence}sh<br>&gt; &amp; output<br>   {fence}")));
            assert_eq!(html.matches("<blockquote>").count(), 2);
        }
    }

    #[test]
    fn a_fence_cannot_cross_the_boundary_of_its_enclosing_quote() {
        let body = "> ```sh\n> First quote\n\nNew paragraph\n> Second quote\n> ```";
        let (_, html) = quote_body("On a day, Ada wrote:", body);
        assert!(html.contains("<blockquote><p>```sh<br>First quote</p></blockquote>"));
        assert!(html.contains("<blockquote><p>Second quote<br>```</p></blockquote>"));
    }

    #[test]
    fn normal_sentence_spacing_and_blank_lines_stay_prose() {
        let (_, html) = quote_body("On a day, Ada wrote:", "Thanks.  See you at 5.  \n\t\nAda");
        assert!(html.contains("<blockquote><p>Thanks.  See you at 5.</p><p>Ada</p></blockquote>"));
    }

    #[test]
    fn tab_rows_keep_interior_trailing_and_all_empty_cells() {
        let (_, html) = quote_body("On a day, Ada wrote:", "Cost\t12\t\n\t\t\nRoute\t\t\nEnd");
        assert!(html.contains(&format!(
            "<{QUOTE_WRAPPED}>Cost\t12\t<br>\t\t<br>Route\t\t<br>End</p>"
        )));
        assert!(!html.contains("<pre"));
    }

    #[test]
    fn a_multiline_rowspan_keeps_the_next_plain_row_in_its_grid_slot() {
        use fell_render::{QuoteCellPosition, QuoteTableCell};

        let grid = QuoteTable::excerpt(
            0..2,
            0..2,
            [
                (0, 0, 2, "Workshop\nEast"),
                (0, 1, 1, "$15"),
                (1, 1, 1, "$8"),
            ]
            .map(|(row, column, rowspan, text)| QuoteTableCell {
                position: QuoteCellPosition::new(row, column, rowspan, 1),
                value: text.to_owned(),
            }),
        )
        .unwrap();
        let blocks = [QuoteBlock::Table {
            depth: 0,
            header: false,
            grid,
        }];
        let lines = excerpt_with_tables(&blocks);
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            ["Workshop East\t$15", "\t$8"]
        );
        let mut html = String::new();
        write_excerpt_blocks(&blocks, &mut html);
        assert!(
            html.contains(
                r#"<td rowspan="2">Workshop<br>East</td><td>$15</td></tr><tr><td>$8</td>"#
            )
        );
    }

    #[test]
    fn an_empty_tab_row_separates_prose_from_the_table_in_a_quote() {
        let (_, html) = quote_body(
            "On a day, Ada wrote:",
            "Please see the totals.\n\t\nItem\tPrice",
        );
        assert!(html.contains(&format!(
            "<p>Please see the totals.</p><{QUOTE_WRAPPED}>\t<br>Item\tPrice</p>"
        )));
    }

    #[test]
    fn html_replies_quote_source_tables_and_code_with_the_same_plain_part() {
        let mut message = parent();
        message.body_text = Some("Keep <this>\nOne\t\tThree\n> a & b\n  next".into());
        let (plain, _) = reply_quote(&message, 0);
        message.parts = Some(crate::MessageParts {
            html: Some(concat!(
                r#"<p>Keep &lt;this&gt;</p><table style="background:url(https://test.invalid/a)">"#,
                r#"<tr><td>One</td><td></td><td>Three</td></tr></table>"#,
                r#"<blockquote><pre><code>&gt; a &amp; b"#,
                "\n  next",
                r#"</code></pre></blockquote><script>hidden</script>"#,
                r#"<img src="https://test.invalid/pixel" alt="Diagram">"#,
            ).into()),
            ..crate::MessageParts::default()
        });
        let (text, html) = reply_quote(&message, 0);
        assert_eq!(text, plain);
        assert!(html.contains("<tr><td>One</td><td></td><td>Three</td></tr>"));
        assert!(html.contains(&format!(
            "<blockquote><{QUOTE_PRE}>\n<code>&gt; a &amp; b\n  next</code></pre></blockquote>"
        )));
        assert!(html.contains("Keep &lt;this&gt;") && html.contains("Diagram"));
        assert!(!html.contains("test.invalid") && !html.contains("hidden"));
        let doc = fell_render::html_to_quote_document(&html);
        let fell_render::Block::Quote { blocks } = &doc.blocks[1] else {
            panic!("expected the original quote");
        };
        assert!(blocks.iter().any(|block| matches!(
            block,
            fell_render::Block::Table { rows, .. } if rows[0].len() == 3 && rows[0][1].is_empty()
        )));
        assert!(blocks.iter().any(|block| matches!(
            block,
            fell_render::Block::Quote { blocks } if matches!(&blocks[0], fell_render::Block::Code { text, .. } if text == "> a & b\n  next")
        )));

        let header = super::super::draft_quote::encode(&text, &html, false);
        let wrapped = format!("<body>{html}</body></html>");
        let reopened = super::super::draft_quote::split(&header, &text, &wrapped)
            .unwrap()
            .into_reply();
        assert_eq!(reopened.quote_html, html);
    }

    #[test]
    fn a_promo_quotes_the_plain_announcement_when_html_is_images_and_a_link() {
        let mut message = parent();
        message.body_text =
            Some("Our river ferry opens on Saturday. The first boat leaves at nine.".into());
        let plain_quote = reply_quote(&message, 0);
        message.parts = Some(crate::MessageParts {
            html: Some(
                concat!(
                    r#"<img src="https://test.invalid/ferry.png" alt="River Ferry">"#,
                    r#"<a href="https://test.invalid/announcement">View in browser</a>"#,
                )
                .into(),
            ),
            ..crate::MessageParts::default()
        });
        assert_eq!(reply_quote(&message, 0), plain_quote);
    }

    #[test]
    fn a_structured_html_fragment_does_not_replace_a_longer_plain_quote() {
        let mut message = parent();
        message.body_text = Some(
            concat!(
                "Confirm the departure time.\n",
                "Tell the other crews about the dock closure and use the west landing.\n",
                "Bring the printed passenger list and call Ada before boarding.",
            )
            .into(),
        );
        let plain_quote = reply_quote(&message, 0);
        message.parts = Some(crate::MessageParts {
            html: Some("<ol><li>Confirm the departure time.</li></ol>".into()),
            ..crate::MessageParts::default()
        });
        assert_eq!(reply_quote(&message, 0), plain_quote);
    }

    #[test]
    fn a_prose_introduction_stays_separate_from_indented_code() {
        let (_, html) = quote_body("On a day, Ada wrote:", "Please run:\n    npm test");
        assert!(html.contains(&format!(
            "<p>Please run:</p><{QUOTE_PRE}>    npm test</pre>"
        )));
    }

    #[test]
    fn spaces_inside_an_ordinary_sentence_stay_prose() {
        let (_, html) = quote_body("On a day, Ada wrote:", "See you   then.");
        assert!(html.contains("<blockquote><p>See you   then.</p></blockquote>"));
    }

    #[test]
    fn indented_code_keeps_internal_blank_and_whitespace_only_lines() {
        let body = "    first()\n\n \t \n\tsecond()\n\nAfterward.";
        let (_, html) = quote_body("On a day, Ada wrote:", body);
        assert!(html.contains(&format!(
            "<{QUOTE_PRE}>    first()\n\n \t \n\tsecond()</pre><p>Afterward.</p>"
        )));
    }

    #[test]
    fn indented_code_preserves_quote_boundaries_at_blank_lines() {
        for blank in ["", " \t "] {
            let body = format!(">     alpha\n{blank}\n>     beta");
            let (_, html) = quote_body("On a day, Ada wrote:", &body);
            assert!(html.contains(&format!(
                "<{QUOTE_PRE}>    alpha</pre></blockquote><blockquote><{QUOTE_PRE}>    beta</pre>"
            )));
        }
    }

    #[test]
    fn an_excerpt_counts_literal_greater_than_lines_and_skips_blank_lines() {
        let mut reply = ReplyParts::default();
        reply.quote_excerpt(
            &parent(),
            0,
            &excerpt([(0, ">"), (0, ""), (2, ">"), (2, "More.")]),
        );
        assert_eq!(reply.excerpt_lines(None), Some(3));
    }

    #[test]
    fn a_reply_starts_with_its_parent_and_the_quote() {
        let start = start_reply_in_zone(
            ReplyKind::Reply,
            &parent(),
            "jon@example.com",
            &me(),
            0,
            &FolderRoles::default(),
        );
        assert_eq!(start.fields.from, "jon@example.com");
        assert_eq!(start.fields.subject, "Re: Plans");
        assert_eq!(start.fields.in_reply_to.as_deref(), Some("parent@x"));
        assert_eq!(
            start.parts.references,
            vec!["root@x", "middle@x", "parent@x"]
        );
        assert!(
            start
                .parts
                .quote_text
                .starts_with("On Tue, 14 Nov 2023 at 22:13, Ada Lovelace wrote:\n"),
            "{}",
            start.parts.quote_text
        );
        assert!(
            start
                .parts
                .quote_text
                .ends_with("> See you at noon.\n>\n>> earlier\n"),
            "{}",
            start.parts.quote_text
        );
        assert!(
            start
                .parts
                .quote_html
                .contains("<blockquote><p>See you at noon.</p>")
        );
        // The original's own quote nests inside the reply's.
        assert!(
            start
                .parts
                .quote_html
                .contains("<blockquote><p>earlier</p></blockquote>"),
            "{}",
            start.parts.quote_html
        );
    }

    #[test]
    fn a_forward_has_no_recipients_and_names_the_attachments() {
        let mut message = parent();
        message.has_attachment = true;
        message.attachment_names = vec!["report.pdf".into(), "chart.png".into()];
        let start = start_reply_in_zone(
            ReplyKind::Forward,
            &message,
            "jon@example.com",
            &me(),
            0,
            &FolderRoles::default(),
        );
        assert!(start.fields.to.is_empty() && start.fields.cc.is_empty());
        assert_eq!(start.fields.subject, "Fwd: Plans");
        assert_eq!(start.fields.in_reply_to, None);
        assert!(start.parts.references.is_empty());
        let text = &start.parts.quote_text;
        assert!(
            text.starts_with(
                "---------- Forwarded message ----------\nFrom: Ada Lovelace <ada@x>\n"
            ),
            "{text}"
        );
        assert!(text.contains("\nSubject: Re: Plans\n"), "{text}");
        assert!(text.contains("\nTo: Jon <jon@example.com>, Maya <maya@x>\n"));
        assert!(text.contains("\nAttachments (not forwarded): report.pdf, chart.png\n"));
        assert!(
            text.ends_with("\n\nSee you at noon.\n\n> earlier\n"),
            "{text}"
        );
        assert!(start.parts.quote_html.contains("report.pdf, chart.png"));
        assert_eq!(
            forward_summary(text),
            Some(ForwardSummary {
                sender: "Ada Lovelace".into(),
                subject: "Re: Plans".into(),
                date_wall: Some(1_699_999_980),
                not_forwarded: Some("report.pdf, chart.png".into()),
            })
        );
        let reply = start_reply_in_zone(
            ReplyKind::Reply,
            &message,
            "jon@example.com",
            &me(),
            0,
            &FolderRoles::default(),
        );
        assert_eq!(forward_summary(&reply.parts.quote_text), None);
    }

    fn stored(
        id: &str,
        in_reply_to: Option<&str>,
        references: &[&str],
        from: &str,
        date_unix: i64,
    ) -> Message {
        let mut message = parent();
        let message_id = MessageId::new(id);
        message.headers.message_id = message_id.clone();
        message.headers.in_reply_to = in_reply_to.map(MessageId::new);
        message.headers.references = references.iter().map(MessageId::new).collect();
        message.headers.from = address(None, from);
        message.headers.date_unix = date_unix;
        message.thread_id = ThreadId::from_message_id(&message_id);
        message.body_text = Some(format!("body of {id}"));
        message
    }

    #[test]
    fn a_sent_reply_parsed_back_threads_under_its_parent() {
        let account = crate::Account {
            id: AccountId("a".into()),
            display_name: "Jon".into(),
            email: "jon@example.com".into(),
            backend_kind: crate::BackendKind::Bridge,
        };
        let root = stored("root@x", None, &[], "maya@x", 100);
        let middle = stored("middle@x", Some("root@x"), &["root@x"], "sam@x", 200);
        let parent = stored(
            "parent@x",
            Some("middle@x"),
            &["root@x", "middle@x"],
            "ada@x",
            300,
        );
        let store = crate::Store::open_in_memory().unwrap();
        store.upsert_account(&account).unwrap();
        for message in [&root, &middle, &parent] {
            store.upsert_message(message).unwrap();
        }
        let thread = store
            .message(&account.id, &parent.headers.message_id)
            .unwrap()
            .unwrap()
            .thread_id;

        // Reply as the inbox does: from the stored parent.
        let from_store = store
            .message(&account.id, &MessageId::new("<parent@x>"))
            .unwrap()
            .unwrap();
        let start = start_reply(
            ReplyKind::Reply,
            &from_store,
            &account.email,
            std::slice::from_ref(&account.email),
            &FolderRoles::default(),
        );
        let outgoing = super::super::mime::build_outgoing(
            account.id.clone(),
            &start.fields,
            "Sounds good.\n",
            &[],
            &start.parts,
        );
        // The Sent copy, as sync fetches and stores it.
        let sent = crate::imap::to_message(
            &account.id,
            "Sent",
            "Sent",
            1,
            9,
            &["\\Seen".to_string()],
            &outgoing.mime,
        );
        assert_eq!(sent.headers.message_id, outgoing.message_id);
        assert_eq!(
            sent.headers.in_reply_to,
            Some(MessageId::new("parent@x")),
            "the send confirmation binds this parent"
        );
        assert_eq!(outgoing.draft.in_reply_to, Some(MessageId::new("parent@x")));
        let chain: Vec<&str> = sent
            .headers
            .references
            .iter()
            .map(MessageId::as_str)
            .collect();
        assert_eq!(chain, vec!["root@x", "middle@x", "parent@x"]);
        assert_eq!(sent.headers.subject, "Re: Plans");
        assert_eq!(store.upsert_message(&sent).unwrap(), thread);
        let shown = store.thread_messages(&account.id, &thread).unwrap();
        assert_eq!(shown.len(), 4);
        assert!(
            shown
                .iter()
                .any(|message| message.headers.message_id == outgoing.message_id)
        );

        // A mailbox that never got the parent or the middle message still
        // threads the reply with the root, through References.
        let other = crate::Store::open_in_memory().unwrap();
        other.upsert_account(&account).unwrap();
        let root_thread = other.upsert_message(&root).unwrap();
        assert_eq!(other.upsert_message(&sent).unwrap(), root_thread);
    }
}
