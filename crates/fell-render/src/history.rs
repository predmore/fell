//! Quoted history and signatures in received mail.
//!
//! The conversation view folds earlier messages and signatures away, as it
//! already does for `>` lines and `-- ` in plain text. [`fold_history`]
//! marks the top-level blocks of a [`StyledDocument`] that are history.
//! Plain mail goes through the same classifier after its `>` lines are
//! grouped into quote blocks.
//!
//! The HTML walk helps by turning the containers mail clients write around
//! quoted history (`gmail_quote`, `protonmail_quote`, `yahoo_quoted`) into one
//! [`Block::Quote`], and by starting a signature container (`gmail_signature`,
//! `moz-signature`, Outlook's `#Signature`) with the RFC 3676 `-- ` line.
//! Outlook quotes without either: it writes a `From:` / `Sent:` /
//! `Subject:` header block (in `#divRplyFwdMsg`, or after
//! `-----Original Message-----`), or an `#appendonsend` divider. Everything
//! after the divider is the earlier mail.

use std::ops::Range;

use crate::document::{Block, Inline, StyledDocument};
use crate::header_date::{HeaderDate, parse_header_date};

/// What a folded section holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fold {
    Quote,
    Signature,
    /// A signature with the quoted history right under it: one fold.
    SignatureAndQuote,
    /// Quoted history with the sender's signature under it.
    QuoteAndSignature,
}

/// A run of top-level blocks. `fold` is `None` for what the sender wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub fold: Option<Fold>,
    pub blocks: Range<usize>,
    /// A short signature shown in place ("Sent from my iPhone"): painted
    /// in the dimmed colour. Only on an open section.
    pub quiet: bool,
    /// Quoted text the sender answers below it, in an interleaved reply:
    /// open, under the history rule, in the dimmed colour. Only on an open
    /// section.
    pub quoted: bool,
    /// A forwarded header's compact line. Its original blocks remain
    /// available for matching the source HTML in the web reader.
    pub forwarded_from: Option<ForwardedFrom>,
    /// Part of a forwarded message: its header and everything after it.
    /// The reader sets the forward apart so it doesn't read as the
    /// sender's own words.
    pub forwarded: bool,
}

/// Who sent a forwarded message, and when, from its header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardedFrom {
    pub name: String,
    /// The header's Date or Sent field as written.
    pub date: String,
    /// The date, when it reads with certainty. The reader shows it like
    /// every other date, and the text as written otherwise.
    pub when: Option<HeaderDate>,
}

impl ForwardedFrom {
    /// "Forwarded from Vela Tarn · Nov 24, 2026, 2:40 PM", with the date
    /// as written.
    pub fn summary(&self) -> String {
        self.summary_with(&self.date)
    }

    /// The compact line with the date shown as `date`.
    pub fn summary_with(&self, date: &str) -> String {
        format!("Forwarded from {} · {date}", self.name)
    }
}

/// A document and its sections, in order. The sections cover every block.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FoldedDocument {
    pub document: StyledDocument,
    pub sections: Vec<Section>,
}

impl FoldedDocument {
    /// The whole document as one unfolded section.
    pub fn unfolded(mut document: StyledDocument) -> Self {
        document.blocks.retain(|block| !is_reply_boundary(block));
        let len = document.blocks.len();
        let sections = if len == 0 {
            Vec::new()
        } else {
            vec![Section {
                fold: None,
                blocks: 0..len,
                quiet: false,
                quoted: false,
                forwarded_from: None,
                forwarded: false,
            }]
        };
        Self { document, sections }
    }

    pub fn blocks(&self, section: &Section) -> &[Block] {
        &self.document.blocks[section.blocks.clone()]
    }

    /// Plain mail uses hard breaks for layout, including indentation in
    /// later paragraphs. Preserve those breaks and spaces for the reader.
    pub fn plain_section_text(&self, section: &Section) -> String {
        let mut text = String::new();
        write_plain_paragraphs(&mut text, self.blocks(section));
        text
    }

    pub fn has_folds(&self) -> bool {
        self.sections.iter().any(|section| section.fold.is_some())
    }

    /// The blocks a forward's opened header shows: its fields, without
    /// the "Forwarded message" or "Original Message" banner above them,
    /// which repeats what the forward's rule and compact line already say.
    /// Other sections show all their blocks.
    pub fn header_blocks(&self, section: &Section) -> std::ops::Range<usize> {
        let mut blocks = section.blocks.clone();
        if section.forwarded_from.is_some() {
            while blocks.len() > 1 && is_forward_banner(&self.document.blocks[blocks.start]) {
                blocks.start += 1;
            }
        }
        blocks
    }
}

fn write_plain_paragraphs(text: &mut String, blocks: &[Block]) {
    for (index, block) in blocks.iter().enumerate() {
        if index > 0 {
            text.push_str("\n\n");
        }
        match block {
            Block::Paragraph { inlines } => push_inlines(text, inlines),
            Block::Quote { blocks } => write_plain_paragraphs(text, blocks),
            _ => text.push_str(&StyledDocument::blocks_text(std::slice::from_ref(block))),
        }
    }
}

pub(crate) enum Marker {
    Quote,
    Signature,
    /// Outlook's header over the message it answers.
    ReplyHeader,
    /// Outlook's divider before the earlier mail, even without a header.
    ReplyBoundary,
}

pub(crate) fn is_reply_boundary(block: &Block) -> bool {
    matches!(block, Block::ReplyHeader { blocks } if blocks.is_empty())
}

/// History containers that mail clients mark with a class or id.
pub(crate) fn marker(element: &scraper::node::Element) -> Option<Marker> {
    const QUOTES: &[&str] = &["gmail_quote", "gmail_quote_container", "protonmail_quote"];
    const SIGNATURES: &[&str] = &[
        "gmail_signature",
        "moz-signature",
        "protonmail_signature_block",
    ];
    // Yahoo prefixes its classes per message: `ydp5a6b7c8dyahoo_quoted`.
    if element.classes().any(|class| {
        QUOTES.iter().any(|known| class.eq_ignore_ascii_case(known))
            || class.to_ascii_lowercase().ends_with("yahoo_quoted")
    }) {
        return Some(Marker::Quote);
    }
    if element
        .id()
        .is_some_and(|id| id.eq_ignore_ascii_case("divRplyFwdMsg"))
    {
        return Some(Marker::ReplyHeader);
    }
    if element
        .id()
        .is_some_and(|id| id.eq_ignore_ascii_case("appendonsend"))
    {
        return Some(Marker::ReplyBoundary);
    }
    if element.classes().any(|class| {
        SIGNATURES
            .iter()
            .any(|known| class.eq_ignore_ascii_case(known))
    }) || element
        .id()
        .is_some_and(|id| id.eq_ignore_ascii_case("signature"))
    {
        return Some(Marker::Signature);
    }
    None
}

/// One quote for a history container. The `blockquote` inside it is the same
/// quote, so its blocks join the attribution line under one rule. A reply
/// written inline (Gmail puts the answers between the quoted pieces, inside
/// the container) stays as it is, so each answer keeps its own place.
pub(crate) fn quote_container(blocks: Vec<Block>) -> Vec<Block> {
    if blocks.is_empty() {
        return blocks;
    }
    if begins_with_forward(&blocks) {
        return blocks;
    }
    let first_quote = blocks
        .iter()
        .position(|block| matches!(block, Block::Quote { .. }));
    if let Some(first) = first_quote
        && blocks[first + 1..]
            .iter()
            .any(|block| !matches!(block, Block::Quote { .. }) && !is_blank(block))
    {
        return blocks;
    }
    let mut joined = Vec::with_capacity(blocks.len());
    for block in blocks {
        match block {
            Block::Quote { blocks } => joined.extend(blocks),
            other => joined.push(other),
        }
    }
    vec![Block::Quote { blocks: joined }]
}

/// A signature container starts with the `-- ` line plain text uses.
pub(crate) fn signature_container(mut blocks: Vec<Block>) -> Vec<Block> {
    if blocks.is_empty() {
        return blocks;
    }
    let marked = blocks.first().is_some_and(|block| match block {
        Block::Paragraph { inlines } => first_line_is_rule(inlines),
        _ => false,
    });
    if !marked {
        blocks.insert(
            0,
            Block::Paragraph {
                inlines: vec![Inline::Text(crate::html::SIGNATURE_DELIMITER.into())],
            },
        );
    }
    blocks
}

/// Mark quoted history and signatures among the top-level blocks.
///
/// Only the history after the sender's last own words folds: in an
/// interleaved reply (a question quoted, answered, the next quoted) the
/// quotes the sender answers stay open, marked [`Section::quoted`].
/// An explicit forward or an Outlook forward identified by its subject
/// opens the forwarded message. The history under that message can still fold.
///
/// Folds nothing when that would leave nothing unfolded, so a bare forward
/// or a message that is all quote still shows.
pub fn fold_history(document: StyledDocument, subject: &str) -> FoldedDocument {
    let mut folded = classify_history(expose_forwards(document), subject, true);
    folded.sections = join_adjacent_folds(folded.sections);
    folded
}

/// The same history sections for plain-text mail. Adjacent signature and
/// quote sections remain separate so the plain reader can preserve quote
/// levels when copying them from a shared fold.
pub fn fold_plain_history(body: &str, subject: &str) -> FoldedDocument {
    classify_history(crate::html::plain_context_document(body), subject, true)
}

/// Sender-authored paragraphs for search and context. Interleaved reply
/// quotations and short signatures are omitted just like trailing history.
pub fn authored_paragraphs(body: &str, subject: &str) -> Vec<String> {
    if crate::looks_like_html(body) {
        return authored_html_paragraphs(body, subject);
    }
    authored_plain_paragraphs(body, subject)
}

/// Sender-authored paragraphs from a known plain MIME part.
pub fn authored_plain_paragraphs(body: &str, subject: &str) -> Vec<String> {
    authored_document_paragraphs(crate::html::plain_context_document(body), subject)
}

/// Sender-authored paragraphs from a known HTML MIME part, which can
/// start with an XML preamble or ordinary text.
pub fn authored_html_paragraphs(html: &str, subject: &str) -> Vec<String> {
    authored_document_paragraphs(
        expose_forwards(crate::html::html_document(html, true)),
        subject,
    )
}

fn authored_document_paragraphs(document: StyledDocument, subject: &str) -> Vec<String> {
    let folded = classify_history(document, subject, false);
    folded
        .sections
        .iter()
        .filter(|section| section.fold.is_none())
        .flat_map(|section| &folded.document.blocks[section.blocks.clone()])
        .map(|block| StyledDocument::blocks_text(std::slice::from_ref(block)))
        .filter(|text| !text.is_empty())
        .collect()
}

fn classify_history(document: StyledDocument, subject: &str, reader: bool) -> FoldedDocument {
    let (blocks, header_ends) =
        flatten_reply_headers(split_history_lines(split_signature_rules(document.blocks)));
    let mut kinds: Vec<Option<Fold>> = Vec::with_capacity(blocks.len());
    let mut drop = vec![false; blocks.len()];
    let mut rest_is_quote = false;
    let mut in_signature = false;
    let mut forward_subject = is_forward_subject(subject);
    let mut kept_forward_quote = false;
    let mut after_forward_line = None;
    let mut forward_body_start = None;
    let mut forwarded_headers = Vec::new();
    let mut forward_header_end = 0;
    // Where the first forward begins. Its text answers nothing above it.
    let mut forward_start = None;
    for (at, block) in blocks.iter().enumerate() {
        if rest_is_quote {
            kinds.push(Some(Fold::Quote));
            continue;
        }
        if at < forward_header_end {
            kinds.push(None);
            continue;
        }
        if block_text(block).as_deref().is_some_and(is_forward_line) {
            in_signature = false;
            forward_subject = false;
            after_forward_line = Some(at);
            forward_body_start = Some(at + 1);
            forward_start.get_or_insert(at);
            kinds.push(None);
            continue;
        }
        if is_original_message(block)
            && (after_forward_line.is_some()
                || forward_subject
                || (at + 1 < blocks.len() && starts_outlook_history(&blocks, at + 1) == Some(true)))
        {
            forward_start.get_or_insert(*after_forward_line.get_or_insert(at));
            forward_subject = false;
            forward_body_start = Some(at + 1);
            kinds.push(None);
            continue;
        }
        let header = match header_ends[at] {
            Some(end) if end == at => starts_outlook_history(&blocks, at).or(Some(false)),
            Some(end) => {
                content_after(&blocks[end..]).then_some(is_forward_header(&blocks[at..end]))
            }
            None => starts_outlook_history(&blocks, at),
        };
        if (after_forward_line.is_some() || forward_subject || header == Some(true))
            && let Some((end, summary)) = forwarded_header(&blocks, at)
        {
            in_signature = false;
            forward_subject = false;
            forward_body_start = Some(end);
            forward_header_end = end;
            let start = after_forward_line.take().unwrap_or(at);
            forward_start.get_or_insert(start);
            if reader {
                forwarded_headers.push((start..end, summary));
            }
            kinds.push(None);
            continue;
        }
        match header {
            // Keep unconventional forward headers intact too. Consume the
            // forward signal here so it can't exempt a later reply header.
            Some(forward) if forward || forward_subject || after_forward_line.is_some() => {
                in_signature = false;
                forward_subject = false;
                forward_start.get_or_insert(after_forward_line.take().unwrap_or(at));
                forward_body_start = Some(at + 1);
                kinds.push(None);
                continue;
            }
            Some(_) => {
                rest_is_quote = true;
                // The rule Outlook draws above the header goes with it.
                if at > 0 && matches!(blocks[at - 1], Block::ThematicBreak) {
                    kinds[at - 1] = Some(Fold::Quote);
                }
                include_attribution(&blocks, &mut kinds, at);
                kinds.push(Some(Fold::Quote));
                continue;
            }
            None => {}
        }
        if after_forward_line.is_some()
            && block_text(block).is_some_and(|text| {
                text.lines()
                    .next()
                    .and_then(header_field)
                    .is_some_and(|(field, _)| field == "From")
            })
        {
            after_forward_line = None;
            forward_body_start = Some(at + 1);
            kinds.push(None);
            continue;
        }
        if !is_blank(block) {
            after_forward_line = None;
        }
        match block {
            // Some clients wrap the forwarded body in a quote. Text above
            // it may be part of an unparsed header. Keep the first quote
            // open. If other body text intervenes, an attribution can
            // identify this quote as history.
            Block::Quote { blocks: quoted }
                if forward_body_start.is_some_and(|start| {
                    blocks[start..at].iter().all(is_blank)
                        || (preceding_attribution(&blocks, at).is_none()
                            && !starts_with_attribution(quoted))
                }) || (forward_subject && !kept_forward_quote) =>
            {
                in_signature = false;
                forward_body_start = None;
                kept_forward_quote = true;
                kinds.push(None);
            }
            Block::Quote { .. } => {
                in_signature = false;
                forward_body_start = None;
                include_attribution(&blocks, &mut kinds, at);
                kinds.push(Some(Fold::Quote));
            }
            Block::Paragraph { inlines } if first_line_is_rule(inlines) => {
                in_signature = true;
                drop[at] = inlines_text(inlines).trim() == "--";
                kinds.push(Some(Fold::Signature));
            }
            Block::Code { text, .. } if code_starts_with_rule(text) => {
                in_signature = true;
                kinds.push(Some(Fold::Signature));
            }
            _ if in_signature => kinds.push(Some(Fold::Signature)),
            _ => kinds.push(None),
        }
    }
    mark_trailers(&blocks, &mut kinds);
    let own = |at: usize| {
        kinds[at].is_none()
            && !drop[at]
            && !is_blank(&blocks[at])
            // Fine print below the history does not indicate an answer.
            && !matches!(blocks[at], Block::Small { .. })
    };
    // Quotes the sender answers under them stay open. A forward below
    // the history is not an answer to it, so only the sender's text above
    // the forward keeps history above the forward open.
    let mut quoted = vec![false; blocks.len()];
    if reader {
        let Some(last_own) = (0..blocks.len()).rev().find(|&at| own(at)) else {
            return FoldedDocument::unfolded(StyledDocument { blocks });
        };
        let forward = forward_start.map(|start| {
            let last_above = (0..start).rev().find(|&at| own(at)).unwrap_or(0);
            (start, last_above)
        });
        for at in 0..last_own {
            let answered = match forward {
                Some((start, last_above)) if at < start => at < last_above,
                _ => true,
            };
            if kinds[at] == Some(Fold::Quote) && answered {
                kinds[at] = None;
                quoted[at] = true;
            }
        }
    }
    let forward_from = forwarded_headers.first().map(|(range, _)| range.start);
    let mut kept = Vec::with_capacity(blocks.len());
    let mut sections: Vec<Section> = Vec::new();
    let mut headers = forwarded_headers.into_iter().peekable();
    let mut forward_end = 0;
    for (index, (((block, kind), dropped), quoted)) in blocks
        .into_iter()
        .zip(kinds)
        .zip(drop)
        .zip(quoted)
        .enumerate()
    {
        if dropped {
            continue;
        }
        let block = match (kind, block) {
            (Some(Fold::Signature), Block::Paragraph { inlines }) => {
                match strip_first_rule_line(inlines) {
                    Some(inlines) => Block::Paragraph { inlines },
                    None => continue,
                }
            }
            (Some(Fold::Signature), Block::Code { text, large })
                if code_starts_with_rule(&text) =>
            {
                let rest = text
                    .split_once('\n')
                    .map(|(_, rest)| rest.to_string())
                    .unwrap_or_default();
                if rest.trim().is_empty() {
                    continue;
                }
                Block::Code { text: rest, large }
            }
            (_, block) => block,
        };
        let summary = headers
            .next_if(|(range, _)| index == range.start)
            .map(|(range, summary)| {
                forward_end = range.end;
                summary
            });
        let forwarded = forward_from.is_some_and(|start| index >= start);
        let at = kept.len();
        kept.push(block);
        match sections.last_mut() {
            Some(last)
                if last.fold == kind
                    && last.quoted == quoted
                    && last.forwarded == forwarded
                    && summary.is_none()
                    && last.forwarded_from.is_some() == (index < forward_end) =>
            {
                last.blocks.end = at + 1;
            }
            _ => sections.push(Section {
                fold: kind,
                blocks: at..at + 1,
                quiet: summary.is_some(),
                quoted,
                forwarded_from: summary,
                forwarded,
            }),
        }
    }
    let sections = if reader {
        show_short_signatures(sections, &kept)
    } else {
        sections
    };
    FoldedDocument {
        document: StyledDocument { blocks: kept },
        sections,
    }
}

/// Longest signature shown in place. A name and a line under it cost less
/// to read than the fold that would hide them.
const INLINE_SIGNATURE_LINES: usize = 2;

/// Show signatures of [`INLINE_SIGNATURE_LINES`] or fewer in place, as a
/// quiet section the painter dims.
fn show_short_signatures(sections: Vec<Section>, blocks: &[Block]) -> Vec<Section> {
    let mut out: Vec<Section> = Vec::with_capacity(sections.len());
    for mut section in sections {
        if section.fold == Some(Fold::Signature) {
            let signature = &blocks[section.blocks.clone()];
            let text = StyledDocument::blocks_text(signature);
            let lines = text.lines().filter(|line| !line.trim().is_empty()).count();
            if lines <= INLINE_SIGNATURE_LINES
                && !signature.iter().filter_map(block_trailer).any(|kind| {
                    matches!(kind, Trailer::Disclaimer)
                        || (lines != 1 && matches!(kind, Trailer::MobileSignature))
                })
            {
                section.fold = None;
                section.quiet = true;
            }
        }
        match out.last_mut() {
            Some(last)
                if last.fold == section.fold
                    && last.quiet == section.quiet
                    && last.quoted == section.quoted
                    && last.forwarded == section.forwarded
                    && last.forwarded_from.is_none()
                    && section.forwarded_from.is_none() =>
            {
                last.blocks.end = section.blocks.end
            }
            _ => out.push(section),
        }
    }
    out
}

/// A signature with the quote right under it (or over it) is one fold:
/// `Signature and quoted text`. One line to open, not two.
fn join_adjacent_folds(sections: Vec<Section>) -> Vec<Section> {
    let mut out: Vec<Section> = Vec::with_capacity(sections.len());
    for section in sections {
        if let (Some(last), Some(next)) = (out.last_mut(), section.fold)
            && let Some(above) = last.fold
            && last.forwarded == section.forwarded
        {
            let kind = match (above, next) {
                (Fold::Signature, Fold::Quote) => Some(Fold::SignatureAndQuote),
                (Fold::Quote, Fold::Signature) => Some(Fold::QuoteAndSignature),
                (Fold::SignatureAndQuote, Fold::Quote | Fold::Signature) => {
                    Some(Fold::SignatureAndQuote)
                }
                (Fold::QuoteAndSignature, Fold::Quote | Fold::Signature) => {
                    Some(Fold::QuoteAndSignature)
                }
                _ => None,
            };
            if let Some(kind) = kind {
                last.fold = Some(kind);
                last.blocks.end = section.blocks.end;
                continue;
            }
        }
        out.push(section);
    }
    out
}

/// Gmail wraps a new forward in `gmail_quote`. Apple Mail sometimes puts a
/// cite block just below its forward line. Expose the forwarded body at the
/// current level, leaving any nested history intact.
fn expose_forwards(StyledDocument { blocks }: StyledDocument) -> StyledDocument {
    let mut out = Vec::with_capacity(blocks.len());
    let mut after_forward_line = false;
    let mut after_attribution = false;
    for block in blocks {
        match block {
            Block::Quote { blocks }
                if after_forward_line || (!after_attribution && begins_with_forward(&blocks)) =>
            {
                out.extend(blocks);
                after_forward_line = false;
            }
            other => {
                if !is_blank(&other) {
                    let text = block_text(&other);
                    let last = text.as_deref().and_then(|text| text.lines().last());
                    after_forward_line = last.is_some_and(is_forward_line);
                    after_attribution = last.is_some_and(is_attribution_line)
                        || text.is_some_and(|text| is_attribution_line(&text));
                }
                out.push(other);
            }
        }
    }
    StyledDocument { blocks: out }
}

fn begins_with_forward(blocks: &[Block]) -> bool {
    blocks
        .first()
        .and_then(block_text)
        .is_some_and(|text| text.lines().next().is_some_and(is_forward_line))
}

/// Give a history line its own block when it ends or starts a paragraph of
/// lines: an `On … wrote:` line over a quote, an Outlook `From:` header
/// line or `-----Original Message-----`, a forward line, and a phone's
/// `Sent from my …`.
fn split_history_lines(blocks: Vec<Block>) -> Vec<Block> {
    let mut out = Vec::with_capacity(blocks.len());
    let mut blocks = blocks.into_iter().peekable();
    while let Some(block) = blocks.next() {
        let Block::Paragraph { inlines } = block else {
            out.push(block);
            continue;
        };
        let lines = split_lines(&inlines);
        if lines.len() < 2 {
            out.push(Block::Paragraph { inlines });
            continue;
        }
        let quote_next = matches!(blocks.peek(), Some(Block::Quote { .. }));
        let text: Vec<_> = lines.iter().map(|line| inlines_text(line)).collect();
        let end = text.iter().rposition(|line| !line.trim().is_empty());
        let attribution = end.filter(|_| quote_next).and_then(|end| {
            if is_attribution_line(&text[end]) {
                Some(end)
            } else if end > 0 && is_attribution_line(&text[end - 1..=end].join(" ")) {
                Some(end - 1)
            } else {
                None
            }
        });
        let mut start = 0;
        let mut active_field = None;
        for (at, line) in text.iter().enumerate() {
            let forward_line = is_forward_line(line);
            let original_message = line.trim() == "-----Original Message-----";
            let field = header_field(line).map(|(key, _)| key);
            let from = field == Some("From")
                && (is_quoted_from_line(line)
                    || at == 0
                    || is_forward_line(&text[at - 1])
                    || text[at - 1].trim() == "-----Original Message-----"
                    || text.get(at + 1).is_some_and(|next| {
                        continues_header("From", line, next) && names_an_address(next)
                    }));
            let header_body = active_field
                .is_some_and(|key| field.is_none() && !continues_header(key, &text[at - 1], line));
            if at > start
                && (forward_line
                    || original_message
                    || from
                    || header_body
                    || attribution == Some(at)
                    || (end == Some(at) && is_phone_signature(line))
                    || is_forward_line(&text[at - 1])
                    || text[at - 1].trim() == "-----Original Message-----")
            {
                out.push(Block::Paragraph {
                    inlines: join_lines(&lines[start..at]),
                });
                start = at;
            }
            active_field = if from || (active_field.is_some() && !header_body) {
                field.or(active_field)
            } else {
                None
            };
        }
        out.push(Block::Paragraph {
            inlines: join_lines(&lines[start..]),
        });
    }
    out
}

fn split_lines(inlines: &[Inline]) -> Vec<&[Inline]> {
    inlines
        .split(|inline| matches!(inline, Inline::LineBreak))
        .collect()
}

fn join_lines(lines: &[&[Inline]]) -> Vec<Inline> {
    let mut out = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        if at > 0 {
            out.push(Inline::LineBreak);
        }
        out.extend_from_slice(line);
    }
    out
}

/// Split a paragraph at a `--` line in its middle, so the signature starts
/// its own paragraph: `Thanks,<br>Jon<br>-- <br>Jon Doe` is two blocks.
fn split_signature_rules(blocks: Vec<Block>) -> Vec<Block> {
    let mut out = Vec::with_capacity(blocks.len());
    for block in blocks {
        let Block::Paragraph { inlines } = block else {
            out.push(block);
            continue;
        };
        match rule_line_start(&inlines) {
            Some(start) if start > 0 => {
                let mut before = inlines;
                let after = before.split_off(start);
                // The line break before the rule ends the first paragraph.
                while matches!(before.last(), Some(Inline::LineBreak)) {
                    before.pop();
                }
                if !before.is_empty() {
                    out.push(Block::Paragraph { inlines: before });
                }
                out.push(Block::Paragraph { inlines: after });
            }
            _ => out.push(Block::Paragraph { inlines }),
        }
    }
    out
}

/// Flatten Outlook's reply headers in place and record where each one ends.
/// The empty `#appendonsend` marker puts a zero-length header at the first
/// visible block that follows. An explicit reply header there takes precedence.
fn flatten_reply_headers(blocks: Vec<Block>) -> (Vec<Block>, Vec<Option<usize>>) {
    let mut out = Vec::with_capacity(blocks.len());
    let mut ends = Vec::with_capacity(blocks.len());
    let mut pending_boundary = false;
    for block in blocks {
        match block {
            Block::ReplyHeader { blocks: inner } if !inner.is_empty() => {
                let start = out.len();
                let end = start + inner.len();
                out.extend(inner);
                ends.push(Some(end));
                ends.extend(std::iter::repeat_n(None, end - start - 1));
                pending_boundary = false;
            }
            Block::ReplyHeader { .. } => pending_boundary = true,
            other => {
                let starts_history = pending_boundary
                    && !matches!(other, Block::ThematicBreak)
                    && !crate::html::block_is_empty(&other);
                ends.push(starts_history.then_some(out.len()));
                pending_boundary &= !starts_history;
                out.push(other);
            }
        }
    }
    (out, ends)
}

/// Whether anything a reader could see follows: a header over nothing is
/// the sender's own text, not history.
fn content_after(blocks: &[Block]) -> bool {
    blocks.iter().any(|block| !is_blank(block))
}

/// Index of the first inline of the first line that is the `-- ` rule.
fn rule_line_start(inlines: &[Inline]) -> Option<usize> {
    let mut start = 0;
    for (at, inline) in inlines.iter().enumerate() {
        if matches!(inline, Inline::LineBreak) {
            if is_rule(&inlines[start..at]) {
                return Some(start);
            }
            start = at + 1;
        }
    }
    is_rule(&inlines[start..]).then_some(start)
}

/// RFC 3676: two dashes and a space, then nothing. A bare `--` is the
/// sender's own text (a divider, an em dash typed as two).
fn is_rule(line: &[Inline]) -> bool {
    !line.is_empty()
        && line.iter().all(|inline| matches!(inline, Inline::Text(_)))
        && is_rule_text(&inlines_text(line))
}

fn is_rule_text(line: &str) -> bool {
    crate::plain_history::is_signature_rule(line.trim_start())
}

fn first_line_is_rule(inlines: &[Inline]) -> bool {
    rule_line_start(inlines) == Some(0)
}

/// Drop the `--` line. `None` when nothing is left.
fn strip_first_rule_line(inlines: Vec<Inline>) -> Option<Vec<Inline>> {
    if !first_line_is_rule(&inlines) {
        return Some(inlines);
    }
    let rest: Vec<Inline> = match inlines
        .iter()
        .position(|inline| matches!(inline, Inline::LineBreak))
    {
        Some(at) => inlines.into_iter().skip(at + 1).collect(),
        None => Vec::new(),
    };
    let blank = rest.iter().all(|inline| match inline {
        Inline::Text(text) => text.trim().is_empty(),
        Inline::LineBreak => true,
        _ => false,
    });
    (!blank).then_some(rest)
}

fn code_starts_with_rule(text: &str) -> bool {
    text.lines().next().is_some_and(is_rule_text)
}

/// "Sent from my iPhone", "Get Outlook for Android" and the like, which
/// phones and apps add under a message.
pub fn is_phone_signature(text: &str) -> bool {
    let text = text.trim();
    text.len() < 60
        && !text.contains('\n')
        && [
            "Get Outlook for ",
            "Sent from my ",
            "Sent from Mail for ",
            "Sent from Yahoo Mail for ",
        ]
        .iter()
        .any(|prefix| text.starts_with(prefix))
}

enum Trailer {
    Disclaimer,
    MobileSignature,
    ContactSignature,
}

fn trailer(text: &str) -> Option<Trailer> {
    if is_disclaimer_text(text) {
        Some(Trailer::Disclaimer)
    } else if is_phone_signature(text) {
        Some(Trailer::MobileSignature)
    } else if is_contact_signature(text) {
        Some(Trailer::ContactSignature)
    } else {
        None
    }
}

fn block_trailer(block: &Block) -> Option<Trailer> {
    match block {
        Block::Small { blocks } => {
            is_disclaimer_text(&StyledDocument::blocks_text(blocks)).then_some(Trailer::Disclaimer)
        }
        _ => block_text(block).as_deref().and_then(trailer),
    }
}

/// Only authored text can answer a `>` line. Use the raw inlines for the
/// signature rule so that its trailing space is preserved.
pub(crate) fn is_inline_reply(inlines: &[Inline]) -> bool {
    if first_line_is_rule(inlines) {
        return false;
    }
    let text = inlines_text(inlines);
    let first = text.lines().next().unwrap_or_default().trim();
    !first.is_empty()
        && !is_phone_signature(first)
        && !is_attribution_line(first)
        && !is_attribution_line(&text)
        // A probable contact signature is weak evidence of an answer,
        // even if folding it would require a following disclaimer.
        && trailer(&text).is_none()
}

/// Recognize a contiguous trailer, possibly separated from the message by
/// its quoted history. A similar sentence followed by body text stays open.
fn mark_trailers(blocks: &[Block], kinds: &mut [Option<Fold>]) {
    let mut disclaimer_underneath = false;
    for (block, kind) in blocks.iter().zip(kinds).rev() {
        if kind.is_some() || is_blank(block) {
            continue;
        }
        match block_trailer(block) {
            Some(Trailer::Disclaimer) => disclaimer_underneath = true,
            Some(Trailer::MobileSignature) => {}
            Some(Trailer::ContactSignature) if disclaimer_underneath => {}
            _ if matches!(block, Block::Small { .. }) => continue,
            _ => break,
        }
        *kind = Some(Fold::Signature);
    }
}

/// Some senders drop the space from the signature delimiter. Only treat
/// it as a signature when a disclaimer and contact details corroborate it.
fn is_contact_signature(text: &str) -> bool {
    let mut lines = text.lines();
    lines.next().is_some_and(|line| line.trim() == "--")
        && (2..=6).contains(&lines.clone().count())
        && lines.any(|line| {
            let line = line.trim();
            names_an_address(line) || line.starts_with("https://") || line.starts_with("http://")
        })
}

fn is_disclaimer_text(text: &str) -> bool {
    let text = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let common = [
        "this email and any attachments are confidential",
        "this e-mail and any attachments are confidential",
        "this message and any attachments are confidential",
        "this email may contain confidential or privileged information",
        "this email contains confidential and privileged information",
        "this email is intended solely for the named recipient",
        "this message is intended solely for the named recipient",
        "this message is intended only for the use of the individual",
        "they are intended solely for the named",
        "do not copy, distribute or rely on the contents",
        "please delete the message and any copies",
    ]
    .iter()
    .any(|prefix| text.starts_with(prefix));
    let mistaken_recipient = [
        "if you received this message in error",
        "if you have received this email in error",
        "if you are not the intended recipient",
        "confidentiality notice:",
    ]
    .iter()
    .any(|prefix| text.starts_with(prefix))
        && [
            "notify the sender",
            "delete this message",
            "delete this email",
            "do not disclose",
        ]
        .iter()
        .any(|phrase| text.contains(phrase));
    let printing_notice = matches!(
        text.trim_end_matches('.'),
        "please consider the environment before printing"
            | "please consider the environment before printing this email"
            | "please consider the environment before printing this message"
    );
    common || mistaken_recipient || printing_notice
}

fn is_original_message(block: &Block) -> bool {
    block_text(block).is_some_and(|text| text.trim() == "-----Original Message-----")
}

/// A line that only announces a forward, or space around it.
fn is_forward_banner(block: &Block) -> bool {
    is_blank(block)
        || is_original_message(block)
        || block_text(block).is_some_and(|text| is_forward_line(&text))
}

fn header_field(line: &str) -> Option<(&'static str, &str)> {
    let (field, value) = line.trim().split_once(':')?;
    let field = ["From", "Date", "Sent", "To", "Cc", "Bcc", "Subject"]
        .into_iter()
        .find(|known| known.eq_ignore_ascii_case(field))?;
    Some((field, value.trim()))
}

fn continues_header(field: &str, previous: &str, line: &str) -> bool {
    let value = line.trim();
    !value.is_empty()
        && !value.starts_with('>')
        && (line.starts_with(char::is_whitespace)
            // Gmail also hard-wraps address lists, sometimes inside <…>.
            || (matches!(field, "From" | "To" | "Cc" | "Bcc")
                && (previous.trim_end().ends_with([',', '<'])
                    || (field == "From" && value.starts_with('<') && value.ends_with('>')))
                && names_an_address(line)))
}

fn header_fields(text: &str) -> Option<Vec<(&'static str, String)>> {
    let mut fields: Vec<(&str, String)> = Vec::new();
    let mut previous = "";
    for line in text.trim().lines() {
        if let Some((key, value)) = header_field(line) {
            fields.push((key, value.to_owned()));
        } else {
            let (key, value) = fields.last_mut()?;
            if !continues_header(key, previous, line) {
                return None;
            }
            if !value.is_empty() && !value.ends_with('<') {
                value.push(' ');
            }
            value.push_str(line.trim());
        }
        previous = line;
    }
    Some(fields)
}

struct MailHeader {
    end: usize,
    from: String,
    date: String,
    subject: Option<String>,
}

/// Read just the header fields. A block with other text stays part of the
/// body, as does a second occurrence of a field.
fn mail_header(blocks: &[Block], start: usize) -> Option<MailHeader> {
    let mut seen = Vec::new();
    let mut from = None;
    let mut date = None;
    let mut subject = None;
    let mut end = start;
    for block in blocks[start..].iter().take(7) {
        let Some(text) = block_text(block) else { break };
        let Some(fields) = header_fields(&text) else {
            break;
        };
        if fields.is_empty() || (end == start && fields[0].0 != "From") {
            break;
        }
        if fields.iter().any(|(field, _)| seen.contains(field)) {
            break;
        }
        for (field, value) in fields {
            match field {
                "From" => from = Some(value),
                "Date" | "Sent" => date = Some(value),
                "Subject" => subject = Some(value),
                _ => {}
            }
            seen.push(field);
        }
        end += 1;
    }
    Some(MailHeader {
        from: from.filter(|from| !from.is_empty())?,
        date: date.filter(|date| !date.is_empty())?,
        subject,
        end,
    })
    .filter(|header| content_after(&blocks[header.end..]))
}

fn forwarded_header(blocks: &[Block], start: usize) -> Option<(usize, ForwardedFrom)> {
    let MailHeader {
        end, from, date, ..
    } = mail_header(blocks, start)?;
    let name = from
        .split_once('<')
        .or_else(|| from.split_once("[mailto:"))
        .map_or(from.as_str(), |(name, _)| name.trim().trim_matches('"'));
    let name = if name.is_empty() {
        from.trim_matches(|ch| ch == '<' || ch == '>')
    } else {
        name
    };
    Some((
        end,
        ForwardedFrom {
            name: name.to_owned(),
            when: parse_header_date(&date),
            date,
        },
    ))
}

/// Outlook starts its plain reply history with a separator or a complete
/// header with an address. A header with no body beneath it stays visible.
fn starts_outlook_history(blocks: &[Block], at: usize) -> Option<bool> {
    if is_original_message(&blocks[at]) {
        return content_after(&blocks[at + 1..]).then_some(false);
    }
    let MailHeader { from, subject, .. } = mail_header(blocks, at)?;
    let subject = subject?;
    names_an_address(&from).then(|| is_forward_subject(&subject))
}

/// A `From:` line of a quoted header: it names an address, as every
/// client's reply header does (`From: Ada <ada@example.test>`,
/// `From: ada@example.test`, `From: Ada [mailto:ada@example.test]`).
pub fn is_quoted_from_line(line: &str) -> bool {
    line.trim_start()
        .strip_prefix("From:")
        .is_some_and(names_an_address)
}

fn names_an_address(text: &str) -> bool {
    text.split(|ch: char| ch.is_whitespace() || "<>[]():;,\"'".contains(ch))
        .any(|token| {
            token.split_once('@').is_some_and(|(local, domain)| {
                !local.is_empty()
                    && domain.contains('.')
                    && !domain.starts_with('.')
                    && !domain.ends_with('.')
            })
        })
}

/// A forward's subject: `Fwd:`, `FW:`, and the German, French and Spanish
/// `WG:`, `TR:` and `RV:`, after any `[list]` tags.
pub fn is_forward_subject(subject: &str) -> bool {
    let mut rest = subject.trim_start();
    while let Some(tagged) = rest.strip_prefix('[') {
        match tagged.split_once(']') {
            Some((_, after)) => rest = after.trim_start(),
            None => break,
        }
    }
    let lower = rest.to_lowercase();
    ["fwd:", "fw:", "wg:", "tr:", "rv:"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

/// An Outlook `#divRplyFwdMsg` header over a forward.
fn is_forward_header(blocks: &[Block]) -> bool {
    blocks.iter().filter_map(block_text).any(|text| {
        header_fields(&text).map_or_else(
            || {
                text.lines().any(|line| {
                    header_field(line)
                        .is_some_and(|(key, value)| key == "Subject" && is_forward_subject(value))
                })
            },
            |fields| {
                fields
                    .iter()
                    .any(|(key, value)| *key == "Subject" && is_forward_subject(value))
            },
        )
    })
}

/// Gmail's `---------- Forwarded message ---------` and Apple Mail's
/// `Begin forwarded message:`, written as a paragraph of their own.
pub fn is_forward_line(text: &str) -> bool {
    let text = text.trim();
    (text.starts_with('-')
        && text.ends_with('-')
        && text
            .trim_matches('-')
            .trim()
            .eq_ignore_ascii_case("Forwarded message"))
        || ["Begin forwarded message:", "Forwarded message:"]
            .iter()
            .any(|line| text.eq_ignore_ascii_case(line))
}

/// The attribution immediately above its quote, including hard-wrapped
/// client headers and a blank line between the header and the quote.
fn include_attribution(blocks: &[Block], kinds: &mut [Option<Fold>], at: usize) {
    if let Some(previous) = preceding_attribution(blocks, at)
        && matches!(kinds[previous], None | Some(Fold::Signature))
    {
        kinds[previous..at].fill(Some(Fold::Quote));
    }
}

fn preceding_attribution(blocks: &[Block], at: usize) -> Option<usize> {
    let previous = (0..at).rev().find(|&at| !is_blank(&blocks[at]))?;
    block_text(&blocks[previous])
        .is_some_and(|text| is_attribution_line(&text))
        .then_some(previous)
}

fn starts_with_attribution(blocks: &[Block]) -> bool {
    blocks
        .iter()
        .find(|block| !is_blank(block))
        .and_then(block_text)
        .is_some_and(|text| {
            is_attribution_line(&text) || text.lines().next().is_some_and(is_attribution_line)
        })
}

/// Common Gmail and Apple Mail attributions, including localized headers.
pub(crate) fn is_attribution_line(text: &str) -> bool {
    let text = text.trim();
    if text.len() >= 400 || text.lines().count() > 2 {
        return false;
    }
    let Some(text) = text.strip_suffix(':').map(str::trim_end) else {
        return false;
    };
    english_attribution(text)
        || (text.starts_with("Le ") && text.ends_with(" a écrit"))
        || (text.starts_with("El ") && text.ends_with(" escribió"))
        || (text.starts_with("Em ") && text.ends_with(" escreveu"))
        || (text.starts_with("Am ") && (text.ends_with(" schrieb") || text.contains(" schrieb ")))
        || (text.starts_with("Op ") && (text.ends_with(" schreef") || text.contains(" schreef ")))
}

fn english_attribution(text: &str) -> bool {
    let Some(text) = text
        .strip_prefix("On ")
        .and_then(|text| text.strip_suffix(" wrote"))
    else {
        return false;
    };
    if names_an_address(text) {
        return true;
    }
    let Some((date, writer)) = text.rsplit_once(',') else {
        return false;
    };
    if matches!(writer.trim(), "" | "I" | "we" | "We") {
        return false;
    }
    let day = date.split([',', ' ']).next().unwrap_or_default();
    date.contains(|ch: char| ch.is_ascii_digit())
        || [
            "Mon",
            "Monday",
            "Tue",
            "Tuesday",
            "Wed",
            "Wednesday",
            "Thu",
            "Thursday",
            "Fri",
            "Friday",
            "Sat",
            "Saturday",
            "Sun",
            "Sunday",
        ]
        .iter()
        .any(|name| day.eq_ignore_ascii_case(name))
}

fn is_blank(block: &Block) -> bool {
    match block {
        Block::Paragraph { inlines } => inlines_text(inlines).trim().is_empty(),
        Block::Small { blocks } | Block::ReplyHeader { blocks } => blocks.iter().all(is_blank),
        Block::ThematicBreak => true,
        _ => false,
    }
}

fn block_text(block: &Block) -> Option<String> {
    match block {
        Block::Paragraph { inlines } | Block::Heading { inlines, .. } => {
            Some(inlines_text(inlines))
        }
        _ => None,
    }
}

fn inlines_text(inlines: &[Inline]) -> String {
    let mut out = String::new();
    push_inlines(&mut out, inlines);
    out
}

fn push_inlines(out: &mut String, inlines: &[Inline]) {
    for inline in inlines {
        match inline {
            Inline::Text(text) | Inline::Code(text) => out.push_str(text),
            Inline::Emphasis(children)
            | Inline::Strong(children)
            | Inline::Strike(children)
            | Inline::Link { children, .. } => push_inlines(out, children),
            Inline::Image { alt, .. } => out.push_str(alt),
            Inline::LineBreak => out.push('\n'),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::html_to_document;

    fn folded(html: &str) -> FoldedDocument {
        fold_history(html_to_document(html), "Re: Plans")
    }

    fn texts(doc: &FoldedDocument) -> Vec<(Option<Fold>, String)> {
        doc.sections
            .iter()
            .map(|section| {
                let text = StyledDocument {
                    blocks: doc.blocks(section).to_vec(),
                }
                .plain_text();
                (section.fold, text)
            })
            .collect()
    }

    #[test]
    fn authored_text_drops_interleaved_quotes_and_short_signatures() {
        let html = "<p>On Monday, Ada wrote:</p><blockquote>Lunch?</blockquote>\
                    <p>Yes.</p><div class=\"gmail_signature\">Ada</div>";
        assert_eq!(authored_paragraphs(html, "Re: Plans"), ["Yes."]);
        assert!(authored_paragraphs("> Lunch?", "Re: Plans").is_empty());
        assert!(authored_paragraphs("Sent from my iPhone", "Re: Plans").is_empty());
    }

    #[test]
    fn a_gmail_reply_folds_its_quote_and_signature() {
        let doc = folded(
            r#"<div dir="ltr"><div>Thursday works.</div><br clear="all"><div><br></div>-- <br><div dir="ltr" class="gmail_signature">Jon Ames<br>Fell<br>fell.test</div></div><br><div class="gmail_quote gmail_quote_container"><div dir="ltr" class="gmail_attr">On Mon, Jan 5, 2026 at 9:00 AM Ada &lt;ada@example.test&gt; wrote:<br></div><blockquote class="gmail_quote" style="margin:0px 0px 0px 0.8ex"><div dir="ltr">Does Thursday work?</div></blockquote></div>"#,
        );
        let sections = texts(&doc);
        // The signature and the quote under it are one fold.
        assert_eq!(sections.len(), 2, "{sections:?}");
        assert_eq!(sections[0], (None, "Thursday works.".into()));
        assert_eq!(sections[1].0, Some(Fold::SignatureAndQuote));
        assert!(sections[1].1.starts_with("Jon Ames\nFell\nfell.test\n"));
        assert!(sections[1].1.contains("wrote:"));
        assert!(sections[1].1.contains("Does Thursday work?"));
        // One quote rule for the container and its blockquote.
        let quote = doc.blocks(&doc.sections[1]);
        let Some(Block::Quote { blocks }) = quote.last() else {
            panic!("{quote:?}");
        };
        assert!(
            !blocks
                .iter()
                .any(|block| matches!(block, Block::Quote { .. }))
        );
    }

    #[test]
    fn an_outlook_reply_chain_folds_from_the_first_header() {
        let doc = folded(
            "<div>Amen</div><div>Get Outlook for Android</div><div id=\"appendonsend\"></div><hr><div id=\"divRplyFwdMsg\"><font><b>From:</b> Ada &lt;ada@example.test&gt;<br><b>Sent:</b> Monday, January 5, 2026 9:00 AM<br><b>To:</b> Jon<br><b>Subject:</b> Re: Plans</font></div><div>Earlier text</div><hr><div><b>From:</b> Jon<br><b>Sent:</b> Sunday<br><b>Subject:</b> Plans</div><div>Even earlier</div>",
        );
        let sections = texts(&doc);
        // One line of signature shows in place, dimmed.
        assert_eq!(sections[0], (None, "Amen".into()));
        assert_eq!(sections[1], (None, "Get Outlook for Android".into()));
        assert!(doc.sections[1].quiet);
        assert_eq!(sections[2].0, Some(Fold::Quote));
        assert!(sections[2].1.contains("Earlier text"));
        assert!(sections[2].1.contains("Even earlier"));
        assert_eq!(sections.len(), 3);
    }

    #[test]
    fn an_outlook_reply_chain_folds_at_appendonsend_without_a_header() {
        let doc = folded(
            r#"<div>Booked.</div><div id="appendonsend"></div><hr><p><img src="cid:one"><img src="cid:two"></p><div>Earlier text</div><div>Even earlier</div>"#,
        );
        assert_eq!(
            texts(&doc),
            vec![
                (None, "Booked.".into()),
                (Some(Fold::Quote), "Earlier text\nEven earlier".into()),
            ]
        );
        assert!(matches!(
            doc.blocks(&doc.sections[1]).first(),
            Some(Block::ThematicBreak)
        ));
    }

    #[test]
    fn appendonsend_adds_no_block_when_history_is_unfolded() {
        let with_marker = html_to_document(
            r#"<p style="font-size:10px">One</p><div id="appendonsend"></div><p style="font-size:10px">Two</p>"#,
        );
        let without_marker = html_to_document(
            r#"<p style="font-size:10px">One</p><p style="font-size:10px">Two</p>"#,
        );
        assert_eq!(
            FoldedDocument::unfolded(with_marker).document,
            without_marker
        );
        let quoted = html_to_document(
            r#"<blockquote><p>One</p><div id="appendonsend"></div><p>Two</p></blockquote>"#,
        );
        assert_eq!(
            quoted,
            html_to_document("<blockquote><p>One</p><p>Two</p></blockquote>")
        );
    }

    #[test]
    fn appendonsend_respects_forward_headers() {
        for header in [
            r#"<div id="divRplyFwdMsg"><b>From:</b> Ada<br><b>Subject:</b> FW: Plans</div>"#,
            "<div>From: ada@example.test<br>Sent: Monday<br>Subject: FW: Plans</div>",
        ] {
            let doc = folded(&format!(
                r#"<div>FYI.</div><div id="appendonsend"></div><hr>{header}<p>The plan.</p>"#
            ));
            assert!(!doc.has_folds(), "{header}");
            assert!(doc.document.plain_text().ends_with("The plan."));
        }
    }

    #[test]
    fn appendonsend_keeps_a_forward_open_without_a_recognized_header() {
        for header in [
            "",
            "<p>Von: ada@example.test</p><p>Gesendet: Montag</p><p>Betreff: Plans</p>",
            "<p>From:</p><p>ada@example.test</p><p>Subject: Plans</p>",
        ] {
            let source = format!(
                r#"<p>FYI.</p><div id="appendonsend"></div><hr>{header}<p>The forwarded plan.</p>"#
            );
            let doc = fold_history(html_to_document(&source), "FW: Plans");
            assert!(!doc.has_folds(), "{header:?}");
            assert!(doc.document.plain_text().ends_with("The forwarded plan."));
        }
    }

    #[test]
    fn a_from_line_without_the_rest_of_a_header_is_body() {
        let doc = folded("<p>From: the team, with thanks.</p><p>See you.</p>");
        assert!(!doc.has_folds());
    }

    #[test]
    fn a_signature_rule_in_a_paragraph_splits_it() {
        let doc = folded("<p>Thanks,<br>Jon<br>-- <br>Jon Ames<br>Fell<br>fell.test</p>");
        let sections = texts(&doc);
        assert_eq!(
            sections,
            vec![
                (None, "Thanks,\nJon".into()),
                (Some(Fold::Signature), "Jon Ames\nFell\nfell.test".into()),
            ]
        );
    }

    #[test]
    fn a_short_signature_shows_in_place() {
        let doc = folded("<p>Thanks,<br>Jon<br>-- <br>Jon Ames | Fell</p>");
        assert!(!doc.has_folds(), "{:?}", texts(&doc));
        // The delimiter itself is not painted.
        assert_eq!(doc.document.plain_text(), "Thanks,\nJon\nJon Ames | Fell");
    }

    #[test]
    fn two_dashes_without_the_space_are_not_a_signature() {
        for html in [
            "<p>Before</p><div>--</div><p>One</p><p>Two</p><p>Three</p>",
            "<p>Before<br>--<br>One<br>Two<br>Three</p>",
            "<div>Before</div>--<br><div>One</div><div>Two</div><div>Three</div>",
        ] {
            let doc = folded(html);
            assert!(!doc.has_folds(), "{html}: {:?}", texts(&doc));
            assert!(doc.document.plain_text().contains("Three"), "{html}");
        }
        // The RFC 3676 delimiter, in a block of its own or before a `<br>`,
        // and written with a no-break space, starts one.
        for html in [
            "<p>Before</p><div>-- </div><p>One</p><p>Two</p><p>Three</p>",
            "<div>Before</div>-- <br><div>One</div><div>Two</div><div>Three</div>",
            "<p>Before<br>--&nbsp;<br>One<br>Two<br>Three</p>",
        ] {
            let doc = folded(html);
            let sections = texts(&doc);
            assert_eq!(
                sections,
                vec![
                    (None, "Before".into()),
                    (Some(Fold::Signature), "One\nTwo\nThree".into())
                ],
                "{html}"
            );
        }
    }

    #[test]
    fn a_senders_own_header_lines_do_not_fold_the_message() {
        // A template with From/Sent/Subject lines but no address.
        let doc = folded(
            "<p>Use this for the ticket:</p><p>From: Support<br>Sent: daily<br>Subject: Your ticket</p><p>Then attach the log.</p>",
        );
        assert!(!doc.has_folds(), "{:?}", texts(&doc));
        // An address, but nothing quoted under it.
        let doc = folded(
            "<p>Notes from the call.</p><p>From: Ada &lt;ada@example.test&gt;<br>Sent: Monday<br>Subject: Plans</p>",
        );
        assert!(!doc.has_folds(), "{:?}", texts(&doc));
        // The same header over the earlier mail folds it.
        let doc = folded(
            "<p>Agreed.</p><p>From: Ada &lt;ada@example.test&gt;<br>Sent: Monday<br>Subject: Plans</p><p>Earlier</p>",
        );
        assert_eq!(texts(&doc)[1].0, Some(Fold::Quote));
    }

    #[test]
    fn outlooks_reply_div_folds_without_an_address() {
        let doc = folded(
            "<div>Agreed.</div><hr><div id=\"divRplyFwdMsg\"><b>From:</b> Ada Lovelace<br><b>Sent:</b> Monday<br><b>Subject:</b> Plans</div><div>Earlier text</div>",
        );
        let sections = texts(&doc);
        assert_eq!(sections[0], (None, "Agreed.".into()));
        assert_eq!(sections[1].0, Some(Fold::Quote));
        assert!(
            sections[1].1.starts_with("From: Ada Lovelace"),
            "{sections:?}"
        );
        assert!(sections[1].1.ends_with("Earlier text"));
        // Over nothing, it is not history.
        let doc = folded(
            "<div>Agreed.</div><div id=\"divRplyFwdMsg\"><b>From:</b> Ada<br><b>Subject:</b> Plans</div>",
        );
        assert!(!doc.has_folds());
        // The older delimiter folds too.
        let doc = folded("<p>Agreed.</p><p>-----Original Message-----<br>From: Ada<br>Earlier</p>");
        assert_eq!(texts(&doc)[1].0, Some(Fold::Quote));
    }

    #[test]
    fn an_outlook_forward_stays_open() {
        let doc = folded(
            "<div>See below.</div><div id=\"divRplyFwdMsg\"><b>From:</b> Ada<br><b>Sent:</b> Monday<br><b>Subject:</b> FW: Plans</div><div>The plan.</div>",
        );
        assert!(!doc.has_folds(), "{:?}", texts(&doc));
        let doc = folded(
            "<p>See below.</p><p>From: Ada &lt;ada@example.test&gt;<br>Sent: Monday<br>Subject: Fwd: Plans</p><p>The plan.</p>",
        );
        assert!(!doc.has_folds(), "{:?}", texts(&doc));
    }

    #[test]
    fn a_forward_under_a_signature_stays_open() {
        let doc = folded(
            "<p>FYI</p><p>-- <br>Jon Ames<br>Fell<br>fell.test</p><div class=\"gmail_quote\"><div class=\"gmail_attr\">---------- Forwarded message ---------<br>From: Ada</div><p>The plan.</p></div>",
        );
        let sections = texts(&doc);
        assert_eq!(sections[0], (None, "FYI".into()));
        assert_eq!(sections[1].0, Some(Fold::Signature));
        assert_eq!(sections[2].0, None, "{sections:?}");
        assert!(sections[2].1.contains("The plan."));
        // The same written as paragraphs, with no quote container.
        let doc = folded(
            "<p>FYI</p><p>-- <br>Jon Ames<br>Fell<br>fell.test</p><p>---------- Forwarded message ---------<br>From: Ada</p><p>The plan.</p>",
        );
        let sections = texts(&doc);
        assert_eq!(sections.len(), 3, "{sections:?}");
        assert_eq!(sections[2].0, None);
        assert!(sections[2].1.ends_with("The plan."));
    }

    #[test]
    fn quoted_from_lines_name_an_address() {
        assert!(is_quoted_from_line("From: Ada <ada@example.test>"));
        assert!(is_quoted_from_line("From: ada@example.test"));
        assert!(is_quoted_from_line("From: Ada [mailto:ada@example.test]"));
        assert!(!is_quoted_from_line("From: the team"));
        assert!(!is_quoted_from_line("From: @ada on chat"));
        assert!(!is_quoted_from_line("Sent: ada@example.test"));
    }

    #[test]
    fn an_apple_mail_quote_takes_its_attribution_line() {
        let doc = folded(
            "<div>Sounds good.</div><div><br><div>On 5 Jan 2026, at 09:00, Ada wrote:</div><blockquote type=\"cite\"><p>Lunch?</p></blockquote></div>",
        );
        let sections = texts(&doc);
        assert_eq!(sections.len(), 2, "{sections:?}");
        assert_eq!(sections[0], (None, "Sounds good.".into()));
        assert_eq!(sections[1].0, Some(Fold::Quote));
        assert!(sections[1].1.starts_with("On 5 Jan 2026"));
        assert!(sections[1].1.ends_with("Lunch?"));
    }

    #[test]
    fn a_message_that_is_all_quote_stays_open() {
        let doc = folded("<blockquote><p>Only the quote.</p></blockquote>");
        assert!(!doc.has_folds());
        assert_eq!(doc.document.plain_text(), "Only the quote.");
    }

    #[test]
    fn a_forward_stays_open() {
        let doc = folded(
            "<div>FYI</div><div class=\"gmail_quote\"><div class=\"gmail_attr\">---------- Forwarded message ---------<br>From: Ada</div><p>The plan.</p></div>",
        );
        assert!(!doc.has_folds());
        assert!(doc.document.plain_text().contains("The plan."));
    }

    #[test]
    fn an_interleaved_reply_folds_only_the_history_after_the_last_answer() {
        let doc = folded(
            "<blockquote><p>First question?</p></blockquote><p>First answer.</p><blockquote><p>Second?</p></blockquote><p>Second answer.</p><p>-- <br>Jon Ames<br>Fell<br>fell.test</p><blockquote><p>Earlier, unanswered.</p></blockquote>",
        );
        let shape: Vec<_> = doc
            .sections
            .iter()
            .map(|section| (section.fold, section.quoted))
            .collect();
        assert_eq!(
            shape,
            vec![
                (None, true),
                (None, false),
                (None, true),
                (None, false),
                (Some(Fold::SignatureAndQuote), false),
            ]
        );
        // The attribution over an answered quote stays with it, open.
        let doc =
            folded("<p>On Monday, Ada wrote:</p><blockquote><p>Lunch?</p></blockquote><p>Yes.</p>");
        let sections = texts(&doc);
        assert_eq!(sections[0].1, "On Monday, Ada wrote:\nLunch?");
        assert!(doc.sections[0].quoted && doc.sections[0].fold.is_none());
        assert_eq!(sections[1], (None, "Yes.".into()));
        // Fine print under the quote is not an answer: the quote folds.
        let doc = folded(
            "<p>Agreed.</p><blockquote><p>Shall we?</p></blockquote><p style=\"font-size:10px\">Confidential.</p>",
        );
        assert_eq!(doc.sections[1].fold, Some(Fold::Quote), "{:?}", texts(&doc));
    }

    #[test]
    fn a_forward_by_its_subject_stays_open() {
        // Outlook: `FW:` on the outer subject, the original's in the header.
        let html = "<div>See below.</div><div>-- <br>Ruth Allard<br>Facilities<br>example.org</div><hr><div id=\"divRplyFwdMsg\"><b>From:</b> Ada &lt;ada@example.test&gt;<br><b>Sent:</b> Monday<br><b>Subject:</b> Plans</div><div>The plan.</div>";
        for subject in [
            "FW: Plans",
            "fwd: Plans",
            "[team] Fwd: Plans",
            "WG: Plans",
            "TR: Plans",
            "RV: Plans",
        ] {
            let doc = fold_history(html_to_document(html), subject);
            let sections = texts(&doc);
            assert_eq!(sections[0], (None, "See below.".into()), "{subject}");
            assert_eq!(sections[1].0, Some(Fold::Signature), "{subject}");
            assert_eq!(
                sections.last(),
                Some(&(None, "The plan.".into())),
                "{subject}"
            );
            assert_eq!(
                doc.sections[2]
                    .forwarded_from
                    .as_ref()
                    .map(ForwardedFrom::summary)
                    .as_deref(),
                Some("Forwarded from Ada · Monday"),
                "{subject}"
            );
        }
        // The same as a reply folds the earlier mail.
        let doc = fold_history(html_to_document(html), "RE: Plans");
        assert_eq!(
            doc.sections.last().unwrap().fold,
            Some(Fold::SignatureAndQuote)
        );
        // Apple Mail's forward line keeps the quote under it open.
        let doc = folded(
            "<div>FYI</div><div>Begin forwarded message:</div><blockquote type=\"cite\"><div><b>From: </b>Ada</div><p>The plan.</p></blockquote>",
        );
        assert!(!doc.has_folds(), "{:?}", texts(&doc));

        let doc = fold_plain_history(
            "> Should I send this on?\n\nFrom: Ada <ada@example.test>\nSent: Monday\nTo: Jo\nSubject: Plans\n\nThe plan.",
            "FW: Plans",
        );
        assert!(!doc.has_folds(), "{:?}", texts(&doc));
        assert!(
            doc.sections
                .iter()
                .any(|section| section.forwarded_from.is_some())
        );
        assert_eq!(texts(&doc).last(), Some(&(None, "The plan.".into())));
    }

    #[test]
    fn plain_client_attributions_fold_with_their_history() {
        for attribution in [
            "On Tue, Nov 24, 2026 at 2:40 PM Ada <ada@example.test> wrote:",
            "On Nov 24, 2026, at 14:40, Ada wrote:",
            "On Tuesday, November 24, 2026, Ada wrote:",
            "On 24 Nov 2026 at 14:40 Ada <\nada@example.test> wrote:",
            "Le 24 nov. 2026 à 14:40, Ada a écrit :",
            "Am 24.11.2026 um 14:40 schrieb Ada:",
        ] {
            let body = format!("Sounds good.\n{attribution}\n\n> Lunch?");
            let doc = fold_plain_history(&body, "Re: Lunch");
            assert_eq!(
                texts(&doc),
                [
                    (None, "Sounds good.".into()),
                    (Some(Fold::Quote), format!("{attribution}\nLunch?")),
                ],
            );
        }

        let doc = fold_plain_history(
            "Sounds good.\n\n-- \nAda\n\nOn Monday, Jo wrote:\n> Lunch?",
            "Re: Lunch",
        );
        assert_eq!(
            texts(&doc),
            [
                (None, "Sounds good.".into()),
                (None, "Ada".into()),
                (Some(Fold::Quote), "On Monday, Jo wrote:\nLunch?".into()),
            ],
        );
        assert!(doc.sections[1].quiet);

        let doc = fold_plain_history(
            "Thanks for the note.\n\nOn second thought, I wrote:\n\n> the date was wrong",
            "Re: Lunch",
        );
        assert_eq!(
            texts(&doc)[0],
            (
                None,
                "Thanks for the note.\nOn second thought, I wrote:".into()
            )
        );
        assert_eq!(
            texts(&doc)[1],
            (Some(Fold::Quote), "the date was wrong".into())
        );
    }

    #[test]
    fn plain_inline_answers_keep_the_questions_in_place() {
        let doc = fold_plain_history(
            "Two answers.\n\n> Keep the room?\n\nYes.\n\n> Who meets the driver?\n\nI'll meet them.\n\nOn Monday, Ada wrote:\n> Previous message.",
            "Re: Plans",
        );
        assert_eq!(
            doc.sections
                .iter()
                .map(|section| (section.fold, section.quoted))
                .collect::<Vec<_>>(),
            [
                (None, false),
                (None, true),
                (None, false),
                (None, true),
                (None, false),
                (Some(Fold::Quote), false),
            ]
        );
        assert_eq!(texts(&doc)[5].1, "On Monday, Ada wrote:\nPrevious message.");
    }

    #[test]
    fn html_inline_answers_keep_single_line_questions() {
        let doc = folded(
            "<div>&gt; Keep the room?</div><div>Yes.</div><div>&gt; Who meets the driver?</div><div>I'll meet them.</div><div>On Monday, Ada wrote:</div><div>&gt; Earlier mail.</div>",
        );
        assert_eq!(
            doc.sections
                .iter()
                .map(|section| (section.fold, section.quoted))
                .collect::<Vec<_>>(),
            [
                (None, true),
                (None, false),
                (None, true),
                (None, false),
                (Some(Fold::Quote), false)
            ],
        );

        let doc = folded(
            "<div>&gt; Keep the room?</div><div>Yes.</div><div>&gt; Who drives?</div><div>I will.</div><div>&gt; Gate code is 4412</div>",
        );
        assert!(!doc.has_folds());
        assert_eq!(
            texts(&doc).last(),
            Some(&(None, "I will.\n> Gate code is 4412".into()))
        );
    }

    #[test]
    fn html_inline_answers_can_follow_blank_lines() {
        for (blank, leading_blank) in [
            ("<div><br></div>", ""),
            ("<p>&nbsp;</p>", ""),
            ("", "&nbsp;<br>"),
        ] {
            let doc = folded(&format!(
                "<div>&gt; Is Thursday still free?</div>{blank}<p>{leading_blank}Yes.</p>\
                 <div>&gt; Who can unlock the room?</div>{blank}<p>{leading_blank}I'll bring the key.</p>\
                 <p>On Monday, Ada wrote:</p><blockquote>We should book a room.</blockquote>"
            ));
            let questions: Vec<_> = doc
                .sections
                .iter()
                .filter(|section| section.quoted && section.fold.is_none())
                .map(|section| StyledDocument::blocks_text(doc.blocks(section)))
                .collect();
            assert_eq!(
                questions,
                ["Is Thursday still free?", "Who can unlock the room?"],
                "{blank}{leading_blank}: {:?}",
                texts(&doc)
            );
            assert_eq!(doc.sections.last().unwrap().fold, Some(Fold::Quote));
        }
    }

    #[test]
    fn html_trailers_do_not_count_as_inline_answers() {
        for separator in ["<br>", "</p><p>"] {
            for trailer in [
                "Sent from my iPhone",
                "-- <br>Ada<br>Harbor Field Office",
                "This email and any attachments are confidential.<br>Please delete this email if it reached you in error.",
            ] {
                let body = format!(
                    "<p>&gt; Is Thursday still free?{separator}Yes.{separator}&gt; Could we start at nine?{separator}{trailer}</p>"
                );
                let doc = folded(&body);
                let sections = texts(&doc);
                assert!(
                    sections.iter().any(|(fold, text)| {
                        fold.is_none()
                            && text.contains("Is Thursday still free?")
                            && text.contains("Yes.")
                            && text.contains("> Could we start at nine?")
                    }),
                    "{body}: {sections:?}"
                );
            }
        }
    }

    #[test]
    fn html_contact_signature_does_not_count_as_an_inline_answer() {
        let doc = folded(concat!(
            "<p>&gt; Is Thursday still free?</p><p>Yes.</p>",
            "<p>&gt; Could we start at nine?</p>",
            "<p>--<br>Ada Lovelace<br>ada@harbor.test</p>",
            "<p>This email and any attachments are confidential.</p>",
        ));
        assert_eq!(
            texts(&doc),
            [
                (None, "> Is Thursday still free?\nYes.\n> Could we start at nine?".into()),
                (Some(Fold::Signature), "--\nAda Lovelace\nada@harbor.test\nThis email and any attachments are confidential.".into()),
            ]
        );
    }

    #[test]
    fn quotes_and_confidential_prose_in_the_middle_stay_open() {
        let source = "Here are the categories.\n\n> Confidential\n\nThis email is confidential.\n\nI'll send more details tomorrow.";
        let doc = fold_plain_history(source, "Categories");
        assert!(!doc.has_folds());
        assert!(
            doc.document
                .plain_text()
                .contains("This email is confidential.")
        );
        for last in [
            "If you received this message in error, I think the list is wrong; tell me and I'll fix it.",
            "This email is intended solely for the board; please don't forward it yet.",
        ] {
            let doc = fold_plain_history(&format!("Here is the draft.\n\n{last}"), "Draft");
            assert!(!doc.has_folds());
            assert!(doc.document.plain_text().ends_with(last));
        }
        let doc = folded(
            "<p>Thanks, see you then.</p><blockquote>See you Thursday?</blockquote><p style='font-size:10px'>Acme Ltd is registered in England, no. 12345.</p>",
        );
        assert_eq!(doc.sections[1].fold, Some(Fold::Quote));
        assert!(doc.document.plain_text().ends_with("no. 12345."));
    }

    #[test]
    fn plain_paragraphs_keep_indentation_when_history_is_split_off() {
        let authored = "Please run this:\n\n    cargo test\n    cargo fmt";
        let doc = fold_plain_history(
            &format!("{authored}\n\n> Use the old command."),
            "Re: Tests",
        );
        assert!(doc.has_folds());
        assert_eq!(doc.plain_section_text(&doc.sections[0]), authored);
    }

    #[test]
    fn a_forward_in_a_reply_keeps_the_new_body_and_folds_its_history() {
        let doc = fold_plain_history(
            "Forwarding the quote.\n\n---------- Forwarded message ---------\nFrom: Vela Tarn <orders@example.test>\nDate: Nov 24, 2026, 2:40 PM\nSubject: Lunch\nTo: Tessa\n\nLunch for 28 is $840.\n\nOn Monday, Tessa wrote:\n> Could you send a quote?",
            "Re: Offsite",
        );
        assert_eq!(
            doc.sections[1]
                .forwarded_from
                .as_ref()
                .map(ForwardedFrom::summary)
                .as_deref(),
            Some("Forwarded from Vela Tarn · Nov 24, 2026, 2:40 PM")
        );
        let sections = texts(&doc);
        assert!(
            sections[1]
                .1
                .starts_with("---------- Forwarded message ---------")
        );
        assert_eq!(sections[2], (None, "Lunch for 28 is $840.".into()));
        assert_eq!(
            sections[3],
            (
                Some(Fold::Quote),
                "On Monday, Tessa wrote:\nCould you send a quote?".into()
            )
        );
        // The forward, its header and the history under it are set apart.
        let forwarded: Vec<_> = doc
            .sections
            .iter()
            .map(|section| section.forwarded)
            .collect();
        assert_eq!(forwarded, [false, true, true, true]);
    }

    #[test]
    fn wrapped_forward_headers_keep_the_quoted_body_open() {
        let doc = fold_plain_history(
            "Forwarding the quote.\n\n---------- Forwarded message ---------\nFrom: Vela Tarn <\norders@example.test>\nDate: Nov 24, 2026,\n 2:40 PM\nSubject: Lunch quote for\n the offsite\nTo: Tessa\n\n> Lunch for 28 is $840.\n\nOn Monday, Tessa wrote:\n> Could you send a quote?",
            "Re: Offsite",
        );
        let sections = texts(&doc);
        assert_eq!(
            doc.sections[1]
                .forwarded_from
                .as_ref()
                .map(ForwardedFrom::summary)
                .as_deref(),
            Some("Forwarded from Vela Tarn · Nov 24, 2026, 2:40 PM"),
            "{sections:?}"
        );
        assert!(
            sections[1]
                .1
                .contains("Subject: Lunch quote for\n the offsite")
        );
        assert_eq!(sections[2], (None, "Lunch for 28 is $840.".into()));
        assert_eq!(sections[3].0, Some(Fold::Quote));

        let html = folded(concat!(
            "<p>Forwarding the quote.</p><div id='divRplyFwdMsg'>",
            "<b>From:</b> Vela Tarn<br>&lt;orders@example.test&gt;<br>",
            "<b>Sent:</b> Nov 24, 2026,<br>&nbsp;2:40 PM<br>",
            "<b>Subject:</b><br>&nbsp;FW: Lunch quote for the offsite<br><b>To:</b> Tessa</div>",
            "<blockquote>Lunch for 28 is $840.</blockquote>",
            "<p>On Monday, Tessa wrote:</p><blockquote>Could you send a quote?</blockquote>",
        ));
        let sections = texts(&html);
        assert_eq!(
            html.sections[1]
                .forwarded_from
                .as_ref()
                .map(ForwardedFrom::summary)
                .as_deref(),
            Some("Forwarded from Vela Tarn · Nov 24, 2026, 2:40 PM"),
            "{sections:?}"
        );
        assert_eq!(sections[2], (None, "Lunch for 28 is $840.".into()));
        assert_eq!(sections[3].0, Some(Fold::Quote));
    }

    #[test]
    fn a_malformed_forward_header_leaves_the_body_visible() {
        let doc = fold_plain_history(
            "Begin forwarded message:\nFrom: Ada Lovelace\nSent via Harbor's mail relay\nSubject: Lunch\n\n> Lunch is booked.\n\nOn Monday, Jo wrote:\n> What's the plan?",
            "Re: Lunch",
        );
        let sections = texts(&doc);
        assert!(sections[0].1.contains("Sent via Harbor's mail relay"));
        assert!(sections[0].1.ends_with("Lunch is booked."), "{sections:?}");
        assert_eq!(sections[0].0, None);
        assert_eq!(
            sections[1],
            (
                Some(Fold::Quote),
                "On Monday, Jo wrote:\nWhat's the plan?".into()
            )
        );
    }

    #[test]
    fn a_forward_reads_its_date_and_opens_without_its_banner() {
        // 2026-11-24 14:40 and 2026-11-17 as wall-clock seconds.
        let lunch = 1_795_531_200;
        let day = 1_794_873_600;
        let wall = |date: HeaderDate| (date.wall, date.offset);
        for (body, date, when) in [
            (
                "---------- Forwarded message ---------\nFrom: Vela Tarn <orders@example.test>\nDate: Nov 24, 2026, 2:40 PM\nSubject: Lunch\nTo: Tessa\n\nLunch for 28.",
                "Nov 24, 2026, 2:40 PM",
                Some((lunch, None)),
            ),
            (
                "Begin forwarded message:\n\nFrom: Print desk <print@example.test>\nDate: 17 November 2026 at 16:05:12 CET\nSubject: Proofs\nTo: Lena\n\nHello Lena,",
                "17 November 2026 at 16:05:12 CET",
                Some((day + 57_912, Some(3600))),
            ),
            (
                "-----Original Message-----\nFrom: Sven Okafor <sven@example.test>\nSent: Tuesday, November 17, 2026 3:12 PM\nTo: Ruth\nSubject: FW: Chairs\n\nHello Ruth,",
                "Tuesday, November 17, 2026 3:12 PM",
                Some((day + 54_720, None)),
            ),
            (
                "Begin forwarded message:\n\n-----Original Message-----\nFrom: Ada <ada@example.test>\nSent: Monday 9:00 AM\nTo: Jo\nSubject: Plans\n\nThe plan.",
                "Monday 9:00 AM",
                None,
            ),
        ] {
            let doc = fold_plain_history(&format!("FYI\n\n{body}"), "Fwd: Plans");
            let section = doc
                .sections
                .iter()
                .find(|section| section.forwarded_from.is_some())
                .unwrap_or_else(|| panic!("{:?}", texts(&doc)));
            let from = section.forwarded_from.as_ref().unwrap();
            assert_eq!(from.date, date);
            assert_eq!(from.when.map(wall), when, "{date}");
            assert_eq!(
                from.summary_with("Nov 24"),
                format!("Forwarded from {} · Nov 24", from.name)
            );
            // The opened header starts at its fields. The section keeps
            // the banner for the web view's source mapping.
            let header = doc.header_blocks(section);
            let fields = StyledDocument::blocks_text(&doc.document.blocks[header]);
            assert!(fields.starts_with("From:"), "{fields:?}");
            assert!(
                !StyledDocument::blocks_text(doc.blocks(section)).starts_with("From:"),
                "{body}"
            );
        }

        // An HTML forward with its banner and fields in one block.
        let doc = folded(
            r#"<p>FYI</p><div class="gmail_quote"><div>---------- Forwarded message ---------<br>From: Ada &lt;ada@example.test&gt;<br>Date: Tue, Nov 24, 2026 at 2:40 PM<br>Subject: Plans<br>To: Jo</div><p>Thursday works for me.</p></div>"#,
        );
        let section = &doc.sections[1];
        let from = section.forwarded_from.as_ref().unwrap();
        assert_eq!(from.when.map(wall), Some((lunch, None)));
        let fields = StyledDocument::blocks_text(&doc.document.blocks[doc.header_blocks(section)]);
        assert!(fields.starts_with("From: Ada"), "{fields:?}");

        // Other sections open whole.
        assert_eq!(doc.header_blocks(&doc.sections[0]), doc.sections[0].blocks);
    }

    #[test]
    fn gmail_and_apple_forward_wrappers_keep_body_open_and_fold_nested_history() {
        for forward in [
            r#"<div class="gmail_quote"><div>---------- Forwarded message ---------<br>From: Ada &lt;ada@example.test&gt;<br>Date: 5 Jan 2026<br>Subject: Plans<br>To: Jo</div><p>Thursday works for me.</p><div class="gmail_quote"><div>On Monday, Jo wrote:</div><blockquote>Does Thursday work?</blockquote></div></div>"#,
            r#"<p>Begin forwarded message:</p><blockquote type="cite"><p>From: Ada<br>Date: 5 Jan 2026<br>Subject: Plans<br>To: Jo</p><p>Thursday works for me.</p><div>On Monday, Jo wrote:</div><blockquote type="cite">Does Thursday work?</blockquote></blockquote>"#,
        ] {
            let doc = folded(forward);
            let sections = texts(&doc);
            assert_eq!(
                doc.sections[0]
                    .forwarded_from
                    .as_ref()
                    .map(ForwardedFrom::summary)
                    .as_deref(),
                Some("Forwarded from Ada · 5 Jan 2026"),
                "{sections:?}"
            );
            assert_eq!(sections[1], (None, "Thursday works for me.".into()));
            assert_eq!(
                sections[2],
                (
                    Some(Fold::Quote),
                    "On Monday, Jo wrote:\nDoes Thursday work?".into()
                )
            );
        }
    }

    #[test]
    fn outlook_original_message_after_a_forward_line_stays_open() {
        let doc = fold_plain_history(
            "Begin forwarded message:\n\n-----Original Message-----\nFrom: Ada <ada@example.test>\nSent: Monday 9:00 AM\nTo: Jo\nSubject: Plans\n\nThe plan.",
            "Re: Plans",
        );
        assert!(!doc.has_folds());
        assert_eq!(
            doc.sections[0]
                .forwarded_from
                .as_ref()
                .map(ForwardedFrom::summary)
                .as_deref(),
            Some("Forwarded from Ada · Monday 9:00 AM")
        );
        assert_eq!(texts(&doc)[1], (None, "The plan.".into()));

        for recipients in [
            "Jo <jo@example.test>,\n Cy <cy@example.test>",
            "Jo <jo@example.test>,\nCy <cy@example.test>",
            "Jo <jo@example.test>, Cy Example <\ncy@example.test>",
        ] {
            let wrapped = fold_plain_history(
                &format!(
                    "Begin forwarded message:\nFrom: Ada\nDate: Monday\nSubject: Plans\nTo: {recipients}\n\nThe plan."
                ),
                "Re: Plans",
            );
            assert!(wrapped.sections[0].forwarded_from.is_some());
            assert!(
                wrapped
                    .plain_section_text(&wrapped.sections[0])
                    .contains("cy@example.test")
            );
            assert_eq!(texts(&wrapped)[1], (None, "The plan.".into()));
        }
    }

    #[test]
    fn an_incomplete_forward_keeps_its_header_and_body_open() {
        let doc = fold_plain_history(
            "---------- Forwarded message ---------\nFrom: Ada\n\n> The plan.",
            "Re: Plans",
        );
        assert!(!doc.has_folds());
        assert!(
            doc.sections
                .iter()
                .all(|section| section.forwarded_from.is_none())
        );
        assert!(doc.document.plain_text().contains("From: Ada\nThe plan."));
    }

    #[test]
    fn an_old_forward_inside_reply_history_stays_folded() {
        let plain = fold_plain_history(
            "The new price is $840.\n\n> ---------- Forwarded message ---------\n> From: Ada\n> Date: 5 Jan 2026\n> Subject: Plans\n>\n> The old price was $890.",
            "Re: Quote",
        );
        let html = folded(
            "<p>The new price is $840.</p><p>On Monday, Jo wrote:</p><blockquote><p>Begin forwarded message:</p><p>From: Ada<br>Date: 5 Jan 2026<br>Subject: Plans</p><p>The old price was $890.</p></blockquote>",
        );
        for doc in [plain, html] {
            assert_eq!(doc.sections.len(), 2, "{:?}", texts(&doc));
            assert_eq!(doc.sections[1].fold, Some(Fold::Quote));
            assert!(texts(&doc)[1].1.ends_with("The old price was $890."));
        }
    }

    /// A Gmail reply that quotes the chain, then forwards the message the
    /// quote asked for.
    const GMAIL_REPLY_THEN_FORWARD: &str = "Here's the caterer's quote. It fits the budget.\n\nOn Mon, Nov 23, 2026 at 9:10 AM Ada <ada@harbor.test> wrote:\n> Could you send the caterer's quote before Friday?\n> Ruben needs it for the budget.\n>\n> Ada\n\n---------- Forwarded message ---------\nFrom: Vela Tarn <orders@juniper-ladle.example>\nDate: Nov 24, 2026, 2:40 PM\nSubject: Lunch for March 18\nTo: Tessa <tessa@harbor.test>\n\nHi Tessa,\n\nLunch for 28 is $840 including delivery.\n\nVela";

    fn forward_shape(doc: &FoldedDocument) -> Vec<(Option<Fold>, bool, bool, bool)> {
        doc.sections
            .iter()
            .map(|section| {
                (
                    section.fold,
                    section.quoted,
                    section.forwarded_from.is_some(),
                    section.forwarded,
                )
            })
            .collect()
    }

    #[test]
    fn history_above_a_new_forward_folds_and_the_forward_stays_open() {
        let plain = fold_plain_history(GMAIL_REPLY_THEN_FORWARD, "Re: Q1 offsite");
        let html = folded(concat!(
            r#"<div dir="ltr">Here's the caterer's quote. It fits the budget.</div><br>"#,
            r#"<div class="gmail_quote gmail_quote_container"><div dir="ltr" class="gmail_attr">On Mon, Nov 23, 2026 at 9:10 AM Ada &lt;ada@harbor.test&gt; wrote:<br></div>"#,
            r#"<blockquote class="gmail_quote"><div>Could you send the caterer's quote before Friday?</div><div>Ruben needs it for the budget.</div></blockquote></div>"#,
            r#"<div class="gmail_quote"><div dir="ltr" class="gmail_attr">---------- Forwarded message ---------<br>From: <strong>Vela Tarn</strong> &lt;orders@juniper-ladle.example&gt;<br>Date: Nov 24, 2026, 2:40 PM<br>Subject: Lunch for March 18<br>To: Tessa &lt;tessa@harbor.test&gt;<br></div><br>"#,
            r#"<div dir="ltr"><div>Hi Tessa,</div><div><br></div><div>Lunch for 28 is $840 including delivery.</div><div><br></div><div>Vela</div></div></div>"#,
        ));
        for doc in [plain, html] {
            let sections = texts(&doc);
            assert_eq!(
                forward_shape(&doc),
                [
                    (None, false, false, false),
                    (Some(Fold::Quote), false, false, false),
                    (None, false, true, true),
                    (None, false, false, true),
                ],
                "{sections:?}"
            );
            assert_eq!(
                sections[0].1,
                "Here's the caterer's quote. It fits the budget."
            );
            assert!(
                sections[1].1.starts_with("On Mon, Nov 23, 2026")
                    && sections[1].1.contains("Ruben needs it for the budget."),
                "{sections:?}"
            );
            assert_eq!(
                doc.sections[2]
                    .forwarded_from
                    .as_ref()
                    .map(ForwardedFrom::summary)
                    .as_deref(),
                Some("Forwarded from Vela Tarn · Nov 24, 2026, 2:40 PM")
            );
            assert!(sections[3].1.starts_with("Hi Tessa,"));
            assert!(sections[3].1.ends_with("Vela"));
        }
    }

    #[test]
    fn history_above_an_outlook_forward_folds() {
        // Outlook starts the forward with its own header block, `FW:` in
        // the subject, under the quoted question.
        let plain = fold_plain_history(
            "Here's the caterer's quote.\n\nOn Monday, Ada wrote:\n> Could you send the caterer's quote?\n\nFrom: Vela Tarn <orders@juniper-ladle.example>\nSent: Tuesday, November 24, 2026 2:40 PM\nTo: Tessa <tessa@harbor.test>\nSubject: FW: Lunch for March 18\n\nLunch for 28 is $840.",
            "Re: Q1 offsite",
        );
        let html = folded(concat!(
            "<div>Here's the caterer's quote.</div><div>On Monday, Ada wrote:</div>",
            "<blockquote><p>Could you send the caterer's quote?</p></blockquote>",
            "<hr><div id=\"divRplyFwdMsg\"><b>From:</b> Vela Tarn &lt;orders@juniper-ladle.example&gt;<br>",
            "<b>Sent:</b> Tuesday, November 24, 2026 2:40 PM<br><b>To:</b> Tessa<br>",
            "<b>Subject:</b> FW: Lunch for March 18</div><div>Lunch for 28 is $840.</div>",
        ));
        for doc in [plain, html] {
            let sections = texts(&doc);
            assert_eq!(doc.sections[1].fold, Some(Fold::Quote), "{sections:?}");
            assert!(
                sections[1]
                    .1
                    .contains("Could you send the caterer's quote?")
            );
            assert_eq!(
                doc.sections
                    .iter()
                    .find_map(|section| section.forwarded_from.as_ref().map(ForwardedFrom::summary))
                    .as_deref(),
                Some("Forwarded from Vela Tarn · Tuesday, November 24, 2026 2:40 PM"),
                "{sections:?}"
            );
            let last = doc.sections.last().unwrap();
            assert_eq!((last.fold, last.forwarded), (None, true));
            assert_eq!(texts(&doc).last().unwrap().1, "Lunch for 28 is $840.");
        }
    }

    #[test]
    fn answered_history_above_a_forward_stays_open() {
        // The sender answers the quote, then forwards: the quote stays.
        let doc = fold_plain_history(
            "On Monday, Ada wrote:\n> Could you send the caterer's quote?\n\nHere it is.\n\n---------- Forwarded message ---------\nFrom: Vela Tarn <orders@juniper-ladle.example>\nDate: Nov 24, 2026, 2:40 PM\nSubject: Lunch\n\nLunch for 28 is $840.",
            "Re: Q1 offsite",
        );
        assert_eq!(
            forward_shape(&doc),
            [
                (None, true, false, false),
                (None, false, false, false),
                (None, false, true, true),
                (None, false, false, true),
            ],
            "{:?}",
            texts(&doc)
        );
        // An inline reply above a forward keeps every answered quote, and
        // the unanswered one under the last answer folds.
        let doc = fold_plain_history(
            "> Venue?\nBracken Quay.\n\n> Lunch?\nQuote below.\n\n> Anything else?\n\nBegin forwarded message:\n\nFrom: Vela Tarn <orders@juniper-ladle.example>\nDate: Nov 24, 2026, 2:40 PM\nSubject: Lunch\n\nLunch for 28 is $840.",
            "Re: Q1 offsite",
        );
        let shape: Vec<_> = forward_shape(&doc)
            .into_iter()
            .map(|(fold, quoted, ..)| (fold, quoted))
            .collect();
        assert_eq!(
            shape[..5],
            [
                (None, true),
                (None, false),
                (None, true),
                (None, false),
                (Some(Fold::Quote), false),
            ],
            "{:?}",
            texts(&doc)
        );
        assert!(doc.sections[5].forwarded_from.is_some());
        // History that contains a forward is still all history: in an
        // Outlook reply, nothing marks where the earlier mail ends.
        let doc = fold_plain_history(
            "The cap is $4,800.\n\nFrom: Tessa <tessa@harbor.test>\nSent: Monday, November 30, 2026 9:00 AM\nTo: Ruben <ruben@harbor.test>\nSubject: Re: Q1 offsite\n\nForwarding the lunch quote below.\n\n---------- Forwarded message ---------\nFrom: Vela Tarn <orders@juniper-ladle.example>\nDate: Nov 24, 2026, 2:40 PM\nSubject: Lunch\n\nLunch for 28 is $840.",
            "Re: Q1 offsite",
        );
        assert_eq!(
            forward_shape(&doc),
            [
                (None, false, false, false),
                (Some(Fold::Quote), false, false, false)
            ],
            "{:?}",
            texts(&doc)
        );
    }

    #[test]
    fn mobile_footers_stay_quiet_alone_and_join_a_signature() {
        for footer in [
            "Sent from my iPhone",
            "Get Outlook for iOS",
            "Get Outlook for Android",
            "Sent from my Galaxy",
            "Sent from Mail for Windows",
        ] {
            let body = format!("East gate.\n\n{footer}\n\nOn Tuesday, Ada wrote:\n> West gate?");
            let doc = fold_plain_history(&body, "Re: Pickup");
            assert_eq!(texts(&doc)[1], (None, footer.into()));
            assert!(doc.sections[1].quiet);
            assert_eq!(doc.sections[2].fold, Some(Fold::Quote));

            let body = format!("East gate.\n\n-- \nJo\n\n{footer}");
            let doc = fold_plain_history(&body, "Re: Pickup");
            assert_eq!(
                texts(&doc)[1],
                (Some(Fold::Signature), format!("Jo\n{footer}"))
            );

            let body =
                format!("Please remove this from the template:\n\n{footer}\n\nThe logo can stay.");
            let doc = fold_plain_history(&body, "Re: Template");
            assert_eq!(doc.sections.len(), 1);
        }
    }

    #[test]
    fn a_corporate_disclaimer_joins_the_signature_before_an_outlook_chain() {
        let footer = "This email and any attachments are confidential.\nThey are intended solely for the named recipients.\nIf you received this message in error, please notify the sender.";
        let chain = "From: Ada <ada@example.test>\nSent: Monday\nTo: Jo\nSubject: Re: Plans\n\nEarlier mail.\n\nFrom: Jo <jo@example.test>\nSent: Sunday\nTo: Ada\nSubject: Plans\n\nOriginal mail.";
        let body = format!("The room is booked.\n\n-- \nJo\n\n{footer}\n\n{chain}");
        let doc = fold_plain_history(&body, "Re: Plans");
        assert_eq!(
            texts(&doc),
            [
                (None, "The room is booked.".into()),
                (Some(Fold::Signature), format!("Jo\n{footer}")),
                (Some(Fold::Quote), chain.replace("\n\n", "\n")),
            ],
        );
        let doc = folded(
            "<p>The room is booked.</p><p>This email contains confidential and privileged information.<br>If you received this message in error, please notify the sender.</p><p>Please consider the environment before printing.</p>",
        );
        assert_eq!(doc.sections[1].fold, Some(Fold::Signature));
        assert_eq!(doc.sections.len(), 2);
    }

    #[test]
    fn a_bare_signature_delimiter_needs_contact_details_and_a_disclaimer() {
        let text = "The room is booked.\n\n--\nJo Trent\nBookings Coordinator\nhttps://example.test\n\nThis email and any attachments are confidential.";
        let doc = fold_plain_history(text, "Plans");
        let sections = texts(&doc);
        assert_eq!(sections.len(), 2, "{sections:?}");
        assert_eq!(sections[0], (None, "The room is booked.".into()));
        assert_eq!(sections[1].0, Some(Fold::Signature));
        assert!(sections[1].1.contains("Jo Trent"));
        assert!(sections[1].1.ends_with("attachments are confidential."));
        let no_disclaimer = text.split_once("\n\nThis email").unwrap().0;
        assert!(!fold_plain_history(no_disclaimer, "Plans").has_folds());
    }

    #[test]
    fn sections_cover_every_block_in_order() {
        for fixture in crate::fixtures() {
            let doc = fold_history(
                html_to_document(&fixture.html),
                fixture.headers.get("Subject").unwrap_or_default(),
            );
            let mut next = 0;
            for section in &doc.sections {
                assert_eq!(section.blocks.start, next, "{}", fixture.name);
                assert!(section.blocks.end > section.blocks.start);
                next = section.blocks.end;
            }
            assert_eq!(next, doc.document.blocks.len(), "{}", fixture.name);
        }
    }
}
