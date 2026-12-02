//! Plain markdown is the text the user edits. The same block model is what the
//! native HTML renderer paints, so a draft and a received message share a path.

use std::ops::Range;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyledDoc {
    pub blocks: Vec<Block>,
}

impl StyledDoc {
    pub(super) fn verbatim_blocks(&self) -> impl Iterator<Item = ((usize, usize), &str)> {
        self.blocks.iter().filter_map(|block| match &block.body {
            BlockBody::Verbatim { text } => Some((block.source?, text.as_str())),
            _ => None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    /// Byte range in the markdown source. Absent for HTML input.
    pub source: Option<(usize, usize)>,
    pub body: BlockBody,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockBody {
    Heading {
        level: u8,
        inlines: Vec<Inline>,
    },
    Paragraph {
        inlines: Vec<Inline>,
        /// Source rows that begin after a rendered hard break, relative to
        /// the start of the paragraph. Absent for paragraphs parsed from HTML.
        break_rows: Vec<usize>,
    },
    List {
        ordered: bool,
        /// The first item's number, for an ordered list that does not
        /// start at 1.
        start: u64,
        items: Vec<Vec<Inline>>,
    },
    Quote {
        blocks: Vec<Block>,
    },
    Code {
        text: String,
    },
    Verbatim {
        text: String,
    },
    Image {
        alt: String,
        src: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inline {
    Text(String),
    LineBreak,
    Em(Vec<Inline>),
    Strong(Vec<Inline>),
    Code(String),
    Link { text: String, href: String },
    Image { alt: String, src: String },
}

impl Inline {
    pub fn has_line_break(&self) -> bool {
        match self {
            Self::LineBreak => true,
            Self::Em(inner) | Self::Strong(inner) => inner.iter().any(Self::has_line_break),
            Self::Link { text, .. } => text.contains('\n'),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StyleKind {
    Plain,
    Marker,
    Strong,
    Em,
    Code,
    LinkText,
    LinkUrl,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyleSpan {
    pub start: usize,
    pub end: usize,
    pub kind: StyleKind,
}

struct SrcLine<'a> {
    text: &'a str,
    start: usize,
    end: usize,
}

/// Write the native HTML document in the editor's Markdown dialect.
pub(crate) fn document_to_markdown(blocks: &[fell_render::Block]) -> String {
    markdown_blocks_from_html(blocks, false)
}

/// Recover hard breaks when opening a draft whose only body is HTML.
pub(crate) fn html_draft_to_markdown(blocks: &[fell_render::Block]) -> String {
    markdown_blocks_from_html(blocks, true)
}

fn markdown_blocks_from_html(blocks: &[fell_render::Block], keep_breaks: bool) -> String {
    use fell_render::{Block, StyledDocument};
    blocks
        .iter()
        .filter_map(|block| {
            let text = match block {
                Block::Heading { level, inlines } => {
                    format!(
                        "{} {}",
                        "#".repeat((*level).into()),
                        markdown_inlines(inlines, false)
                    )
                }
                Block::Paragraph { inlines } => {
                    let mut text = markdown_inlines(inlines, keep_breaks);
                    if keep_breaks {
                        let end = text
                            .trim_end_matches([' ', '\t'])
                            .trim_end_matches("\\\n")
                            .len();
                        text.truncate(end);
                    }
                    text
                }
                Block::List {
                    ordered,
                    start,
                    style,
                    items,
                } => items
                    .iter()
                    .enumerate()
                    .map(|(index, item)| {
                        let prefix = if *ordered {
                            format!("{} ", style.label(start.saturating_add(index as u64)))
                        } else {
                            "- ".into()
                        };
                        let body = markdown_blocks_from_html(&item.blocks, false);
                        format!(
                            "{prefix}{}",
                            body.split_whitespace().collect::<Vec<_>>().join(" ")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                Block::Quote { blocks } => markdown_blocks_from_html(blocks, keep_breaks)
                    .split('\n')
                    .map(|line| format!("> {line}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
                Block::Code { text, .. } => {
                    // The draft keeps LF line ends, so check the lines it
                    // will have.
                    let text = text.replace("\r\n", "\n").replace('\r', "\n");
                    let text = text.trim_end_matches('\n');
                    // A line starting with a fence would close a plain one.
                    if text.split('\n').any(|line| line.starts_with("```")) {
                        verbatim_markdown(text).trim_end_matches('\n').to_string()
                    } else {
                        format!("```\n{text}\n```")
                    }
                }
                Block::Image { source, alt } => markdown_image(source, alt),
                Block::Small { blocks } | Block::ReplyHeader { blocks } => {
                    markdown_blocks_from_html(blocks, keep_breaks)
                }
                Block::Table { .. } => StyledDocument::blocks_text(std::slice::from_ref(block))
                    .split('\n')
                    .map(escape_markdown)
                    .collect::<Vec<_>>()
                    .join("\n"),
                Block::ThematicBreak => return None,
            };
            (!text.trim().is_empty()).then_some(text)
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn markdown_inlines(inlines: &[fell_render::Inline], keep_breaks: bool) -> String {
    use fell_render::{Inline, StyledDocument};
    let mut text = String::new();
    for inline in inlines {
        match inline {
            Inline::Text(value) => text.push_str(&escape_markdown(value)),
            Inline::Emphasis(children) => {
                let value = markdown_inlines(children, keep_breaks);
                let marker = if value.contains('*') { "_" } else { "*" };
                text.push_str(&format!("{marker}{value}{marker}"));
            }
            Inline::Strong(children) => {
                let value = markdown_inlines(children, keep_breaks);
                let marker = if value.starts_with('*') || value.ends_with('*') {
                    "__"
                } else {
                    "**"
                };
                text.push_str(&format!("{marker}{value}{marker}"));
            }
            Inline::Strike(children) => text.push_str(&markdown_inlines(children, keep_breaks)),
            Inline::Code(value) if !value.contains('`') => text.push_str(&format!("`{value}`")),
            Inline::Code(value) => text.push_str(&escape_markdown(value)),
            Inline::Link { href, children } => {
                escape_trailing_bang(&mut text);
                let label = StyledDocument::blocks_text(&[fell_render::Block::Paragraph {
                    inlines: children.clone(),
                }]);
                let label = if keep_breaks {
                    label.replace('\n', "\\\n")
                } else {
                    label
                };
                text.push_str(&format!(
                    "[{}]({})",
                    label.replace("](", "] ("),
                    markdown_url(href)
                ));
            }
            Inline::Image { alt, source } => {
                escape_trailing_bang(&mut text);
                text.push_str(&markdown_image(source, alt));
            }
            Inline::LineBreak => text.push_str(if keep_breaks { "\\\n" } else { " " }),
        }
    }
    text
}

pub(super) const VERBATIM_INFO: &str = "fell-plain-text";

/// Keep literal text editable in a Markdown draft. A matching fence line
/// ends the block, and the newline before that line belongs to the fence.
pub fn verbatim_markdown(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let used: std::collections::HashSet<usize> = text
        .split('\n')
        .filter(|line| line.len() >= 3 && line.bytes().all(|byte| byte == b'`'))
        .map(str::len)
        .collect();
    let length = (3..).find(|length| !used.contains(length)).unwrap();
    let fence = "`".repeat(length);
    format!("{fence}{VERBATIM_INFO}\n{text}\n{fence}\n")
}

fn escape_markdown(text: &str) -> String {
    let mut escaped = String::new();
    for (index, ch) in text.char_indices() {
        if matches!(ch, '\\' | '*' | '_' | '`' | '[' | ']')
            || (text[..index].chars().all(char::is_whitespace)
                && matches!(ch, '#' | '>' | '-' | '+'))
            || (ch == '.'
                && text[..index].chars().any(|ch| ch.is_ascii_digit())
                && text[..index]
                    .chars()
                    .all(|ch| ch.is_ascii_digit() || ch.is_whitespace()))
        {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

fn markdown_escape(ch: char) -> bool {
    matches!(
        ch,
        '\\' | '*' | '_' | '`' | '[' | ']' | '#' | '>' | '-' | '+' | '.' | '!'
    )
}

/// Text ending in `!` before a link would read as an image reference.
fn escape_trailing_bang(text: &mut String) {
    if text.ends_with('!') {
        text.insert(text.len() - 1, '\\');
    }
}

fn markdown_url(url: &str) -> String {
    url.replace(' ', "%20")
        .replace('(', "%28")
        .replace(')', "%29")
}

fn markdown_image(source: &fell_render::ImageSource, alt: &str) -> String {
    use fell_render::ImageSource;
    let src = match source {
        ImageSource::Cid(cid) => format!("cid:{cid}"),
        ImageSource::Remote { url, .. } => markdown_url(url),
        ImageSource::Data { .. } => return escape_markdown(alt),
    };
    format!("![{}]({src})", alt.replace("](", "] ("))
}

/// The editor recognizes backslash escapes before looking for inline closers.
fn unescaped_find(text: &str, marker: &str) -> Option<usize> {
    let mut escaped = false;
    for (at, ch) in text.char_indices() {
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if text[at..].starts_with(marker) {
            return Some(at);
        }
    }
    None
}

pub fn markdown_to_doc(source: &str) -> StyledDoc {
    StyledDoc {
        blocks: markdown_blocks(source, &[], None),
    }
}

pub(crate) fn inline_image_paths(source: &str) -> Vec<String> {
    let mut paths = Vec::new();
    scan_images(source, false, |path, _| {
        if is_local_image(path) {
            paths.push(path.to_owned());
        }
    });
    paths
}

/// Image destinations with exact byte ranges in the editable draft body.
pub(crate) fn inline_image_destinations(source: &str) -> Vec<(Range<usize>, String)> {
    let mut destinations = Vec::new();
    scan_images(source, true, |path, range| {
        if is_local_image(path) || path.starts_with("cid:") {
            destinations.push((range, path.to_owned()));
        }
    });
    destinations
}

struct ImageScan<'a> {
    track_source: bool,
    visit: &'a mut dyn FnMut(&str, Range<usize>),
}

fn scan_images(source: &str, track_source: bool, mut visit: impl FnMut(&str, Range<usize>)) {
    if source.contains("![") {
        markdown_blocks(
            source,
            &[],
            Some(&mut ImageScan {
                track_source,
                visit: &mut visit,
            }),
        );
    }
}

/// Offsets of line starts in transformed text and their original byte offsets.
/// Empty for source already in its original form or when only paths are needed.
type SourceMap = [(usize, usize)];

fn source_offset(map: &SourceMap, offset: usize) -> usize {
    let i = map.partition_point(|&(start, _)| start <= offset);
    if i == 0 {
        offset
    } else {
        let (start, source) = map[i - 1];
        source + offset - start
    }
}

fn parse_block_inlines(
    text: &str,
    start: usize,
    map: &SourceMap,
    images: Option<&mut ImageScan<'_>>,
) -> (Vec<Inline>, Vec<usize>) {
    let mut breaks = Vec::new();
    let inlines = match images {
        None => parse_inlines(text, start, &mut |_, _| {}, &mut breaks),
        Some(images) => parse_inlines(
            text,
            start,
            &mut |path, range| {
                let range = source_offset(map, range.start)..source_offset(map, range.end);
                (images.visit)(path, range);
            },
            &mut breaks,
        ),
    };
    (inlines, breaks)
}

/// Image collection runs during paint. Share the block boundaries and inline
/// parser, but skip inline parsing for blocks without an image opener.
fn markdown_blocks(
    source: &str,
    map: &SourceMap,
    mut images: Option<&mut ImageScan<'_>>,
) -> Vec<Block> {
    let images_only = images.is_some();
    let lines = split_lines(source);
    let mut blocks = Vec::new();
    let mut index = 0;
    let mut signature = false;
    while index < lines.len() {
        let line = &lines[index];
        if line.text.trim().is_empty() {
            index += 1;
            continue;
        }
        if line.text.starts_with("```") {
            let (block, next) =
                take_verbatim(source, &lines, index).unwrap_or_else(|| take_fence(&lines, index));
            if !images_only {
                blocks.push(block);
            }
            index = next;
            continue;
        }
        if is_heading(line.text) {
            if images_only && !line.text.contains("![") {
                index += 1;
                continue;
            }
            let level = heading_level(line.text);
            let content = line.text[level as usize..].trim_start();
            let marker = line.text.len() - content.len();
            let (inlines, _) =
                parse_block_inlines(content, line.start + marker, map, images.as_deref_mut());
            if !images_only {
                blocks.push(Block {
                    source: Some((line.start, line.end)),
                    body: BlockBody::Heading { level, inlines },
                });
            }
            index += 1;
            continue;
        }
        if line.text.starts_with('>') {
            let (block, next) = take_quote(source, &lines, index, map, images.as_deref_mut());
            blocks.extend(block);
            index = next;
            continue;
        }
        if list_marker(line.text).is_some() {
            let (block, next) = take_list(&lines, index, map, images.as_deref_mut());
            if !images_only {
                blocks.push(block);
            }
            index = next;
            continue;
        }
        // A mail signature starts at the delimiter and keeps its address,
        // role and other short lines distinct in styled compose and HTML.
        signature |= line.text == "-- ";
        let next = if signature {
            index + 1
        } else {
            paragraph_end(&lines, index)
        };
        let end = lines[next - 1].end;
        if images_only && !source[line.start..end].contains("![") {
            index = next;
            continue;
        }
        let track_source = images.as_ref().is_some_and(|scan| scan.track_source);
        let mut break_candidates = Vec::new();
        let (text, paragraph_map) = join_paragraph(
            &lines[index..next],
            map,
            track_source,
            &mut break_candidates,
        );
        let trimmed = text.trim_start();
        let (inlines, breaks) = parse_block_inlines(
            trimmed.trim_end(),
            text.len() - trimmed.len(),
            &paragraph_map,
            images.as_deref_mut(),
        );
        if images_only {
            index = next;
            continue;
        }
        if let [Inline::Image { alt, src }] = inlines.as_slice() {
            blocks.push(Block {
                source: Some((lines[index].start, end)),
                body: BlockBody::Image {
                    alt: alt.clone(),
                    src: src.clone(),
                },
            });
        } else {
            let mut break_candidates = break_candidates.into_iter();
            let break_rows = breaks
                .into_iter()
                .map(|at| {
                    let (_, row) = break_candidates
                        .find(|&(offset, _)| offset == at)
                        .expect("parsed newline came from a source hard break");
                    row
                })
                .collect();
            blocks.push(Block {
                source: Some((lines[index].start, end)),
                body: BlockBody::Paragraph {
                    inlines,
                    break_rows,
                },
            });
        }
        index = next;
    }
    blocks
}

pub fn html_to_doc(html: &str) -> StyledDoc {
    let cleaned = strip_block(html, "script");
    let cleaned = strip_block(&cleaned, "style");
    let mut blocks = Vec::new();
    let mut paragraph: Vec<Inline> = Vec::new();
    let bytes = cleaned.as_bytes();
    let mut index = 0;
    let mut list: Option<(bool, Vec<Vec<Inline>>)> = None;
    // Open blockquotes, innermost last. A closed one becomes a block of
    // the one around it, or of the document.
    let mut quotes: Vec<Vec<Block>> = Vec::new();
    let flush_paragraph = |paragraph: &mut Vec<Inline>, blocks: &mut Vec<Block>| {
        if paragraph.is_empty() {
            return;
        }
        let inlines = std::mem::take(paragraph);
        blocks.push(Block {
            source: None,
            body: BlockBody::Paragraph {
                inlines,
                break_rows: Vec::new(),
            },
        });
    };
    while index < bytes.len() {
        if bytes[index] != b'<' {
            let start = index;
            while index < bytes.len() && bytes[index] != b'<' {
                index += 1;
            }
            let text = decode_entities(&cleaned[start..index]);
            if text.chars().any(|ch| !ch.is_whitespace()) || !paragraph.is_empty() {
                push_text(&mut paragraph, &text);
            }
            continue;
        }
        let close = cleaned[index..].find('>').map(|at| index + at);
        let Some(close) = close else {
            push_text(&mut paragraph, &cleaned[index..]);
            break;
        };
        let tag = &cleaned[index + 1..close];
        index = close + 1;
        let (name, closing) = tag_name(tag);
        let name = name.to_ascii_lowercase();
        match name.as_str() {
            "br" => push_text(&mut paragraph, "\n"),
            "p" | "div" if closing => {
                flush_paragraph(&mut paragraph, quotes.last_mut().unwrap_or(&mut blocks))
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" if !closing => {
                flush_paragraph(&mut paragraph, &mut blocks);
                let level = name.as_bytes()[1] - b'0';
                let (inner, next) = take_until(&cleaned, index, &name);
                blocks.push(Block {
                    source: None,
                    body: BlockBody::Heading {
                        level,
                        inlines: vec![Inline::Text(decode_entities(inner))],
                    },
                });
                index = next;
            }
            "ul" | "ol" if !closing => {
                flush_paragraph(&mut paragraph, &mut blocks);
                list = Some((name == "ol", Vec::new()));
            }
            "ul" | "ol" if closing => {
                if let Some((ordered, items)) = list.take() {
                    blocks.push(Block {
                        source: None,
                        body: BlockBody::List {
                            ordered,
                            start: 1,
                            items,
                        },
                    });
                }
            }
            "li" if !closing => {
                let (inner, next) = take_until(&cleaned, index, "li");
                if let Some((_, items)) = list.as_mut() {
                    items.push(vec![Inline::Text(decode_entities(inner.trim()))]);
                } else {
                    push_text(&mut paragraph, &decode_entities(inner.trim()));
                }
                index = next;
            }
            "blockquote" if !closing => {
                flush_paragraph(&mut paragraph, quotes.last_mut().unwrap_or(&mut blocks));
                quotes.push(Vec::new());
            }
            "blockquote" if closing => {
                if let Some(mut inner) = quotes.pop() {
                    flush_paragraph(&mut paragraph, &mut inner);
                    quotes.last_mut().unwrap_or(&mut blocks).push(Block {
                        source: None,
                        body: BlockBody::Quote { blocks: inner },
                    });
                }
            }
            "pre" if !closing => {
                let blocks = quotes.last_mut().unwrap_or(&mut blocks);
                flush_paragraph(&mut paragraph, blocks);
                let (inner, next) = take_until(&cleaned, index, "pre");
                let text = decode_entities(&strip_tags(inner));
                blocks.push(Block {
                    source: None,
                    body: BlockBody::Code { text },
                });
                index = next;
            }
            "a" if !closing => {
                let href = attr(tag, "href").unwrap_or_default();
                let (inner, next) = take_until(&cleaned, index, "a");
                paragraph.push(Inline::Link {
                    text: decode_entities(&strip_tags(inner)).replace('\n', " "),
                    href,
                });
                index = next;
            }
            "strong" | "b" if !closing => {
                let (inner, next) = take_until(&cleaned, index, &name);
                paragraph.push(Inline::Strong(vec![Inline::Text(decode_entities(
                    &strip_tags(inner),
                ))]));
                index = next;
            }
            "em" | "i" if !closing => {
                let (inner, next) = take_until(&cleaned, index, &name);
                paragraph.push(Inline::Em(vec![Inline::Text(decode_entities(
                    &strip_tags(inner),
                ))]));
                index = next;
            }
            "code" if !closing => {
                let (inner, next) = take_until(&cleaned, index, "code");
                paragraph.push(Inline::Code(decode_entities(inner)));
                index = next;
            }
            "img" => {
                let alt = attr(tag, "alt").unwrap_or_default();
                let src = attr(tag, "src").unwrap_or_default();
                if paragraph.is_empty() || !quotes.is_empty() || list.is_some() {
                    quotes.last_mut().unwrap_or(&mut blocks).push(Block {
                        source: None,
                        body: BlockBody::Image { alt, src },
                    });
                } else {
                    paragraph.push(Inline::Image { alt, src });
                }
            }
            _ => {}
        }
    }
    // Quotes left open at the end close here, innermost first.
    while let Some(mut inner) = quotes.pop() {
        flush_paragraph(&mut paragraph, &mut inner);
        quotes.last_mut().unwrap_or(&mut blocks).push(Block {
            source: None,
            body: BlockBody::Quote { blocks: inner },
        });
    }
    flush_paragraph(&mut paragraph, &mut blocks);
    StyledDoc { blocks }
}

pub fn doc_to_html(doc: &StyledDoc) -> String {
    render_html(doc, &MAIL_STYLE)
}

pub(super) fn draft_to_html(doc: &StyledDoc) -> String {
    render_html(doc, &DRAFT_STYLE)
}

const QUOTE_LAYOUT: &str = "margin:0.6em 0;padding-left:0.8em;border-left:3px solid";

struct HtmlStyle {
    body_color: &'static str,
    link: &'static str,
    quote_border: &'static str,
    quote_color: &'static str,
    code_background: &'static str,
    table_border: &'static str,
    image_placeholder: &'static str,
}

const MAIL_STYLE: HtmlStyle = HtmlStyle {
    body_color: ";color:#222",
    link: "color:#1a56db",
    quote_border: "#ccc",
    quote_color: ";color:#444",
    code_background: "background:#f6f6f6;",
    table_border: "#ddd",
    image_placeholder: "color:#666",
};

// A draft can become a fragment inside another client's light or dark editor.
// Inherit its foreground and leave code on the editor's background.
const DRAFT_STYLE: HtmlStyle = HtmlStyle {
    body_color: "",
    link: "color:inherit;text-decoration:underline",
    quote_border: "currentColor",
    quote_color: "",
    code_background: "",
    table_border: "currentColor",
    image_placeholder: "color:inherit",
};

fn render_html(doc: &StyledDoc, style: &HtmlStyle) -> String {
    let mut body = String::new();
    for block in &doc.blocks {
        body.push_str(&block_html(block, style));
    }
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><style>\
body{{font-family:Georgia,'Iowan Old Style',serif;font-size:16px;line-height:1.45{body_color}}}\
h1,h2,h3,h4{{font-family:-apple-system,'Segoe UI',sans-serif;line-height:1.2}}\
a{{{link}}}blockquote{{{QUOTE_LAYOUT} {quote_border}{quote_color}}}\
code,pre{{font-family:ui-monospace,Consolas,monospace}}pre{{{code_background}padding:0.6em}}\
table[data-fell-quote]{{border-collapse:collapse}}\
table[data-fell-quote] th,table[data-fell-quote] td{{border:1px solid {table_border};padding:0.25em 0.5em;text-align:start;vertical-align:top}}\
img{{max-width:100%}}\
</style></head><body>{body}</body></html>",
        body_color = style.body_color,
        link = style.link,
        quote_border = style.quote_border,
        quote_color = style.quote_color,
        code_background = style.code_background,
        table_border = style.table_border,
    )
}

/// Styles for the cursor line. Markers stay in the string so editing is plain text.
pub fn line_styles(line: &str) -> Vec<StyleSpan> {
    let mut spans = Vec::new();
    let bytes = line.as_bytes();
    let mut index = 0;
    if let Some(level) = heading_marker_len(line) {
        push_span(&mut spans, 0, level, StyleKind::Marker);
        index = level;
    } else if let Some(len) = quote_marker_len(line) {
        push_span(&mut spans, 0, len, StyleKind::Marker);
        index = len;
    } else if let Some(len) = list_marker(line) {
        push_span(&mut spans, 0, len, StyleKind::Marker);
        index = len;
    }
    while index < bytes.len() {
        if bytes[index] == b'`'
            && let Some(end) = line[index + 1..].find('`')
        {
            let close = index + 1 + end;
            push_span(&mut spans, index, index + 1, StyleKind::Marker);
            push_span(&mut spans, index + 1, close, StyleKind::Code);
            push_span(&mut spans, close, close + 1, StyleKind::Marker);
            index = close + 1;
            continue;
        }
        if line[index..].starts_with("**") || line[index..].starts_with("__") {
            let marker = &line[index..index + 2];
            if let Some(end) = line[index + 2..].find(marker) {
                let close = index + 2 + end;
                push_span(&mut spans, index, index + 2, StyleKind::Marker);
                push_span(&mut spans, index + 2, close, StyleKind::Strong);
                push_span(&mut spans, close, close + 2, StyleKind::Marker);
                index = close + 2;
                continue;
            }
        }
        if bytes[index] == b'*' || bytes[index] == b'_' {
            let marker = &line[index..index + 1];
            if let Some(end) = line[index + 1..].find(marker) {
                let close = index + 1 + end;
                if close > index + 1 {
                    push_span(&mut spans, index, index + 1, StyleKind::Marker);
                    push_span(&mut spans, index + 1, close, StyleKind::Em);
                    push_span(&mut spans, close, close + 1, StyleKind::Marker);
                    index = close + 1;
                    continue;
                }
            }
        }
        if bytes[index] == b'!'
            && line[index..].starts_with("![")
            && let Some((alt, _src, end)) = image_at(&line[index..])
        {
            let abs = index;
            push_span(&mut spans, abs, abs + 2, StyleKind::Marker);
            push_span(
                &mut spans,
                abs + 2,
                abs + 2 + alt.len(),
                StyleKind::LinkText,
            );
            let url_at = abs + 2 + alt.len();
            push_span(&mut spans, url_at, end + abs, StyleKind::LinkUrl);
            index = abs + end;
            continue;
        }
        if bytes[index] == b'['
            && let Some((text, _href, end)) = link_at(&line[index..])
        {
            push_span(&mut spans, index, index + 1, StyleKind::Marker);
            push_span(
                &mut spans,
                index + 1,
                index + 1 + text.len(),
                StyleKind::LinkText,
            );
            let url_at = index + 1 + text.len();
            push_span(&mut spans, url_at, index + end, StyleKind::LinkUrl);
            index += end;
            continue;
        }
        let start = index;
        index += utf8_len(bytes[index]);
        while index < bytes.len() {
            let ch = bytes[index];
            if ch == b'`' || ch == b'*' || ch == b'_' || ch == b'[' || ch == b'!' {
                break;
            }
            index += utf8_len(ch);
        }
        push_span(&mut spans, start, index, StyleKind::Plain);
    }
    if spans.is_empty() {
        spans.push(StyleSpan {
            start: 0,
            end: line.len(),
            kind: StyleKind::Plain,
        });
    }
    spans
}

fn push_span(spans: &mut Vec<StyleSpan>, start: usize, end: usize, kind: StyleKind) {
    if end > start {
        spans.push(StyleSpan { start, end, kind });
    }
}

fn utf8_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first < 0xE0 {
        2
    } else if first < 0xF0 {
        3
    } else {
        4
    }
}

fn split_lines(source: &str) -> Vec<SrcLine<'_>> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (offset, _) in source.match_indices('\n') {
        lines.push(SrcLine {
            text: &source[start..offset],
            start,
            end: offset + 1,
        });
        start = offset + 1;
    }
    if start < source.len() || source.is_empty() {
        lines.push(SrcLine {
            text: &source[start..],
            start,
            end: source.len(),
        });
    }
    lines
}

fn take_fence(lines: &[SrcLine<'_>], start: usize) -> (Block, usize) {
    let mut text = String::new();
    let mut index = start + 1;
    while index < lines.len() && !lines[index].text.starts_with("```") {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(lines[index].text);
        index += 1;
    }
    let end = if index < lines.len() {
        let close = index;
        index += 1;
        lines[close].end
    } else {
        lines[start].end
    };
    (
        Block {
            source: Some((lines[start].start, end)),
            body: BlockBody::Code { text },
        },
        index,
    )
}

fn take_verbatim(source: &str, lines: &[SrcLine<'_>], start: usize) -> Option<(Block, usize)> {
    let first = &lines[start];
    let fence = first.text.strip_suffix(VERBATIM_INFO)?;
    if fence.len() < 3 || !fence.bytes().all(|byte| byte == b'`') {
        return None;
    }
    let close = lines[start + 1..]
        .iter()
        .position(|line| line.text == fence)?
        + start
        + 1;
    let last = &lines[close];
    let content = &source[first.end..last.start];
    let text = content.strip_suffix('\n').unwrap_or(content).to_string();
    Some((
        Block {
            source: Some((first.start, last.end)),
            body: BlockBody::Verbatim { text },
        },
        close + 1,
    ))
}

fn take_quote(
    source: &str,
    lines: &[SrcLine<'_>],
    start: usize,
    map: &SourceMap,
    images: Option<&mut ImageScan<'_>>,
) -> (Option<Block>, usize) {
    let count = lines[start..]
        .iter()
        .take_while(|line| line.text.starts_with('>'))
        .count();
    let next = start + count;
    let range = (lines[start].start, lines[next - 1].end);
    if images.is_some() && !source[range.0..range.1].contains("![") {
        return (None, next);
    }
    let mut inner = String::new();
    let mut quote_map = Vec::new();
    let track_source = images.as_ref().is_some_and(|scan| scan.track_source);
    for line in &lines[start..next] {
        if !inner.is_empty() {
            inner.push('\n');
        }
        let rest = &line.text[1..];
        let rest = rest.strip_prefix(' ').unwrap_or(rest);
        if track_source {
            let offset = line.start + line.text.len() - rest.len();
            quote_map.push((inner.len(), source_offset(map, offset)));
        }
        inner.push_str(rest);
    }
    let images_only = images.is_some();
    let blocks = markdown_blocks(&inner, &quote_map, images);
    let block = (!images_only).then_some(Block {
        source: Some(range),
        body: BlockBody::Quote { blocks },
    });
    (block, next)
}

fn take_list(
    lines: &[SrcLine<'_>],
    start: usize,
    map: &SourceMap,
    mut images: Option<&mut ImageScan<'_>>,
) -> (Block, usize) {
    let images_only = images.is_some();
    let ordered = lines[start]
        .text
        .trim_start()
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_digit());
    let first = ordered
        .then(|| {
            let text = lines[start].text.trim_start();
            let digits = text.bytes().take_while(u8::is_ascii_digit).count();
            text[..digits].parse::<u64>().ok()
        })
        .flatten()
        .unwrap_or(1);
    let mut items = Vec::new();
    let mut index = start;
    while index < lines.len() {
        let Some(marker) = list_marker(lines[index].text) else {
            break;
        };
        let item_ordered = lines[index]
            .text
            .trim_start()
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_digit());
        if item_ordered != ordered {
            break;
        }
        let line = &lines[index];
        let content = line.text[marker..].trim_start();
        let text = content.trim_end();
        if !images_only || text.contains("![") {
            let offset = line.start + line.text.len() - content.len();
            let (inlines, _) = parse_block_inlines(text, offset, map, images.as_deref_mut());
            if !images_only {
                items.push(inlines);
            }
        }
        index += 1;
    }
    (
        Block {
            source: Some((lines[start].start, lines[index - 1].end)),
            body: BlockBody::List {
                ordered,
                start: first,
                items,
            },
        },
        index,
    )
}

/// The content before an explicit Markdown hard break. This only applies
/// when another source line continues the same paragraph.
pub fn hard_break_prefix(line: &str) -> Option<&str> {
    let trimmed = line.trim_end_matches(' ');
    if line.len() - trimmed.len() >= 2 {
        Some(trimmed)
    } else if line.bytes().rev().take_while(|&byte| byte == b'\\').count() % 2 == 1 {
        line.strip_suffix('\\')
    } else {
        None
    }
}

fn paragraph_end(lines: &[SrcLine<'_>], start: usize) -> usize {
    let mut index = start + 1;
    while index < lines.len() {
        let line = lines[index].text;
        if line.trim().is_empty()
            || line == "-- "
            || line.starts_with("```")
            || line.starts_with('>')
            || is_heading(line)
            || list_marker(line).is_some()
        {
            break;
        }
        index += 1;
    }
    index
}

fn join_paragraph(
    lines: &[SrcLine<'_>],
    map: &SourceMap,
    track_source: bool,
    break_candidates: &mut Vec<(usize, usize)>,
) -> (String, Vec<(usize, usize)>) {
    let mut text = String::new();
    let mut paragraph_map = Vec::new();
    for (offset, line) in lines.iter().enumerate() {
        let continues = offset + 1 < lines.len();
        let hard_break = continues && hard_break_prefix(line.text).is_some();
        let leading_trimmed = if offset == 0 {
            line.text
        } else {
            line.text.trim_start()
        };
        let content = if offset == 0 || hard_break {
            leading_trimmed
        } else {
            leading_trimmed.trim_end()
        };
        if track_source {
            let offset = line.start + line.text.len() - leading_trimmed.len();
            paragraph_map.push((text.len(), source_offset(map, offset)));
        }
        text.push_str(content);
        if continues {
            if hard_break {
                break_candidates.push((text.len(), offset + 1));
            }
            text.push(if hard_break { '\n' } else { ' ' });
        }
    }
    (text, paragraph_map)
}

fn parse_inlines(
    text: &str,
    offset: usize,
    visit_image: &mut impl FnMut(&str, Range<usize>),
    breaks: &mut Vec<usize>,
) -> Vec<Inline> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut index = 0;
    let mut buf = String::new();
    let flush = |buf: &mut String, out: &mut Vec<Inline>| {
        if !buf.is_empty() {
            out.push(Inline::Text(std::mem::take(buf)));
        }
    };
    while index < bytes.len() {
        let escaped_break = bytes[index] == b'\\' && bytes.get(index + 1) == Some(&b'\n');
        if escaped_break || bytes[index] == b'\n' {
            buf.truncate(buf.trim_end_matches(' ').len());
            flush(&mut buf, &mut out);
            out.push(Inline::LineBreak);
            breaks.push(offset + index + usize::from(escaped_break));
            index += 1 + usize::from(escaped_break);
            continue;
        }
        if bytes[index] == b'\\'
            && let Some(ch) = text[index + 1..]
                .chars()
                .next()
                .filter(|ch| markdown_escape(*ch))
        {
            buf.push(ch);
            index += 1 + ch.len_utf8();
            continue;
        }
        if bytes[index] == b'`'
            && let Some(end) = text[index + 1..].find('`')
        {
            flush(&mut buf, &mut out);
            let close = index + 1 + end;
            out.push(Inline::Code(text[index + 1..close].replace('\n', " ")));
            index = close + 1;
            continue;
        }
        if text[index..].starts_with("**") || text[index..].starts_with("__") {
            let marker = &text[index..index + 2];
            if let Some(end) = unescaped_find(&text[index + 2..], marker) {
                flush(&mut buf, &mut out);
                let close = index + 2 + end;
                out.push(Inline::Strong(parse_inlines(
                    &text[index + 2..close],
                    offset + index + 2,
                    visit_image,
                    breaks,
                )));
                index = close + 2;
                continue;
            }
        }
        if (bytes[index] == b'*' || bytes[index] == b'_')
            && let Some(end) = unescaped_find(
                &text[index + 1..],
                if bytes[index] == b'*' { "*" } else { "_" },
            )
        {
            let close = index + 1 + end;
            if close > index + 1 {
                flush(&mut buf, &mut out);
                out.push(Inline::Em(parse_inlines(
                    &text[index + 1..close],
                    offset + index + 1,
                    visit_image,
                    breaks,
                )));
                index = close + 1;
                continue;
            }
        }
        if bytes[index] == b'!'
            && text[index..].starts_with("![")
            && let Some((alt, src, end)) = image_at(&text[index..])
        {
            flush(&mut buf, &mut out);
            let start = offset + index + 4 + alt.len();
            let stop = offset + index + end - 1;
            visit_image(src, start..stop);
            out.push(Inline::Image {
                alt: label_with_breaks(alt, " "),
                src: src.to_string(),
            });
            index += end;
            continue;
        }
        if bytes[index] == b'['
            && let Some((label, href, end)) = link_at(&text[index..])
        {
            flush(&mut buf, &mut out);
            breaks.extend(
                label
                    .match_indices('\n')
                    .map(|(at, _)| offset + index + 1 + at),
            );
            out.push(Inline::Link {
                text: label_with_breaks(label, "\n"),
                href: href.to_string(),
            });
            index += end;
            continue;
        }
        buf.push(text[index..].chars().next().unwrap_or('\0'));
        index += utf8_len(bytes[index]);
    }
    flush(&mut buf, &mut out);
    if out.is_empty() {
        out.push(Inline::Text(String::new()));
    }
    out
}

/// Paragraph joining leaves an explicit break as a newline. Strip its
/// marker inside labels, keeping the break only where text can render it.
fn label_with_breaks(label: &str, separator: &str) -> String {
    let mut label = label;
    let mut text = String::new();
    while let Some((line, rest)) = label.split_once('\n') {
        text.push_str(hard_break_prefix(line).unwrap_or(line));
        text.push_str(separator);
        label = rest;
    }
    text.push_str(label);
    text
}

fn image_at(text: &str) -> Option<(&str, &str, usize)> {
    if !text.starts_with("![") {
        return None;
    }
    let alt_end = text[2..].find("](")?;
    let src_start = 2 + alt_end + 2;
    let src_end = text[src_start..].find(')')?;
    let end = src_start + src_end + 1;
    let src = &text[src_start..src_start + src_end];
    // Hard breaks are still newlines here. Soft breaks have already been
    // joined with spaces, including any space before the closing delimiter.
    let path = src.trim();
    (!src.contains('\n') && !path.is_empty()).then_some((&text[2..2 + alt_end], path, end))
}

fn link_at(text: &str) -> Option<(&str, &str, usize)> {
    if !text.starts_with('[') {
        return None;
    }
    let label_end = text[1..].find("](")?;
    let href_start = 1 + label_end + 2;
    let href_end = text[href_start..].find(')')?;
    let end = href_start + href_end + 1;
    let href = &text[href_start..href_start + href_end];
    (!href.contains('\n')).then_some((&text[1..1 + label_end], href, end))
}

pub fn is_heading(line: &str) -> bool {
    heading_marker_len(line).is_some() && heading_level(line) > 0
}

fn heading_level(line: &str) -> u8 {
    line.bytes().take_while(|byte| *byte == b'#').count() as u8
}

fn heading_marker_len(line: &str) -> Option<usize> {
    let level = heading_level(line);
    if (1..=6).contains(&level) {
        let rest = &line[level as usize..];
        if rest.starts_with(' ') || rest.starts_with('\t') {
            let spaces = rest
                .bytes()
                .take_while(|byte| *byte == b' ' || *byte == b'\t')
                .count();
            return Some(level as usize + spaces);
        }
    }
    None
}

fn quote_marker_len(line: &str) -> Option<usize> {
    if !line.starts_with('>') {
        return None;
    }
    let rest = line[1..].bytes().take_while(|byte| *byte == b' ').count();
    Some(1 + rest)
}

/// Byte offset of the item text after a Markdown list marker.
pub fn list_marker(line: &str) -> Option<usize> {
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    let bytes = trimmed.as_bytes();
    if bytes
        .first()
        .is_some_and(|byte| *byte == b'-' || *byte == b'*')
        && bytes
            .get(1)
            .is_some_and(|byte| *byte == b' ' || *byte == b'\t')
    {
        let spaces = bytes[1..]
            .iter()
            .take_while(|byte| **byte == b' ' || **byte == b'\t')
            .count();
        return Some(indent + 1 + spaces);
    }
    let digits = bytes
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digits > 0 && bytes.get(digits) == Some(&b'.') {
        let after = digits + 1;
        if bytes
            .get(after)
            .is_some_and(|byte| *byte == b' ' || *byte == b'\t')
        {
            let spaces = bytes[after..]
                .iter()
                .take_while(|byte| **byte == b' ' || **byte == b'\t')
                .count();
            return Some(indent + after + spaces);
        }
    }
    None
}

fn block_html(block: &Block, style: &HtmlStyle) -> String {
    match &block.body {
        BlockBody::Heading { level, inlines } => {
            let tag = match level {
                1 => "h1",
                2 => "h2",
                3 => "h3",
                4 => "h4",
                5 => "h5",
                _ => "h6",
            };
            format!(
                "<{tag} style=\"font-family:-apple-system,'Segoe UI',sans-serif;line-height:1.2\">{inner}</{tag}>",
                inner = inlines_html(inlines, style)
            )
        }
        BlockBody::Paragraph { inlines, .. } => {
            format!(
                "<p style=\"margin:0.4em 0\">{inner}</p>",
                inner = inlines_html(inlines, style)
            )
        }
        BlockBody::List {
            ordered,
            start,
            items,
        } => {
            let tag = if *ordered { "ol" } else { "ul" };
            let start = if *ordered && *start != 1 {
                format!(" start=\"{start}\"")
            } else {
                String::new()
            };
            let mut html = format!("<{tag}{start} style=\"margin:0.4em 0;padding-left:1.2em\">");
            for item in items {
                html.push_str("<li>");
                html.push_str(&inlines_html(item, style));
                html.push_str("</li>");
            }
            html.push_str("</");
            html.push_str(tag);
            html.push('>');
            html
        }
        BlockBody::Quote { blocks } => {
            let mut html = format!(
                "<blockquote style=\"{QUOTE_LAYOUT} {}{}\">",
                style.quote_border, style.quote_color,
            );
            for block in blocks {
                html.push_str(&block_html(block, style));
            }
            html.push_str("</blockquote>");
            html
        }
        BlockBody::Code { text } => format!(
            "<pre style=\"font-family:ui-monospace,Consolas,monospace;{}padding:0.6em\"><code>{}</code></pre>",
            style.code_background,
            escape(text)
        ),
        BlockBody::Verbatim { text } => format!(
            "<div style=\"white-space:pre-wrap;overflow-wrap:break-word\">{}</div>",
            escape(text).replace('\n', "<br>")
        ),
        BlockBody::Image { alt, src } => image_html(alt, src, style),
    }
}

fn inlines_html(inlines: &[Inline], style: &HtmlStyle) -> String {
    let mut html = String::new();
    for inline in inlines {
        html.push_str(&match inline {
            Inline::Text(text) => escape(text),
            Inline::LineBreak => "<br>".to_owned(),
            Inline::Em(inner) => format!("<em>{}</em>", inlines_html(inner, style)),
            Inline::Strong(inner) => format!("<strong>{}</strong>", inlines_html(inner, style)),
            Inline::Code(text) => format!(
                "<code style=\"font-family:ui-monospace,Consolas,monospace\">{}</code>",
                escape(text)
            ),
            Inline::Link { text, href } => {
                let label = escape(text).replace('\n', "<br>");
                if is_link_url(href) {
                    format!(
                        "<a href=\"{}\" style=\"{}\">{label}</a>",
                        escape(href),
                        style.link,
                    )
                } else {
                    label
                }
            }
            Inline::Image { alt, src } => image_html(alt, src, style),
        });
    }
    html
}

fn image_html(alt: &str, src: &str, style: &HtmlStyle) -> String {
    if !is_local_image(src) {
        return format!(
            "<span style=\"{}\">{} (remote image blocked)</span>",
            style.image_placeholder,
            escape(alt)
        );
    }
    let cid = content_id(src);
    format!(
        "<img src=\"cid:{cid}\" alt=\"{alt}\" style=\"max-width:100%\">",
        cid = escape(&cid),
        alt = escape(alt)
    )
}

pub(crate) fn content_id(src: &str) -> String {
    src.trim_start_matches("./")
        .chars()
        .filter(|ch| !matches!(ch, '\r' | '\n' | '<' | '>'))
        .collect()
}

/// Link targets the sent HTML may carry: the same schemes the reader
/// opens. Anything else goes out as its label.
fn is_link_url(href: &str) -> bool {
    let lower = href.trim().to_ascii_lowercase();
    ["http://", "https://", "mailto:"]
        .iter()
        .any(|scheme| lower.starts_with(scheme))
}

pub(super) fn is_local_image(src: &str) -> bool {
    !src.is_empty()
        && !src.contains("://")
        && !src.split_once(':').is_some_and(|(prefix, _)| {
            ["mailto", "cid", "data"]
                .iter()
                .any(|scheme| prefix.eq_ignore_ascii_case(scheme))
        })
}

pub(super) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

fn strip_block(html: &str, tag: &str) -> String {
    let mut out = String::new();
    let lower = html.to_ascii_lowercase();
    let open = format!("<{tag}");
    let close = format!("</{tag}");
    let mut index = 0;
    while index < html.len() {
        if let Some(at) = lower[index..].find(&open) {
            out.push_str(&html[index..index + at]);
            let from = index + at;
            if let Some(end) = lower[from..].find(&close) {
                let after = from + end + close.len();
                let rest = &html[after..];
                let skip = rest.find('>').map(|pos| pos + 1).unwrap_or(0);
                index = after + skip;
            } else {
                // No closing tag: drop only the opening tag, so a stray
                // `<style` cannot blank everything after it.
                let rest = &html[from..];
                index = from + rest.find('>').map(|pos| pos + 1).unwrap_or(rest.len());
            }
        } else {
            out.push_str(&html[index..]);
            break;
        }
    }
    out
}

fn strip_tags(html: &str) -> String {
    let mut out = String::new();
    let mut index = 0;
    let bytes = html.as_bytes();
    while index < bytes.len() {
        if bytes[index] == b'<'
            && let Some(end) = html[index..].find('>')
        {
            index += end + 1;
            continue;
        }
        out.push(bytes[index] as char);
        index += 1;
    }
    out
}

fn take_until<'a>(html: &'a str, from: usize, name: &str) -> (&'a str, usize) {
    let close = format!("</{name}");
    let lower = html[from..].to_ascii_lowercase();
    if let Some(at) = lower.find(&close) {
        let end = from + at;
        let after = end + close.len();
        let skip = html[after..].find('>').map(|pos| pos + 1).unwrap_or(0);
        (&html[from..end], after + skip)
    } else {
        (&html[from..], html.len())
    }
}

fn tag_name(tag: &str) -> (&str, bool) {
    let tag = tag.trim();
    let closing = tag.starts_with('/');
    let name = tag.trim_start_matches('/').trim();
    let end = name
        .find(|ch: char| ch.is_whitespace() || ch == '/')
        .unwrap_or(name.len());
    (&name[..end], closing || tag.ends_with('/'))
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=");
    let lower = tag.to_ascii_lowercase();
    let at = lower.find(&needle)?;
    let rest = tag[at + needle.len()..].trim_start();
    let quote = rest.chars().next()?;
    if quote == '"' || quote == '\'' {
        let inner = &rest[1..];
        let end = inner.find(quote)?;
        Some(decode_entities(&inner[..end]))
    } else {
        let end = rest
            .find(|ch: char| ch.is_whitespace() || ch == '>')
            .unwrap_or(rest.len());
        Some(decode_entities(&rest[..end]))
    }
}

fn push_text(inlines: &mut Vec<Inline>, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(Inline::Text(existing)) = inlines.last_mut() {
        existing.push_str(text);
    } else {
        inlines.push(Inline::Text(text.to_string()));
    }
}

fn decode_entities(text: &str) -> String {
    text.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_markdown_signature_keeps_its_lines() {
        let html = doc_to_html(&markdown_to_doc(
            "Two lines of\nnormal text\n\n-- \n**Studio**\n*Research*\n",
        ));
        assert!(html.contains(">Two lines of normal text</p>"));
        assert!(html.contains(">--</p>"));
        assert!(html.contains("><strong>Studio</strong></p>"));
        assert!(html.contains("><em>Research</em></p>"));
    }

    #[test]
    fn markdown_and_html_share_a_document() {
        let markdown = "# Hi\n\n- one\n- two\n\n> quoted\n\nSee [notes](https://example.com).\n";
        let from_markdown = markdown_to_doc(markdown);
        let html = doc_to_html(&from_markdown);
        assert!(html.contains("<h1"));
        assert!(html.contains("<li>"));
        assert!(html.contains("https://example.com"));
        assert!(html.contains("<blockquote"));
        let from_html = html_to_doc(&html);
        assert!(
            from_html
                .blocks
                .iter()
                .any(|block| matches!(block.body, BlockBody::Heading { level: 1, .. }))
        );
        assert!(
            from_html
                .blocks
                .iter()
                .any(|block| matches!(block.body, BlockBody::List { .. }))
        );
    }

    #[test]
    fn remote_images_are_not_links() {
        let doc = markdown_to_doc("![x](https://evil.example/a.png)\n");
        let html = doc_to_html(&doc);
        assert!(!html.contains("evil.example"));
        assert!(html.contains("remote image blocked"));
    }

    #[test]
    fn cursor_line_keeps_markers() {
        let spans = line_styles("**bold** and [a](https://example.com)");
        let covered: String = spans
            .iter()
            .map(|span| "x".repeat(span.end - span.start))
            .collect();
        assert_eq!(covered.len(), "**bold** and [a](https://example.com)".len());
        assert!(spans.iter().any(|span| span.kind == StyleKind::Marker));
        assert!(spans.iter().any(|span| span.kind == StyleKind::Strong));
    }

    #[test]
    fn outgoing_html_keeps_explicit_markdown_breaks_inside_paragraphs() {
        for marker in ["  ", "\\"] {
            let doc = markdown_to_doc(&format!("First{marker}\n**second**\nsoft\n"));
            let [block] = doc.blocks.as_slice() else {
                panic!("a hard break belongs to the same paragraph");
            };
            let BlockBody::Paragraph { inlines, .. } = &block.body else {
                panic!("expected paragraph");
            };
            assert!(matches!(inlines[1], Inline::LineBreak));
            assert!(doc_to_html(&doc).contains("First<br><strong>second</strong> soft"));
        }
        let doc = markdown_to_doc("First\\\\\nsecond\n");
        assert!(!doc_to_html(&doc).contains("<br>"));

        let doc = markdown_to_doc("`code\\\ncontinuation`\n");
        let html = doc_to_html(&doc);
        assert!(!html.contains("<br>"));
        assert!(html.contains("code\\ continuation</code>"));
    }

    #[test]
    fn outgoing_html_keeps_link_label_breaks_out_of_attributes() {
        for marker in ["  ", "\\"] {
            let body = format!("[the{marker}\nnotes](https://example.com)\n");
            let html = doc_to_html(&markdown_to_doc(&body));
            assert!(html.contains(
                "<a href=\"https://example.com\" style=\"color:#1a56db\">the<br>notes</a>"
            ));

            let body = format!("![the{marker}\nnotes](./chart.png)\n");
            let html = doc_to_html(&markdown_to_doc(&body));
            assert!(html.contains("src=\"cid:chart.png\" alt=\"the notes\""));
            assert_eq!(super::super::inline_image_paths(&body), ["./chart.png"]);

            let body = format!(
                "[notes](https://example.com/a{marker}\nb)\n\n![chart](./a{marker}\nb.png)\n\n![chart](./chart.png{marker}\n)\n"
            );
            let html = doc_to_html(&markdown_to_doc(&body));
            assert!(html.contains("[notes](https://example.com/a<br>b)"));
            assert!(html.contains("![chart](./a<br>b.png)"));
            assert!(html.contains("![chart](./chart.png<br>)"));
            assert!(super::super::inline_image_paths(&body).is_empty());
        }
    }

    #[test]
    fn image_collection_uses_markdown_block_and_inline_boundaries() {
        let body = "# ![heading](heading.png)\n\n\
                    - ![list](list.png)\n\n\
                    > **![quote](quote\n\
                    > image.png)**\n\n\
                    `![code](code.png)` \\![escaped](escaped.png)\n\n\
                    ```\n![fenced](fenced.png)\n```\n\n\
                    ![incomplete](before\n\nblank.png)\n\n\
                    ![remote](DATA:image/png;base64,AA)\n";
        assert_eq!(
            inline_image_paths(body),
            ["heading.png", "list.png", "quote image.png"]
        );
    }

    #[test]
    fn html_quotes_keep_their_paragraphs_in_order_and_nest() {
        let doc = html_to_doc(
            "<p>On Mon, Jon wrote:</p><blockquote><p>Yes.</p><p>-- <br>Jon</p>\
             <blockquote><p>Can we?</p></blockquote><p>After</p></blockquote><p>Me</p>",
        );
        let text = |inlines: &[Inline]| {
            inlines
                .iter()
                .map(|inline| match inline {
                    Inline::Text(text) => text.clone(),
                    _ => String::new(),
                })
                .collect::<String>()
        };
        let shape = |blocks: &[Block]| -> Vec<String> {
            fn walk(
                blocks: &[Block],
                depth: usize,
                text: &dyn Fn(&[Inline]) -> String,
                out: &mut Vec<String>,
            ) {
                for block in blocks {
                    match &block.body {
                        BlockBody::Paragraph { inlines, .. } => {
                            out.push(format!("{depth}:{}", text(inlines)))
                        }
                        BlockBody::Quote { blocks } => walk(blocks, depth + 1, text, out),
                        _ => out.push(format!("{depth}:?")),
                    }
                }
            }
            let mut out = Vec::new();
            walk(blocks, 0, &text, &mut out);
            out
        };
        assert_eq!(
            shape(&doc.blocks),
            vec![
                "0:On Mon, Jon wrote:",
                "1:Yes.",
                "1:-- \nJon",
                "2:Can we?",
                "1:After",
                "0:Me"
            ]
        );
    }

    #[test]
    fn html_drops_script() {
        let doc = html_to_doc("<p>Hi</p><script>alert(1)</script><p>There</p>");
        let flat = format!("{doc:?}");
        assert!(!flat.contains("alert"));
        assert!(flat.contains("Hi"));
    }

    #[test]
    fn an_unclosed_style_tag_keeps_the_text_after_it() {
        let kept = strip_block("<style>p{color:red}<p>Keep the margin.</p>", "style");
        assert!(kept.contains("Keep the margin."), "{kept}");
        assert!(!kept.contains("<style"), "{kept}");
        assert_eq!(strip_block("a<script>x</script>b", "script"), "ab");
    }
}
