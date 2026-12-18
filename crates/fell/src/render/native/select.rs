//! Reader text selection: drag, double- and triple-click, shift-click, and
//! copying the selection as plain text.
//!
//! Every live text element of a conversation (a [`super::MailText`]
//! paragraph or a [`super::PreText`] code block) registers itself as a
//! *leaf* while it prepaints inside a [`Scope`]. Leaves register in document
//! order. A selection point is a leaf's element id and a byte offset into its
//! text, so it survives rewrapping, reflow and scrolling. A point whose leaf
//! is no longer drawn ends the selection. Each leaf paints its share of the
//! highlight from the lines it already shapes for its glyphs, so a drag frame
//! shapes nothing new.

use std::{
    cell::{Cell, RefCell},
    ops::Range,
    rc::Rc,
    sync::Arc,
    time::Instant,
};

use fell_core::compose::{QuoteBlock, QuoteLine};
use fell_render::{ListLabelStyle, QuoteCellPosition, QuoteTable, QuoteTableCell};
use gpui::{
    AnyElement, App, Bounds, ClipboardItem, CursorStyle, DispatchPhase, Element, ElementId,
    GlobalElementId, Hitbox, HitboxBehavior, InspectorElementId, IntoElement, LayoutId, LineLayout,
    MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    ScrollHandle, SharedString, TextRun, Window, point, px, size,
};
use smallvec::SmallVec;
use unicode_segmentation::UnicodeSegmentation;

use super::{LIST_BULLETS, PRE_CONTINUATION_PX, SOFT_HYPHEN, WrappedMail};
use crate::motion::{self, Motion, Transition};

mod block;
mod copy;
pub(crate) use copy::{COPY_SLOT_PX, CopyColors, CopyTarget, OnCopy};
mod header;
pub(crate) use header::{HeaderField, HeaderPart, header_line};
mod snapshot;
mod text_motion;
use block::{Block, CornerEdges};
pub(super) use snapshot::SnapshotLayout;

/// How a leaf joins the text copied before it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Lead {
    /// A new paragraph: a blank line between.
    #[default]
    Block,
    /// The next line: a list item, text under an image.
    Line,
}

/// The list marker a leaf starts with, copied in front of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Marker {
    Bullet(usize),
    Ordinal(ListLabelStyle, u64),
    SignedDecimal(i64),
}

impl Marker {
    fn label(self) -> String {
        match self {
            Self::Bullet(depth) => LIST_BULLETS[depth % LIST_BULLETS.len()].to_owned(),
            Self::Ordinal(style, value) => style.label(value),
            Self::SignedDecimal(value) => format!("{value}."),
        }
    }
}

/// Where a leaf sits in its message, so a selection across several of
/// them copies with paragraph breaks, list markers and quote markers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TextCtx {
    pub quote: u8,
    pub list: u8,
    pub lead: Lead,
    pub marker: Option<Marker>,
    /// Table, row and column.
    pub cell: Option<(u32, u32, u32)>,
    /// Columns in the quote, including empty trailing slots.
    pub table_columns: usize,
    /// Source position used only when quoting the selection.
    pub quote_cell: Option<QuoteCellPosition>,
    /// The native reader can paint image chrome from a decorative cell.
    pub omit_from_quote: bool,
    pub code: bool,
    pub header: Option<HeaderPart>,
}

impl TextCtx {
    pub(crate) fn quoted(self) -> Self {
        Self {
            quote: self.quote.saturating_add(1),
            ..self
        }
    }

    /// A later child of the same block: it joins with `lead` and carries
    /// no list marker.
    pub(crate) fn then(self, lead: Lead) -> Self {
        Self {
            lead,
            marker: None,
            ..self
        }
    }
}

/// One leaf's share of a selection, for [`plain_text`].
#[derive(Clone)]
pub(crate) struct Piece<'a> {
    pub text: &'a str,
    pub range: Range<usize>,
    pub ctx: TextCtx,
    /// Bytes painted but not copied: the padding around inline code.
    pub skip: &'a [Range<usize>],
}

/// The selection as plain text. Soft wraps are not line breaks. Paragraphs
/// are a blank line apart, list items keep their markers, table cells are
/// tab-separated and quoted lines start with `> `. A selection inside one
/// paragraph copies just its characters.
pub(crate) fn plain_text(pieces: &[Piece]) -> String {
    copy_text(pieces, false)
}

fn copy_text(pieces: &[Piece], whole_line: bool) -> String {
    if let [piece] = pieces
        && !(whole_line && piece.ctx.header.is_some())
    {
        return clean(piece.text, piece.range.clone(), piece.skip);
    }
    quote_lines_text(&selection_lines(pieces, false))
}

fn selection_lines(pieces: &[Piece], whole_selection: bool) -> Vec<QuoteLine> {
    if whole_selection && let [piece] = pieces {
        return clean(piece.text, piece.range.clone(), piece.skip)
            .split('\n')
            .map(|text| QuoteLine {
                depth: piece.ctx.quote,
                text: text.to_owned(),
            })
            .collect();
    }
    struct Line {
        quote: u8,
        indent: usize,
        text: String,
    }
    let mut lines: Vec<Line> = Vec::new();
    let mut previous_cell = None;
    let mut previous_header = None;
    for (at, piece) in pieces.iter().enumerate() {
        let ctx = piece.ctx;
        if let Some(header) = ctx.header {
            // An endpoint on the next field's first caret adds no text.
            if !piece.range.is_empty() {
                let same_field = previous_header == Some(header.field());
                if !same_field {
                    lines.push(Line {
                        quote: 0,
                        indent: 0,
                        text: String::new(),
                    });
                }
                let text = clean(piece.text, piece.range.clone(), piece.skip);
                header.append(
                    &mut lines.last_mut().expect("a header line was started").text,
                    &text,
                    &piece.range,
                    piece.text.len(),
                    same_field,
                );
                previous_header = Some(header.field());
                previous_cell = None;
            }
            continue;
        }
        let after_header = previous_header.take().is_some();
        let indent = 2 * usize::from(ctx.list);
        let line = |indent| Line {
            quote: ctx.quote,
            indent,
            text: String::new(),
        };
        // The next cell of the same table: it comes later in reading order.
        let cells = previous_cell
            .zip(ctx.cell)
            .filter(
                |&((table, row, column), (next_table, next_row, next_column))| {
                    at > 0
                        && table == next_table
                        && (next_row > row || (next_row == row && next_column >= column))
                },
            )
            .map(|((_, row, column), (_, next_row, next_column))| {
                ((row, column), (next_row, next_column))
            });
        previous_cell = ctx.cell;
        if lines.is_empty() {
            lines.push(line(0));
        } else if let Some(((row, column), (next_row, next_column))) = cells {
            // A line has one quote depth: text quoted at another depth in
            // the same cell or row starts a line of its own.
            let depth_changes =
                next_row == row && lines.last().is_some_and(|line| line.quote != ctx.quote);
            if depth_changes {
                lines.push(line(indent));
            } else if (row, column) == (next_row, next_column) {
                // Empty cells draw no text: keep their tabs and rows.
                lines.last_mut().expect("a line was started").text.push(' ');
            } else if next_row == row {
                let tabs = next_column.saturating_sub(column).max(1) as usize;
                let line = lines.last_mut().expect("a line was started");
                line.text.extend(std::iter::repeat_n('\t', tabs));
            } else {
                for _ in row..next_row {
                    lines.push(line(indent));
                }
                let line = lines.last_mut().expect("a line was started");
                line.text
                    .extend(std::iter::repeat_n('\t', next_column as usize));
            }
        } else {
            let lead = if after_header { Lead::Block } else { ctx.lead };
            match lead {
                Lead::Block => {
                    let quote = lines.last().map_or(0, |line| line.quote).min(ctx.quote);
                    lines.push(Line {
                        quote,
                        indent: 0,
                        text: String::new(),
                    });
                    lines.push(line(indent));
                }
                Lead::Line => lines.push(line(indent)),
            }
            // A table starting on an empty cell keeps the cell's place.
            if let Some((_, _, column)) = ctx.cell {
                let line = lines.last_mut().expect("a line was started");
                line.text.extend(std::iter::repeat_n('\t', column as usize));
            }
        }
        let current = lines.last_mut().expect("a line was started");
        if piece.range.start == 0
            && let Some(marker) = ctx.marker
        {
            if current.text.is_empty() {
                current.indent = indent.saturating_sub(2);
            }
            current.text.push_str(&marker.label());
            current.text.push(' ');
        }
        let text = clean(piece.text, piece.range.clone(), piece.skip);
        for (index, part) in text.split('\n').enumerate() {
            if index > 0 {
                lines.push(line(indent));
            }
            lines
                .last_mut()
                .expect("a line was started")
                .text
                .push_str(part);
        }
    }
    lines
        .into_iter()
        .map(|line| {
            let mut text = String::new();
            if !line.text.is_empty() {
                text.extend(std::iter::repeat_n(' ', line.indent));
                text.push_str(&line.text);
            }
            QuoteLine {
                depth: line.quote,
                text,
            }
        })
        .collect()
}

fn selection_blocks(pieces: &[Piece]) -> Vec<QuoteBlock> {
    if !pieces
        .iter()
        .any(|piece| piece.ctx.code || piece.ctx.table_columns != 0)
    {
        return Vec::new();
    }
    let table = |piece: &Piece<'_>| {
        piece
            .ctx
            .cell
            .filter(|_| piece.ctx.table_columns != 0)
            .map(|(table, _, _)| (table, piece.ctx.quote))
    };
    let mut blocks = Vec::new();
    let mut structured = false;
    for group in pieces.chunk_by(|a, b| match (table(a), table(b)) {
        (Some(left), Some(right)) => left == right && a.ctx.cell <= b.ctx.cell,
        (None, None) => !a.ctx.code && !b.ctx.code,
        _ => false,
    }) {
        let first = &group[0];
        let depth = first.ctx.quote;
        if let Some(grid) = selected_table(group) {
            blocks.push(QuoteBlock::Table {
                depth,
                header: first.ctx.cell.is_some_and(|(_, row, _)| row == 0),
                grid,
            });
            structured = true;
        } else if let [piece] = group
            && piece.ctx.code
        {
            let text = clean(piece.text, piece.range.clone(), piece.skip);
            blocks.push(QuoteBlock::Code { depth, text });
            structured = true;
        } else {
            blocks.push(QuoteBlock::Lines(selection_lines(group, false)));
        }
    }
    if !structured {
        blocks.clear();
    }
    blocks
}

fn selected_table(group: &[Piece]) -> Option<QuoteTable<String>> {
    let first = group.first()?;
    let last = group.last()?;
    if first.ctx.table_columns == 0 || first.ctx.cell == last.ctx.cell {
        return None;
    }
    let position = |piece: &Piece<'_>| {
        let (_, row, column) = piece.ctx.cell.expect("grouped table cell");
        piece
            .ctx
            .quote_cell
            .unwrap_or_else(|| QuoteCellPosition::new(row as usize, column as usize, 1, 1))
    };
    let start = position(first);
    let end = position(last);
    let columns = if start.row() == end.row() {
        start.column()..end.column() + end.colspan()
    } else {
        0..group.iter().map(|piece| piece.ctx.table_columns).max()?
    };
    let cells = group
        .chunk_by(|a, b| a.ctx.cell == b.ctx.cell)
        .map(|pieces| QuoteTableCell {
            position: position(&pieces[0]),
            value: selection_lines(pieces, false)
                .into_iter()
                .map(|line| line.text)
                .collect::<Vec<_>>()
                .join("\n"),
        });
    QuoteTable::excerpt(start.row()..end.row() + 1, columns, cells)
}

fn quote_lines_text(lines: &[QuoteLine]) -> String {
    let mut out = String::new();
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let start = out.len();
        for _ in 0..line.depth {
            out.push_str("> ");
        }
        if line.text.is_empty() {
            out.truncate(start + out[start..].trim_end().len());
            continue;
        }
        out.push_str(&line.text);
    }
    out
}

/// `text[range]` without soft hyphens or the bytes in `skip`.
fn clean(text: &str, range: Range<usize>, skip: &[Range<usize>]) -> String {
    let mut out = String::with_capacity(range.len());
    let mut at = range.start;
    let mut push = |part: &str| {
        out.extend(part.chars().filter(|&ch| ch != SOFT_HYPHEN));
    };
    for gap in skip {
        let from = gap.start.clamp(at, range.end);
        let to = gap.end.clamp(at, range.end);
        if from > at {
            push(&text[at..from]);
        }
        at = at.max(to);
    }
    if at < range.end {
        push(&text[at..range.end]);
    }
    out
}

/// The word, run of spaces or punctuation mark at `offset`, by Unicode word
/// boundaries: a double-click never splits a grapheme.
pub(crate) fn word_at(text: &str, offset: usize) -> Range<usize> {
    let mut last = 0..0;
    for (start, word) in text.split_word_bound_indices() {
        let range = start..start + word.len();
        if offset < range.end {
            return range;
        }
        last = range;
    }
    last
}

/// The paragraph at `offset`: up to the blank lines on either side.
pub(crate) fn paragraph_at(text: &str, offset: usize) -> Range<usize> {
    let offset = offset.min(text.len());
    let start = text[..offset].rfind("\n\n").map_or(0, |at| at + 2);
    let end = text[offset..]
        .find("\n\n")
        .map_or(text.len(), |at| offset + at);
    start..end
}

/// The source line of `text` at `offset`: up to the hard breaks on either
/// side, not including them.
pub(crate) fn source_line(text: &str, offset: usize) -> Range<usize> {
    // A break that ends the text ends its last line; no empty line follows.
    let offset = floor_char(text, offset.min(source_end(text)));
    let start = text[..offset].rfind('\n').map_or(0, |at| at + 1);
    let end = text[offset..]
        .find('\n')
        .map_or(text.len(), |at| offset + at);
    start..end
}

/// Where `text`'s last source line ends: before a break that ends it.
pub(crate) fn source_end(text: &str) -> usize {
    text.strip_suffix('\n').map_or(text.len(), str::len)
}

/// How many source lines `text` has: a break that ends it starts none.
pub(crate) fn source_line_count(text: &str) -> usize {
    text[..source_end(text)]
        .bytes()
        .filter(|&byte| byte == b'\n')
        .count()
        + 1
}

/// The nearest grapheme boundary at or before `offset` in `text`.
fn grapheme_floor(text: &str, offset: usize) -> usize {
    let mut floor = 0;
    for (at, _) in text.grapheme_indices(true) {
        if at > offset {
            break;
        }
        floor = at;
    }
    if offset >= text.len() {
        text.len()
    } else {
        floor
    }
}

/// The source byte of `visible` in a mail line whose shaped text left out
/// its soft hyphens.
fn source_offset(source: &str, visible: usize) -> usize {
    if !source.contains(SOFT_HYPHEN) {
        return visible.min(source.len());
    }
    let mut seen = 0;
    for (at, ch) in source.char_indices() {
        if seen >= visible {
            return at;
        }
        if ch != SOFT_HYPHEN {
            seen += ch.len_utf8();
        }
    }
    source.len()
}

/// A shaped line's glyphs in visual order: left edge, right edge and the
/// byte each starts at in the shaped text.
fn glyph_spans(layout: &LineLayout) -> Vec<(Pixels, Pixels, usize)> {
    let mut glyphs: Vec<(Pixels, usize)> = layout
        .runs
        .iter()
        .flat_map(|run| &run.glyphs)
        .map(|glyph| (glyph.position.x, glyph.index))
        .collect();
    glyphs.sort_by(|a, b| f32::from(a.0).total_cmp(&f32::from(b.0)));
    (0..glyphs.len())
        .map(|at| {
            let right = glyphs.get(at + 1).map_or(layout.width, |next| next.0);
            (glyphs[at].0, right.max(glyphs[at].0), glyphs[at].1)
        })
        .collect()
}

/// Where a point falls in a line: the caret between characters, and the
/// character under it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LineHit {
    caret: usize,
    under: usize,
}

fn hit_line(layout: &LineLayout, text: &str, x: Pixels, rtl: bool) -> LineHit {
    let strong = |index: usize| text.get(index..)?.chars().next().and_then(strong_direction);
    caret_at(&glyph_spans(layout), x, rtl, layout.len, strong)
}

/// Whether a character is strongly right to left (`Some(true)`) or left to
/// right (`Some(false)`). Spaces, digits and punctuation take the direction
/// of the text around them.
fn strong_direction(ch: char) -> Option<bool> {
    // Numbers run left to right: digits, Arabic-Indic ones included, and
    // the Arabic thousands and decimal separators.
    if ch.is_numeric() || matches!(ch, '\u{066B}' | '\u{066C}') {
        Some(false)
    } else if matches!(ch as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF) {
        Some(true)
    } else if ch.is_alphabetic() {
        Some(false)
    } else {
        None
    }
}

/// [`hit_line`] over glyph spans in visual order.
fn caret_at(
    spans: &[(Pixels, Pixels, usize)],
    x: Pixels,
    rtl: bool,
    len: usize,
    strong: impl Fn(usize) -> Option<bool>,
) -> LineHit {
    let Some(&(_, _, first)) = spans.first() else {
        return LineHit { caret: 0, under: 0 };
    };
    let mut indices: Vec<usize> = spans.iter().map(|span| span.2).collect();
    indices.sort_unstable();
    indices.dedup();
    let after = |index: usize| {
        let at = indices.partition_point(|&next| next <= index);
        indices.get(at).copied().unwrap_or(len)
    };
    // A glyph reads right to left when a neighbour on screen runs
    // backward in the text: the one before it comes later, or the one
    // after it comes earlier. Either edge of a right-to-left run shows it.
    let backward = |at: usize| {
        let index = spans[at].2;
        if let Some(rtl) = strong(index) {
            return rtl;
        }
        let before = at.checked_sub(1).map(|prev| spans[prev].2);
        let after = spans.get(at + 1).map(|next| next.2);
        if before.is_none() && after.is_none() {
            return rtl;
        }
        before.is_some_and(|prev| prev > index) || after.is_some_and(|next| next < index)
    };
    if x < spans[0].0 {
        let caret = if backward(0) { after(first) } else { first };
        return LineHit {
            caret,
            under: first,
        };
    }
    for (at, &(left, right, index)) in spans.iter().enumerate() {
        if x < right {
            let before = x < left + (right - left) / 2.;
            let caret = if before != backward(at) {
                index
            } else {
                after(index)
            };
            return LineHit {
                caret,
                under: index,
            };
        }
    }
    let last = spans.len() - 1;
    let index = spans[last].2;
    LineHit {
        caret: if backward(last) { index } else { after(index) },
        under: index,
    }
}

/// The parts of a line `[start, end)` covers, as rectangles in visual
/// order, merged where they touch.
fn line_rects(
    layout: &LineLayout,
    source: &str,
    origin: Point<Pixels>,
    line_height: Pixels,
    (start, end): (usize, usize),
) -> Vec<Bounds<Pixels>> {
    let mut rects: Vec<Bounds<Pixels>> = Vec::new();
    for (left, right, index) in glyph_spans(layout) {
        let byte = source_offset(source, index);
        if byte < start || byte >= end || right <= left {
            continue;
        }
        let rect = Bounds {
            origin: point(origin.x + left, origin.y),
            size: size(right - left, line_height),
        };
        match rects.last_mut() {
            Some(previous) if (previous.right() - rect.left()).abs() < px(0.5) => {
                previous.size.width = rect.right() - previous.left();
            }
            _ => rects.push(rect),
        }
    }
    rects
}

/// The lines of a registered leaf.
#[derive(Clone)]
pub(super) enum Lines {
    Mail {
        wrapped: Rc<WrappedMail>,
        runs: Rc<[TextRun]>,
        font_size: Pixels,
        rtl: bool,
    },
    Pre {
        rows: Rc<[(Range<usize>, bool)]>,
        font: gpui::Font,
        font_size: Pixels,
    },
    Header {
        layout: Arc<LineLayout>,
        full_text: Option<SharedString>,
    },
    Snapshot(SnapshotLayout),
    Object(SharedString),
}

// Built per call and dropped, so the shaped line's size is not worth a box.
#[allow(clippy::large_enum_variant)]
enum Shaped<'a> {
    Mail(gpui::WrappedLine),
    Pre(gpui::ShapedLine),
    Header(&'a LineLayout, &'a str),
}

impl Shaped<'_> {
    fn layout(&self) -> &LineLayout {
        match self {
            Self::Mail(line) => &line.unwrapped_layout,
            Self::Pre(line) => line,
            Self::Header(layout, _) => layout,
        }
    }

    /// The text that was shaped: what the layout's glyph indices point into.
    fn text(&self) -> &str {
        match self {
            Self::Mail(line) => &line.text,
            Self::Pre(line) => &line.text,
            Self::Header(_, text) => text,
        }
    }
}

/// A text element drawn this frame, in document order.
#[derive(Clone)]
pub(super) struct Leaf {
    id: LeafId,
    /// The message the leaf belongs to: a drag stays in one message.
    group: Option<SharedString>,
    text: SharedString,
    ctx: TextCtx,
    skip: Vec<Range<usize>>,
    bounds: Bounds<Pixels>,
    /// Where the leaf can be pressed: its bounds as clipped and covered.
    hitbox: Option<Hitbox>,
    line_height: Pixels,
    lines: Lines,
}

pub(super) struct LeafParts {
    pub text: SharedString,
    pub ctx: TextCtx,
    pub skip: Vec<Range<usize>>,
    pub bounds: Bounds<Pixels>,
    pub hitbox: Option<Hitbox>,
    pub line_height: Pixels,
    pub lines: Lines,
}

impl Leaf {
    fn pinned(&self) -> bool {
        self.ctx.header.map(HeaderPart::field) == Some(HeaderField::Subject)
    }

    fn is_recipient(&self) -> bool {
        self.ctx
            .header
            .is_some_and(|part| part.field().is_recipient())
    }

    fn copy_piece(&self, range: Range<usize>) -> Piece<'_> {
        let (text, range) = match &self.lines {
            Lines::Header {
                full_text: Some(full),
                ..
            } if range == (0..self.text.len()) => (full.as_str(), 0..full.len()),
            Lines::Object(alt) if !range.is_empty() => (alt.as_str(), 0..alt.len()),
            Lines::Object(_) => ("", 0..0),
            _ => (self.text.as_str(), range),
        };
        Piece {
            text,
            range,
            ctx: self.ctx,
            skip: &self.skip,
        }
    }

    /// Text drawn natively, as lines the keyboard can walk. A web view's
    /// snapshot text selects with the mouse only.
    fn keyed(&self) -> bool {
        !matches!(self.lines, Lines::Snapshot(_))
    }

    fn is_object(&self) -> bool {
        matches!(self.lines, Lines::Object(_))
    }

    fn line_count(&self) -> usize {
        match &self.lines {
            Lines::Mail { wrapped, .. } => wrapped.lines.len(),
            Lines::Pre { rows, .. } => rows.len(),
            // Snapshot text and native images each occupy one logical line.
            Lines::Header { .. } | Lines::Snapshot(_) | Lines::Object(_) => 1,
        }
    }

    fn line_boxes(&self) -> super::LineBoxes<'_> {
        match &self.lines {
            Lines::Mail { wrapped, .. } => wrapped.line_boxes(self.line_height),
            _ => super::LineBoxes {
                pitch: self.line_height,
                edges: &[],
            },
        }
    }

    fn line_top(&self, line: usize) -> Pixels {
        self.bounds.top() + self.line_boxes().top(line)
    }

    fn line_bottom(&self, line: usize) -> Pixels {
        self.line_top(line + 1)
    }

    fn line_centre(&self, line: usize) -> Pixels {
        self.line_top(line) + self.line_boxes().height(line) / 2.
    }

    fn line_at(&self, y: Pixels) -> usize {
        self.line_boxes()
            .line_at(y - self.bounds.top())
            .min(self.line_count().saturating_sub(1))
    }

    fn first_line_at_or_after(&self, y: Pixels) -> usize {
        self.line_boxes().first_at_or_after(y - self.bounds.top())
    }

    fn line_range(&self, line: usize) -> Range<usize> {
        match &self.lines {
            Lines::Mail { wrapped, .. } => wrapped.lines[line].range.clone(),
            Lines::Pre { rows, .. } => rows[line].0.clone(),
            Lines::Header { .. } | Lines::Snapshot(_) | Lines::Object(_) => 0..self.text.len(),
        }
    }

    /// The visual line holding `offset`, and its byte range.
    fn line_of(&self, offset: usize) -> (usize, Range<usize>) {
        if self.line_count() == 0 {
            return (0, offset..offset);
        }
        let line = match &self.lines {
            Lines::Mail { wrapped, .. } => wrapped
                .lines
                .partition_point(|line| line.range.start <= offset),
            Lines::Pre { rows, .. } => rows.partition_point(|(range, _)| range.start <= offset),
            Lines::Header { .. } | Lines::Snapshot(_) | Lines::Object(_) => 1,
        }
        .saturating_sub(1);
        (line, self.line_range(line))
    }

    /// The source line holding `offset`: between hard breaks, however many
    /// screen lines it wraps onto. A break at `offset` ends its line. Web
    /// view text is one line.
    fn source_line(&self, offset: usize) -> Range<usize> {
        if !self.keyed() {
            return 0..self.text.len();
        }
        source_line(&self.text, offset)
    }

    fn rtl(&self) -> bool {
        match &self.lines {
            Lines::Mail { rtl, .. } => *rtl,
            Lines::Header { .. } => super::is_right_to_left(&self.text),
            _ => false,
        }
    }

    fn shape(&self, line: usize, window: &Window) -> (Shaped<'_>, Point<Pixels>) {
        let top = self.line_top(line);
        match &self.lines {
            Lines::Mail {
                wrapped,
                runs,
                font_size,
                rtl,
            } => {
                let line = &wrapped.lines[line];
                let shaped = super::shape_mail_line(
                    window,
                    &self.text,
                    *font_size,
                    runs,
                    &line.range,
                    line.hyphen,
                    None,
                );
                let x = if *rtl {
                    self.bounds.right() - shaped.unwrapped_layout.width
                } else {
                    self.bounds.left()
                };
                (Shaped::Mail(shaped), point(x, top))
            }
            Lines::Pre {
                rows,
                font,
                font_size,
            } => {
                let (range, continuation) = &rows[line];
                let shaped = pre_row(window, &self.text[range.clone()], font, *font_size, None);
                let x = self.bounds.left()
                    + if *continuation {
                        px(PRE_CONTINUATION_PX)
                    } else {
                        px(0.)
                    };
                (Shaped::Pre(shaped), point(x, top))
            }
            Lines::Header { layout, .. } => (
                Shaped::Header(layout, &self.text),
                point(self.bounds.left(), top),
            ),
            Lines::Snapshot(_) | Lines::Object(_) => unreachable!("leaf has no shaped lines"),
        }
    }

    /// Whether `position` is over this leaf's glyphs, not the blank space
    /// past the end of a short line. Web view text answers from its
    /// measured runs, as its I-beam does.
    fn over_glyphs(&self, position: Point<Pixels>, window: &Window) -> bool {
        if self.is_object() {
            return false;
        }
        if let Lines::Snapshot(layout) = &self.lines {
            return layout.hit(position, true).is_some();
        }
        let count = self.line_count();
        if count == 0 || position.y < self.bounds.top() || position.y >= self.bounds.bottom() {
            return false;
        }
        let line = self.line_at(position.y);
        if self.line_range(line).is_empty() {
            return false;
        }
        let (shaped, origin) = self.shape(line, window);
        position.x >= origin.x && position.x <= origin.x + shaped.layout().width
    }

    /// The caret and the character under `position`. Above the leaf is its
    /// start and below it its end.
    fn hit(&self, position: Point<Pixels>, window: &Window) -> LineHit {
        if self.is_object() {
            return LineHit { caret: 0, under: 0 };
        }
        if let Lines::Snapshot(layout) = &self.lines {
            return layout
                .hit(position, false)
                .unwrap_or(LineHit { caret: 0, under: 0 });
        }
        let count = self.line_count();
        if count == 0 || position.y < self.bounds.top() {
            return LineHit { caret: 0, under: 0 };
        }
        if position.y >= self.bounds.bottom() {
            let len = self.text.len();
            let under = self.text[..len]
                .char_indices()
                .next_back()
                .map_or(0, |(at, _)| at);
            return LineHit { caret: len, under };
        }
        let line = self.line_at(position.y);
        let range = self.line_range(line);
        if range.is_empty() {
            return LineHit {
                caret: range.start,
                under: range.start,
            };
        }
        let (shaped, origin) = self.shape(line, window);
        let source = &self.text[range.clone()];
        let hit = hit_line(
            shaped.layout(),
            shaped.text(),
            position.x - origin.x,
            self.rtl(),
        );
        let snap = |visible: usize| {
            let byte = if matches!(self.lines, Lines::Header { .. }) {
                visible.min(source.len())
            } else {
                source_offset(source, visible)
            };
            range.start + grapheme_floor(source, byte)
        };
        let under = snap(hit.under)
            .min(range.end.saturating_sub(1))
            .max(range.start);
        LineHit {
            caret: snap(hit.caret),
            under: floor_char(&self.text, under),
        }
    }

    fn paragraph_at(&self, offset: usize) -> Range<usize> {
        match &self.lines {
            Lines::Snapshot(layout) => layout.paragraph_at(offset),
            _ => paragraph_at(&self.text, offset),
        }
    }

    fn word_at(&self, offset: usize) -> Range<usize> {
        match &self.lines {
            Lines::Snapshot(layout) => layout.map.word_at(offset),
            _ => word_at(&self.text, offset),
        }
    }

    fn on_text(&self, position: Point<Pixels>, window: &Window) -> bool {
        let hovered = self
            .hitbox
            .as_ref()
            .is_some_and(|hitbox| hitbox.is_hovered(window));
        hovered
            && match &self.lines {
                Lines::Snapshot(layout) => layout.hit(position, true).is_some(),
                _ => true,
            }
    }
}

pub(super) fn pre_row(
    window: &Window,
    row: &str,
    font: &gpui::Font,
    font_size: Pixels,
    color: Option<gpui::Hsla>,
) -> gpui::ShapedLine {
    let run = TextRun {
        len: row.len(),
        font: font.clone(),
        color: color.unwrap_or_default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window.text_system().shape_line(
        SharedString::from(row.replace('\t', " ")),
        font_size,
        &[run],
        None,
    )
}

/// A leaf's element id, hashed: the same text element from frame to frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct LeafId(u64);

impl LeafId {
    fn of(id: &GlobalElementId, version: Option<u64>) -> Self {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        id.hash(&mut hasher);
        version.hash(&mut hasher);
        Self(hasher.finish())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TextPoint {
    leaf: LeafId,
    offset: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unit {
    Char,
    Word,
    Paragraph,
    /// Whole source lines, as Vim's `V` takes them: up to hard breaks and
    /// element ends, not where the window wraps.
    Line,
    Block,
}

#[derive(Clone, Debug)]
struct Selection {
    /// Where it started, widened to the word or paragraph a double or
    /// triple click picked.
    anchor: (TextPoint, TextPoint),
    head: TextPoint,
    unit: Unit,
    /// The character at the far end is selected too, as a keyboard
    /// cursor sits on a character: vim's visual mode.
    inclusive: bool,
    /// A block drawn with `$` runs to the end of each of its rows.
    block_to_end: bool,
    /// Exact corner edges after `O`, relative to each corner's current glyph.
    block_edges: [Option<CornerEdges>; 2],
}

impl Selection {
    fn includes_images(&self) -> bool {
        self.inclusive || matches!(self.unit, Unit::Line | Unit::Block)
    }
}

/// Leaf indices and offsets of a selection's ends this frame.
type Span = ((usize, usize), (usize, usize));

#[derive(Clone, Copy)]
enum TableCellTarget {
    Slot((u32, u32), Bounds<Pixels>),
    Source((u32, u32, u32)),
}

impl TableCellTarget {
    fn matches(self, leaf: &Leaf) -> bool {
        match self {
            Self::Slot(id, bounds) => {
                leaf.ctx
                    .cell
                    .is_some_and(|(table, row, _)| (table, row) == id)
                    && bounds.intersects(&leaf.bounds)
            }
            Self::Source(cell) => leaf.ctx.cell == Some(cell),
        }
    }
}

struct Press {
    origin: Point<Pixels>,
    dragging: bool,
    group: Option<SharedString>,
    /// Where in the text it was pressed: only a press on text can start a
    /// drag, and it starts there even if the text scrolls first.
    anchor: Option<TextPoint>,
    gap: Option<GapPress>,
    block: bool,
}

/// The edges of the gap, with the anchor fixed after the first exit.
struct GapPress {
    above: TextPoint,
    below: TextPoint,
    anchored: bool,
}

struct NonText {
    bounds: Bounds<Pixels>,
    /// Index of the following text leaf in document order.
    next_leaf: usize,
}

/// The right-click menu: where it opened, and its fade once drawn.
struct Menu {
    target: MenuTarget,
    fade: Option<Transition>,
    drawn: bool,
    /// The row under the pointer.
    hovered: Option<usize>,
}

#[derive(Clone)]
pub(crate) struct MenuTarget {
    pub at: Point<Pixels>,
    pub has_text: bool,
    pub link: Option<Arc<str>>,
    /// The person or subject under the pointer, to copy whole.
    pub copy: Option<CopyTarget>,
}

/// What the inbox draws of the menu this frame.
pub(crate) struct MenuFrame {
    pub open: Option<(MenuTarget, f32)>,
    pub leaving: Option<(MenuTarget, f32)>,
    pub animating: bool,
}

#[derive(Default)]
struct State {
    leaves: Vec<Leaf>,
    table_rows: Vec<TableRowBounds>,
    link_hitboxes: Vec<(Hitbox, Arc<str>)>,
    non_text: Vec<NonText>,
    index: std::collections::HashMap<LeafId, usize>,
    /// The last frame drew the reader: its leaves are what is on screen.
    scoped: bool,
    /// The reader's scroll offset when the leaves were drawn.
    drawn_offset: Option<Pixels>,
    /// Rows a page treats like lines of text, such as a folded quote.
    page_rows: Vec<Bounds<Pixels>>,
    current: Option<Selection>,
    current_span: Option<Span>,
    current_block: Option<Block>,
    arriving: Option<Transition>,
    leaving: Option<(Selection, f32, Transition)>,
    leaving_span: Option<Span>,
    leaving_block: Option<Block>,
    /// The selection changed since the last frame: start its fade there,
    /// on the motion clock.
    arrive: bool,
    leave: Option<(Selection, f32, Option<Block>)>,
    press: Option<Press>,
    pointer: Option<Point<Pixels>>,
    menu: Option<Menu>,
    menu_leaving: Option<(MenuTarget, f32, Option<Transition>)>,
    /// Copy buttons beside people and the subject.
    copy: copy::CopyButtons,
    /// Keyboard visual mode, while on.
    visual: Option<visual::Visual>,
    /// The selection visual mode last left, for `gv`.
    last_visual: Option<visual::LastVisual>,
    /// Where Vim's cursor would be outside visual mode: where `v` starts
    /// while it is in view. Leaving visual mode, a yank or a click sets it.
    cursor: Option<TextPoint>,
    /// The last `f`, `F`, `t` or `T`, for `;` and `,`.
    last_find: Option<visual::Find>,
    /// `v` before the reader drew: start in this message once it is drawn,
    /// and the frames waited for it.
    visual_request: Option<(SharedString, u8, visual::VisualStart)>,
    /// A `v`, `V` or `gv` found nothing to select once its message was
    /// drawn.
    visual_missed: Option<visual::VisualStart>,
    /// A `v` started once its message was drawn: its line wants revealing.
    visual_reveal: bool,
    now: Option<Instant>,
    motion: Option<Motion>,
    color: u32,
    /// Visual mode's mark on the head.
    head_color: u32,
}

/// How far a text element's I-beam reaches into the space around it:
/// a little over half a paragraph gap, so the bands of neighbouring
/// paragraphs meet and the pointer stays an I-beam across a
/// sweep from one paragraph to the next.
const CURSOR_BAND_PX: f32 = 14.;

/// Where a text element at `bounds` shows the I-beam.
pub(super) fn cursor_band(bounds: Bounds<Pixels>) -> Bounds<Pixels> {
    Bounds {
        origin: point(bounds.left(), bounds.top() - px(CURSOR_BAND_PX)),
        size: size(
            bounds.size.width,
            bounds.size.height + px(2. * CURSOR_BAND_PX),
        ),
    }
}

/// The width of visual mode's mark on the head.
const HEAD_BAR_PX: f32 = 2.;

/// Frames a `v` waits for its message's text before it counts as a miss.
const VISUAL_WAIT_FRAMES: u8 = 3;

thread_local! {
    static ACTIVE: RefCell<Option<(ReaderSelection, Option<SharedString>)>> =
        const { RefCell::new(None) };
    /// Set when the latest press dragged or extended a selection, so a
    /// control under that press does not activate on release.
    static DRAGGED: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn selection_consumed_click() -> bool {
    DRAGGED.get()
}

/// Whether a link click is the end of a selection drag or a double click,
/// which selects instead of opening the link again.
pub(super) fn swallows_click(click_count: usize) -> bool {
    click_count > 1 || selection_consumed_click()
}

/// The reader's selection, shared by the inbox and the elements that draw
/// the conversation.
#[derive(Clone, Default)]
pub(crate) struct ReaderSelection(Rc<RefCell<State>>);

impl ReaderSelection {
    /// Whether the pointer is on selectable recipient text in this message.
    pub(crate) fn on_recipient(
        &self,
        message: &str,
        position: Point<Pixels>,
        window: &Window,
    ) -> bool {
        let state = self.0.borrow();
        state.leaf_at(position, window).is_some_and(|at| {
            let leaf = &state.leaves[at];
            leaf.is_recipient() && leaf.group.as_ref().map(SharedString::as_str) == Some(message)
        })
    }

    /// The sender and address remain selectable when the header gets a click.
    pub(crate) fn on_sender(
        &self,
        message: &str,
        position: Point<Pixels>,
        window: &Window,
    ) -> bool {
        let state = self.0.borrow();
        state.leaf_at(position, window).is_some_and(|at| {
            let leaf = &state.leaves[at];
            matches!(
                leaf.ctx.header,
                Some(HeaderPart::Sender | HeaderPart::SenderAddress)
            ) && leaf.group.as_ref().map(SharedString::as_str) == Some(message)
        })
    }

    /// A frame starts. While the frame before it drew no reader (search or
    /// a narrow list took its place, a pane is swapping), its selection can
    /// be neither copied nor acted on, and a menu on it closes. The
    /// selection stays, to show again with its text, and a press in
    /// progress still ends with its release.
    pub(crate) fn frame_started(&self) {
        let mut state = self.0.borrow_mut();
        if !state.scoped {
            state.menu = None;
            state.menu_leaving = None;
            // Copy buttons belong to drawn text, and a hidden reader must
            // not keep frames coming for them.
            state.copy.reset();
        }
        state.scoped = false;
    }

    /// The line of reader text that window Y `y` cuts through, with the
    /// reader scrolled to `offset` instead of where the last frame drew it:
    /// its top and bottom there. A row such as a folded quote counts as a
    /// line. None between lines, or before the reader is drawn.
    pub(crate) fn line_cut_at(&self, y: Pixels, offset: Pixels) -> Option<(Pixels, Pixels)> {
        self.boxes_near(y, px(0.), offset)
            .0
            .into_iter()
            .find(|(top, bottom)| *top < y - px(0.5) && *bottom > y + px(0.5))
    }

    /// The lines of reader text within `reach` of window Y `y`, with the
    /// reader scrolled to `offset`, as [`Self::line_cut_at`] counts them,
    /// and each message header whole: their tops and bottoms there.
    pub(crate) fn lines_near(
        &self,
        y: Pixels,
        reach: Pixels,
        offset: Pixels,
    ) -> Vec<(Pixels, Pixels)> {
        let (mut lines, headers) = self.boxes_near(y, reach, offset);
        lines.extend(headers);
        lines
    }

    /// Each message header within `reach` of window Y `y`, from its sender
    /// line to its last recipient line, with the reader at `offset`.
    pub(crate) fn headers_near(
        &self,
        y: Pixels,
        reach: Pixels,
        offset: Pixels,
    ) -> Vec<(Pixels, Pixels)> {
        self.boxes_near(y, reach, offset).1
    }

    /// Rows such as a folded quote within `reach` of window Y `y`, with the
    /// reader at `offset`: their tops and bottoms there.
    pub(crate) fn page_rows_near(
        &self,
        y: Pixels,
        reach: Pixels,
        offset: Pixels,
    ) -> Vec<(Pixels, Pixels)> {
        let state = self.0.borrow();
        let Some(drawn) = state.drawn_offset else {
            return Vec::new();
        };
        let shift = offset - drawn;
        state
            .page_rows
            .iter()
            .map(|row| (row.top() + shift, row.bottom() + shift))
            .filter(|(top, bottom)| *bottom > y - reach && *top < y + reach)
            .collect()
    }

    /// Lines and rows near `y`, and message headers near it.
    #[allow(clippy::type_complexity)]
    fn boxes_near(
        &self,
        y: Pixels,
        reach: Pixels,
        offset: Pixels,
    ) -> (Vec<(Pixels, Pixels)>, Vec<(Pixels, Pixels)>) {
        let state = self.0.borrow();
        let Some(drawn) = state.drawn_offset else {
            return (Vec::new(), Vec::new());
        };
        let shift = offset - drawn;
        let (from, to) = (y - reach - shift, y + reach - shift);
        let near = |top: Pixels, bottom: Pixels| bottom > from && top < to;
        let mut lines = Vec::new();
        // A message's sender and recipient lines, from the first to the last.
        let mut headers: Vec<(Option<&SharedString>, Pixels, Pixels)> = Vec::new();
        for leaf in state.leaves.iter().filter(|leaf| !leaf.pinned()) {
            match leaf.lines {
                Lines::Mail { .. } | Lines::Pre { .. } => {
                    if !near(leaf.bounds.top(), leaf.bounds.bottom()) {
                        continue;
                    }
                    for line in leaf.line_at(from.max(leaf.bounds.top()))..=leaf.line_at(to) {
                        lines.push((leaf.line_top(line) + shift, leaf.line_bottom(line) + shift));
                    }
                }
                Lines::Header { .. } => {
                    let (top, bottom) = (leaf.bounds.top(), leaf.bounds.bottom());
                    if near(top, bottom) {
                        lines.push((top + shift, bottom + shift));
                    }
                    match headers
                        .iter_mut()
                        .find(|(group, ..)| *group == leaf.group.as_ref())
                    {
                        Some((_, first, last)) => {
                            *first = (*first).min(top);
                            *last = (*last).max(bottom);
                        }
                        None => headers.push((leaf.group.as_ref(), top, bottom)),
                    }
                }
                Lines::Snapshot(_) | Lines::Object(_) => {}
            }
        }
        lines.extend(
            state
                .page_rows
                .iter()
                .map(|row| (row.top(), row.bottom()))
                .filter(|(top, bottom)| near(*top, *bottom))
                .map(|(top, bottom)| (top + shift, bottom + shift)),
        );
        let headers = headers
            .into_iter()
            .filter(|(_, top, bottom)| near(*top, *bottom))
            .map(|(_, top, bottom)| (top + shift, bottom + shift))
            .collect();
        (lines, headers)
    }

    /// The selected text, as it would be copied.
    pub(crate) fn text(&self) -> Option<String> {
        let whole_line = self
            .0
            .borrow()
            .current
            .as_ref()
            .is_some_and(|selection| matches!(selection.unit, Unit::Line | Unit::Paragraph));
        self.with_pieces(
            |pieces| {
                let text = if whole_line {
                    copy_text(pieces, true)
                } else {
                    plain_text(pieces)
                };
                (!text.is_empty()).then_some(text)
            },
            Block::text,
        )
        .flatten()
    }

    /// Use the reading-order span or the block's geometry.
    fn with_pieces<R>(
        &self,
        span: impl FnOnce(&[Piece]) -> R,
        block: impl FnOnce(&Block, &State) -> R,
    ) -> Option<R> {
        let state = self.0.borrow();
        let selection = state.current.as_ref()?;
        if selection.unit == Unit::Block {
            return Some(block(state.block_now()?, &state));
        }
        let ((first, start), (last, end)) = state.span_now()?;
        if (first, start) == (last, end) {
            return None;
        }
        let mut pieces = Vec::new();
        let group = &state.leaves[first].group;
        for (at, leaf) in state.leaves.iter().enumerate().take(last + 1).skip(first) {
            // The pinned subject can precede other messages before the
            // card it belongs to. Copy only leaves of its own message.
            if &leaf.group != group {
                continue;
            }
            let from = if at == first { start } else { 0 };
            let to = if at == last { end } else { leaf.text.len() };
            match &leaf.lines {
                Lines::Snapshot(layout) => pieces.extend(layout.pieces(from..to)),
                Lines::Object(alt)
                    if !selection.includes_images() || alt.is_empty() || from == to => {}
                _ => pieces.push(leaf.copy_piece(from..to)),
            }
        }
        Some(span(&pieces))
    }

    /// The selection to quote, with its original depth per line.
    #[cfg(test)]
    pub(crate) fn reply_lines(&self) -> Option<Vec<QuoteLine>> {
        self.with_pieces(|pieces| selection_lines(pieces, true), Block::quote)
    }

    pub(crate) fn reply_excerpt(&self) -> Option<(Vec<QuoteLine>, Vec<QuoteBlock>)> {
        self.with_pieces(
            |pieces| {
                let quoted =
                    |piece: &Piece<'_>| !piece.ctx.omit_from_quote && !piece.range.is_empty();
                let filtered;
                let pieces = if pieces.iter().any(|piece| !quoted(piece)) {
                    filtered = pieces
                        .iter()
                        .filter(|piece| quoted(piece))
                        .cloned()
                        .collect::<Vec<_>>();
                    &filtered
                } else {
                    pieces
                };
                (selection_lines(pieces, true), selection_blocks(pieces))
            },
            |block, state| (block.quote(state), Vec::new()),
        )
        .filter(|(lines, _)| lines.iter().any(|line| !line.text.trim().is_empty()))
    }

    #[cfg(test)]
    fn reply_text(&self) -> Option<String> {
        self.reply_lines().map(|lines| {
            if lines.iter().all(|line| line.text.trim().is_empty()) {
                String::new()
            } else {
                quote_lines_text(&lines)
            }
        })
    }

    /// A selection is showing in the reader: not an empty drag.
    pub(crate) fn is_active(&self) -> bool {
        let state = self.0.borrow();
        state.scoped && state.current_span.is_some_and(|(start, end)| start != end)
    }

    /// Clear the selection; its highlight fades out.
    pub(crate) fn clear(&self) {
        let mut state = self.0.borrow_mut();
        state.close_menu();
        state.clear();
    }

    pub(crate) fn menu_open(&self) -> bool {
        let state = self.0.borrow();
        state.scoped && state.menu.is_some()
    }

    /// The context menu as it shows at `now` on the motion clock. Its fade
    /// starts on the first frame that draws it.
    pub(crate) fn menu_frame(&self, now: Instant, motion: Motion) -> MenuFrame {
        let mut state = self.0.borrow_mut();
        if let Some(menu) = state.menu.as_mut()
            && !menu.drawn
        {
            menu.drawn = true;
            menu.fade = motion.start(motion::QUICK, now);
        }
        if let Some((_, _, fade)) = state.menu_leaving.as_mut()
            && fade.is_none()
        {
            *fade = motion.start(motion::FADE, now);
        }
        if state
            .menu_leaving
            .as_ref()
            .is_some_and(|(_, _, fade)| fade.is_none_or(|fade| !fade.running(now)))
        {
            state.menu_leaving = None;
        }
        let open = state.menu.as_ref().map(|menu| {
            (
                menu.target.clone(),
                motion::progress(menu.fade.as_ref(), now),
            )
        });
        let leaving = state
            .menu_leaving
            .as_ref()
            .and_then(|(target, shown, fade)| {
                Some((target.clone(), shown * fade.as_ref()?.remaining(now)))
            });
        let animating = open.as_ref().is_some_and(|(_, alpha)| *alpha < 1.) || leaving.is_some();
        MenuFrame {
            open,
            leaving,
            animating,
        }
    }

    /// Let go of everything at once: another thread opened.
    pub(crate) fn reset(&self) {
        let mut state = self.0.borrow_mut();
        state.current = None;
        state.current_span = None;
        state.current_block = None;
        state.arriving = None;
        state.arrive = false;
        state.leaving = None;
        state.leaving_span = None;
        state.leaving_block = None;
        state.leave = None;
        state.press = None;
        state.menu = None;
        state.menu_leaving = None;
        state.copy.reset();
        state.visual = None;
        state.last_visual = None;
        state.cursor = None;
        state.visual_request = None;
        state.visual_missed = None;
        state.visual_reveal = false;
    }

    /// Drop the context menu at once: something now covers it.
    pub(crate) fn dismiss_menu(&self) {
        let mut state = self.0.borrow_mut();
        state.menu = None;
        state.menu_leaving = None;
    }

    /// A highlight or the menu is fading in or out, or is about to: the
    /// inbox keeps drawing frames and its motion clock running.
    pub(crate) fn animating(&self, now: Instant) -> bool {
        let state = self.0.borrow();
        state.arrive
            || state.leave.is_some()
            || state.arriving.is_some_and(|fade| fade.running(now))
            || state
                .leaving
                .as_ref()
                .is_some_and(|(_, _, fade)| fade.running(now))
            || state
                .menu
                .as_ref()
                .is_some_and(|menu| !menu.drawn || menu.fade.is_some_and(|fade| fade.running(now)))
            || state
                .menu_leaving
                .as_ref()
                .is_some_and(|(_, _, fade)| fade.is_none_or(|fade| fade.running(now)))
            || state.copy.animating(now)
    }

    /// The menu row under the pointer.
    pub(crate) fn menu_hovered(&self) -> Option<usize> {
        self.0.borrow().menu.as_ref().and_then(|menu| menu.hovered)
    }

    /// The pointer entered (or left) menu row `row`.
    pub(crate) fn set_menu_hovered(&self, row: usize, hovered: bool) {
        if let Some(menu) = self.0.borrow_mut().menu.as_mut() {
            if hovered {
                menu.hovered = Some(row);
            } else if menu.hovered == Some(row) {
                menu.hovered = None;
            }
        }
    }

    /// The message the selection is in, by id, as of the last frame's
    /// leaves: it holds while the next frame renders, as the menu does.
    pub(crate) fn group(&self) -> Option<SharedString> {
        let state = self.0.borrow();
        let ((first, _), _) = state
            .current
            .as_ref()
            .and_then(|current| state.span_of(current))?;
        state.leaves[first].group.clone()
    }

    pub(crate) fn has_group(&self, group: &str) -> bool {
        let state = self.0.borrow();
        state.scoped
            && state
                .leaves
                .iter()
                .any(|leaf| leaf.group.as_ref().map(SharedString::as_str) == Some(group))
    }

    /// Close the context menu; it fades out.
    pub(crate) fn close_menu(&self) {
        self.0.borrow_mut().close_menu();
    }

    /// The copy button on screen, and where.
    #[cfg(test)]
    pub(crate) fn copy_button(&self) -> Option<(CopyTarget, Bounds<Pixels>)> {
        self.0.borrow().copy.shown()
    }

    /// What the open menu offers to copy whole.
    #[cfg(test)]
    pub(crate) fn menu_copy_target(&self) -> Option<CopyTarget> {
        self.0.borrow().menu.as_ref()?.target.copy.clone()
    }

    #[cfg(test)]
    pub(crate) fn leaf_texts(&self) -> Vec<String> {
        self.0
            .borrow()
            .leaves
            .iter()
            .filter(|leaf| !leaf.is_object())
            .map(|leaf| leaf.text.to_string())
            .collect()
    }
}

#[cfg(test)]
impl ReaderSelection {
    pub(crate) fn point_in_text(
        &self,
        text: &str,
        offset: usize,
        window: &Window,
    ) -> Option<Point<Pixels>> {
        self.nth_point_in_text(text, 0, offset, window)
    }

    /// [`Self::point_in_text`] in the `nth` leaf drawing `text`.
    pub(crate) fn nth_point_in_text(
        &self,
        text: &str,
        nth: usize,
        offset: usize,
        window: &Window,
    ) -> Option<Point<Pixels>> {
        let state = self.0.borrow();
        let leaf = state
            .leaves
            .iter()
            .filter(|leaf| !leaf.is_object() && leaf.text.as_str() == text)
            .nth(nth)?;
        let (row, range) = leaf.line_of(offset);
        let (shaped, origin) = leaf.shape(row, window);
        let x = shaped.layout().x_for_index(offset - range.start);
        Some(point(origin.x + x, leaf.line_centre(row)))
    }
}

impl State {
    fn close_menu(&mut self) {
        if let Some(menu) = self.menu.take() {
            let shown = self
                .now
                .map_or(1., |now| motion::progress(menu.fade.as_ref(), now));
            self.menu_leaving = Some((menu.target, shown, None));
        }
    }

    fn resolve(&self, point: &TextPoint) -> Option<(usize, usize)> {
        let at = *self.index.get(&point.leaf)?;
        let len = self.leaves[at].text.len();
        let mut offset = point.offset.min(len);
        while !self.leaves[at].text.is_char_boundary(offset) {
            offset -= 1;
        }
        Some((at, offset))
    }

    fn span_of(&self, selection: &Selection) -> Option<Span> {
        let a0 = self.resolve(&selection.anchor.0)?;
        let a1 = self.resolve(&selection.anchor.1)?;
        let head = self.resolve(&selection.head)?;
        let group = &self.leaves[a0.0].group;
        if self.leaves[a1.0].group != *group || self.leaves[head.0].group != *group {
            return None;
        }
        // Whole lines: from the line at one end to the line at the other,
        // whichever way round and wherever in their lines the ends are.
        if selection.unit == Unit::Line {
            let (first, last) = (a0.min(head), a1.max(head));
            let (first_at, mut start) = self.widen(first, Unit::Line, true);
            let (last_at, mut end) = self.widen(last, Unit::Line, false);
            // A blank last line is its hard break, as Vim yanks it. At the
            // end of the text it has none: alone, it takes the one before.
            if self.leaves[last.0].source_line(last.1).is_empty() {
                if end < self.leaves[last.0].text.len() {
                    end += 1;
                } else if (first.0, start) == (last.0, end) {
                    start = start.saturating_sub(1);
                }
            }
            return Some(((first_at, start), (last_at, end)));
        }
        let (start, (last, end)) = if head < a0 {
            (self.widen(head, selection.unit, true), a1)
        } else if head > a1 {
            (a0, self.widen(head, selection.unit, false))
        } else {
            (a0, a1)
        };
        let end = if selection.inclusive {
            visual::next_grapheme(&self.leaves[last].text, end)
        } else {
            end
        };
        Some((start, (last, end)))
    }

    fn has_text(&self) -> bool {
        self.span_now().is_some_and(|(start, end)| start != end)
    }

    /// The span as of the last frame's leaves, for copying between frames.
    fn span_now(&self) -> Option<Span> {
        if !self.scoped {
            return None;
        }
        self.span_of(self.current.as_ref()?)
    }

    /// A point moved out to the start or end of its word or paragraph.
    fn widen(&self, (at, offset): (usize, usize), unit: Unit, start: bool) -> (usize, usize) {
        let leaf = &self.leaves[at];
        let text = &leaf.text;
        if matches!(unit, Unit::Line | Unit::Paragraph)
            && let Some(header) = leaf.ctx.header
        {
            let same = |other: &Leaf| {
                other.group == leaf.group
                    && other.ctx.header.map(HeaderPart::field) == Some(header.field())
            };
            let edge = if start {
                self.leaves[..at]
                    .iter()
                    .rposition(|other| !same(other))
                    .map_or(0, |edge| edge + 1)
            } else {
                at + self.leaves[at + 1..]
                    .iter()
                    .take_while(|other| same(other))
                    .count()
            };
            return (
                edge,
                if start {
                    0
                } else {
                    self.leaves[edge].text.len()
                },
            );
        }
        let range = match unit {
            Unit::Char | Unit::Block => return (at, offset),
            Unit::Word => {
                let probe = if start {
                    offset
                } else {
                    offset.saturating_sub(1)
                };
                self.leaves[at].word_at(floor_char(text, probe))
            }
            Unit::Paragraph => self.leaves[at].paragraph_at(offset),
            Unit::Line => self.leaves[at].source_line(offset),
        };
        (at, if start { range.start } else { range.end })
    }

    fn point(&self, at: usize, offset: usize) -> TextPoint {
        TextPoint {
            leaf: self.leaves[at].id,
            offset,
        }
    }

    /// The leaf nearest `position`, in `group` when given.
    fn nearest(
        &self,
        position: Point<Pixels>,
        group: Option<&SharedString>,
        keyed: bool,
        cell: Option<TableCellTarget>,
    ) -> Option<usize> {
        // How far `at` is outside `near..far`.
        let distance = |at: Pixels, near: Pixels, far: Pixels| {
            if at < near {
                near - at
            } else if at >= far {
                at - far
            } else {
                px(0.)
            }
        };
        self.leaves
            .iter()
            .enumerate()
            .filter(|(_, leaf)| {
                if leaf.is_object() {
                    return false;
                }
                if keyed {
                    leaf.keyed() && leaf.group.as_ref() == group
                } else {
                    group.is_none_or(|group| leaf.group.as_ref() == Some(group))
                }
            })
            .min_by(|(_, a), (_, b)| {
                let key = |leaf: &Leaf| {
                    let bounds = &leaf.bounds;
                    (
                        cell.is_some_and(|cell| !cell.matches(leaf)),
                        distance(position.y, bounds.top(), bounds.bottom()),
                        distance(position.x, bounds.left(), bounds.right()),
                    )
                };
                let (a_other, ay, ax) = key(a);
                let (b_other, by, bx) = key(b);
                a_other
                    .cmp(&b_other)
                    .then(f32::from(ay).total_cmp(&f32::from(by)))
                    .then(f32::from(ax).total_cmp(&f32::from(bx)))
            })
            .map(|(at, _)| at)
    }

    /// The leaf under the pointer, if any: only the part of it that shows,
    /// not text clipped away or covered by something drawn over it.
    fn leaf_at(&self, position: Point<Pixels>, window: &Window) -> Option<usize> {
        self.leaves
            .iter()
            .position(|leaf| leaf.on_text(position, window))
    }

    fn hit(
        &self,
        position: Point<Pixels>,
        group: Option<&SharedString>,
        keyed: bool,
        window: &Window,
    ) -> Option<(usize, LineHit)> {
        self.hit_preferring_cell(position, group, keyed, None, window)
    }

    fn hit_preferring_cell(
        &self,
        position: Point<Pixels>,
        group: Option<&SharedString>,
        keyed: bool,
        cell: Option<TableCellTarget>,
        window: &Window,
    ) -> Option<(usize, LineHit)> {
        // A pinned subject can sit over the geometry of a scrolled-out
        // line. Its visible hitbox takes precedence over that geometry.
        let title_hit = self.leaves.first().is_some_and(|leaf| {
            leaf.pinned()
                && group.is_none_or(|group| leaf.group.as_ref() == Some(group))
                && leaf.on_text(position, window)
        });
        let at = if title_hit {
            0
        } else {
            self.nearest(position, group, keyed, cell)?
        };
        Some((at, self.leaves[at].hit(position, window)))
    }

    fn clear(&mut self) {
        if let Some(current) = self.current.take() {
            let shown = self
                .arriving
                .as_ref()
                .zip(self.now)
                .map_or(1., |(fade, now)| fade.progress(now));
            self.leave = Some((current, shown, self.current_block.take()));
        }
        self.arriving = None;
        self.current_span = None;
    }

    fn select(&mut self, selection: Selection) {
        if self.current.is_none() {
            self.arrive = true;
        }
        self.current = Some(selection);
    }

    fn press(&mut self, event: &MouseDownEvent, window: &Window) {
        DRAGGED.set(false);
        self.close_menu();
        // Visual mode stays on through a press: a drag replaces its
        // selection and a plain click ends it, on release.
        self.pointer = Some(event.position);
        let block = self
            .visual
            .is_some_and(|visual| visual.kind == VisualKind::Block);
        let block_drag = block || event.modifiers.alt;
        // Shift-click extends within the selection's own message.
        if event.modifiers.shift
            && !event.modifiers.alt
            && let Some(span) = self.span_now()
        {
            let group = self.leaves[span.0.0].group.clone();
            let on_group = self
                .leaf_at(event.position, window)
                .is_some_and(|at| self.leaves[at].group == group);
            if on_group
                && let Some((at, hit)) = self.hit(event.position, group.as_ref(), false, window)
            {
                // Into web view text, which has no lines for the keys:
                // whole lines become characters and visual mode ends.
                let keyed = self.leaves[at].keyed();
                let block = keyed
                    && self
                        .current
                        .as_ref()
                        .is_some_and(|current| current.unit == Unit::Block);
                let head = self.point(at, if block { hit.under } else { hit.caret });
                if !keyed {
                    self.visual = None;
                } else if block && self.visual.is_some() {
                    self.visual = Some(visual::Visual::new(VisualKind::Block));
                }
                // The pointer sets a caret, not a character. A visual
                // selection's anchor is a character: before giving up
                // `inclusive`, the anchor becomes that character's range,
                // so a caret on either side of it keeps the character.
                let anchor = self
                    .current
                    .as_ref()
                    .filter(|current| current.unit == Unit::Char && current.inclusive)
                    .and_then(|current| self.resolve(&current.anchor.0))
                    .map(|(leaf, offset)| {
                        let after = visual::next_grapheme(&self.leaves[leaf].text, offset);
                        (self.point(leaf, offset), self.point(leaf, after))
                    });
                // Whole lines into web view text become characters: the
                // stationary end keeps its whole line, not just one point.
                let anchor_line = self
                    .current
                    .as_ref()
                    .filter(|current| !keyed && current.unit == Unit::Line)
                    .and_then(|current| self.resolve(&current.anchor.0))
                    .map(|(leaf, offset)| {
                        let start = self.widen((leaf, offset), Unit::Line, true);
                        let end = self.widen((leaf, offset), Unit::Line, false);
                        (self.point(start.0, start.1), self.point(end.0, end.1))
                    });
                if let Some(current) = self.current.as_mut() {
                    current.head = head;
                    current.block_edges[1] = None;
                    if let Some(line) = anchor_line {
                        current.unit = Unit::Char;
                        current.anchor = line;
                    }
                    if !keyed && current.unit == Unit::Block {
                        current.unit = Unit::Char;
                    }
                    current.block_to_end = false;
                    if current.unit == Unit::Char {
                        current.inclusive = false;
                    }
                    if let Some(anchor) = anchor {
                        current.anchor = anchor;
                    }
                }
                // The press belongs to the selection: a link under it stays shut.
                DRAGGED.set(true);
                self.press = Some(Press {
                    origin: event.position,
                    dragging: true,
                    group,
                    anchor: None,
                    gap: None,
                    block,
                });
                return;
            }
        }
        // Controls among the text (folds, files, buttons) are not text: a
        // gesture starts only on a text element.
        // In the gap between two paragraphs, where the pointer is already an
        // I-beam, a press is a drag waiting to start: a click or a double
        // click there selects nothing.
        let on_text = self.leaf_at(event.position, window);
        if on_text.is_none()
            && let Some((above, below)) = self.gap_at(event.position)
        {
            let upper = &self.leaves[above];
            let block = block_drag && upper.keyed() && self.leaves[below].keyed();
            let end = if block {
                visual::prev_grapheme(&upper.text, upper.text.len())
            } else {
                upper.text.len()
            };
            self.press = Some(Press {
                origin: event.position,
                dragging: false,
                group: self.leaves[above].group.clone(),
                anchor: Some(self.point(above, end)),
                gap: Some(GapPress {
                    above: self.point(above, end),
                    below: self.point(below, 0),
                    anchored: false,
                }),
                block,
            });
            return;
        }
        let Some(at) = on_text else {
            self.press = Some(Press {
                origin: event.position,
                dragging: false,
                group: None,
                anchor: None,
                gap: None,
                block: false,
            });
            return;
        };
        let leaf = &self.leaves[at];
        let hit = leaf.hit(event.position, window);
        let group = leaf.group.clone();
        // Each recipient click toggles its disclosure. Any press on its
        // text can still start a character drag.
        if event.click_count <= 1 || leaf.is_recipient() {
            let block = block_drag && leaf.keyed();
            self.press = Some(Press {
                origin: event.position,
                dragging: false,
                group,
                anchor: Some(self.point(at, if block { hit.under } else { hit.caret })),
                gap: None,
                block,
            });
            return;
        }
        let (unit, range) = if event.click_count == 2 {
            (Unit::Word, leaf.word_at(hit.under))
        } else {
            (Unit::Paragraph, leaf.paragraph_at(hit.under))
        };
        let (from, to) = if unit == Unit::Paragraph && leaf.ctx.header.is_some() {
            (
                self.widen((at, hit.under), unit, true),
                self.widen((at, hit.under), unit, false),
            )
        } else {
            ((at, range.start), (at, range.end))
        };
        let anchor = (self.point(from.0, from.1), self.point(to.0, to.1));
        self.clear_for_replacement();
        self.select(Selection {
            head: anchor.1.clone(),
            anchor,
            unit,
            inclusive: false,
            block_to_end: false,
            block_edges: [None; 2],
        });
        self.press = Some(Press {
            origin: event.position,
            dragging: true,
            group,
            anchor: None,
            gap: None,
            block: false,
        });
    }

    /// The two text elements of one message that `position` lies between,
    /// above and below, when the I-beam reaches across the gap: a gap
    /// between paragraphs, not the space beside an image or a control.
    fn gap_at(&self, position: Point<Pixels>) -> Option<(usize, usize)> {
        // The two bands of I-beam either side of a gap meet across it.
        let reach = px(2. * CURSOR_BAND_PX);
        let within_x =
            |bounds: Bounds<Pixels>| position.x >= bounds.left() && position.x <= bounds.right();
        let nearest = |above: bool| {
            (0..self.leaves.len())
                .filter(|&at| {
                    let leaf = &self.leaves[at];
                    let gap = if above {
                        position.y - leaf.bounds.bottom()
                    } else {
                        leaf.bounds.top() - position.y
                    };
                    leaf.keyed()
                        && !leaf.is_object()
                        && within_x(leaf.bounds)
                        && gap >= px(0.)
                        && gap <= reach
                })
                .min_by(|&a, &b| {
                    let gap = |at: usize| {
                        let bounds = self.leaves[at].bounds;
                        f32::from(if above {
                            position.y - bounds.bottom()
                        } else {
                            bounds.top() - position.y
                        })
                    };
                    gap(a).total_cmp(&gap(b))
                })
        };
        let (above, below) = (nearest(true)?, nearest(false)?);
        let gap = self.gap_bounds(above, below)?;
        if self
            .non_text
            .iter()
            .any(|item| item.bounds.intersects(&gap))
        {
            return None;
        }
        Some((above, below))
    }

    fn gap_bounds(&self, above: usize, below: usize) -> Option<Bounds<Pixels>> {
        let (upper, lower) = (self.leaves.get(above)?, self.leaves.get(below)?);
        let left = upper.bounds.left().max(lower.bounds.left());
        let right = upper.bounds.right().min(lower.bounds.right());
        let top = upper.bounds.bottom();
        let height = lower.bounds.top() - top;
        (upper.keyed()
            && lower.keyed()
            && upper.ctx.header.is_none()
            && lower.ctx.header.is_none()
            && upper.group == lower.group
            && right > left
            && height > px(0.)
            && height <= px(2. * CURSOR_BAND_PX))
        .then_some(Bounds {
            origin: point(left, top),
            size: size(right - left, height),
        })
    }

    /// Covered gaps should show the arrow in the space around the image.
    /// Use the adjacent leaves already laid out, without hitting glyphs.
    fn covered_gap_bands(&self) -> impl Iterator<Item = Bounds<Pixels>> + '_ {
        self.non_text
            .iter()
            .filter_map(|item| {
                let below =
                    (item.next_leaf..self.leaves.len()).find(|&at| !self.leaves[at].is_object())?;
                let above = (0..item.next_leaf).rfind(|&at| !self.leaves[at].is_object())?;
                let gap = self.gap_bounds(above, below)?;
                let covered = gap.intersect(&item.bounds);
                (!covered.is_empty()).then_some((gap, covered))
            })
            .flat_map(|(gap, covered)| {
                let (left, top, right, bottom) = (gap.left(), gap.top(), gap.right(), gap.bottom());
                [
                    (left, top, covered.left(), bottom),
                    (covered.right(), top, right, bottom),
                    (covered.left(), top, covered.right(), covered.top()),
                    (covered.left(), covered.bottom(), covered.right(), bottom),
                ]
                .into_iter()
                .filter_map(|(left, top, right, bottom)| {
                    (right > left && bottom > top).then_some(Bounds {
                        origin: point(left, top),
                        size: size(right - left, bottom - top),
                    })
                })
            })
    }

    /// Select the word under `position`, if it is over text.
    fn select_word_at(&mut self, position: Point<Pixels>, window: &Window) {
        let Some(at) = self.leaf_at(position, window) else {
            return;
        };
        if !self.leaves[at].over_glyphs(position, window) {
            return;
        }
        let hit = self.leaves[at].hit(position, window);
        // The leaf's own word: web view text has its own word map.
        let range = self.leaves[at].word_at(hit.under);
        // A word, not a space or the full stop past a line's end.
        if !self.leaves[at].text[range.clone()]
            .chars()
            .any(char::is_alphanumeric)
        {
            return;
        }
        let anchor = (self.point(at, range.start), self.point(at, range.end));
        self.clear_for_replacement();
        self.select(Selection {
            head: anchor.1.clone(),
            anchor,
            unit: Unit::Word,
            inclusive: false,
            block_to_end: false,
            block_edges: [None; 2],
        });
    }

    /// The old highlight fades out under the new one.
    fn clear_for_replacement(&mut self) {
        self.clear();
        self.arrive = true;
    }

    fn drag(&mut self, position: Point<Pixels>, window: &Window) -> bool {
        self.pointer = Some(position);
        let Some(press) = self.press.as_mut() else {
            return false;
        };
        let started = !press.dragging;
        if !press.dragging {
            const DRAG_THRESHOLD: f32 = 3.;
            let Some(start) = press.anchor.clone() else {
                return false;
            };
            if (position - press.origin).magnitude() as f32 <= DRAG_THRESHOLD {
                return false;
            }
            press.dragging = true;
            let block = press.block;
            DRAGGED.set(true);
            self.clear_for_replacement();
            self.select(Selection {
                anchor: (start.clone(), start.clone()),
                head: start,
                unit: if block { Unit::Block } else { Unit::Char },
                inclusive: block,
                block_to_end: false,
                block_edges: [None; 2],
            });
            if block {
                self.visual = Some(visual::Visual::new(VisualKind::Block));
            }
        }
        // A drag that just started redraws even before its head moves, so
        // a start at the reader's edge begins scrolling.
        self.follow_pointer(window)
            || (started && self.press.as_ref().is_some_and(|press| press.dragging))
    }

    /// Move the head of a dragged selection to the pointer, which may have
    /// stayed put while the text under it scrolled.
    fn follow_pointer(&mut self, window: &Window) -> bool {
        let (Some(press), Some(position)) = (self.press.as_ref(), self.pointer) else {
            return false;
        };
        if !press.dragging {
            return false;
        }
        let Some(selection) = self.current.as_ref() else {
            return false;
        };
        let gap = press.gap.as_ref().and_then(|gap| {
            let (upper, _) = self.resolve(&gap.above)?;
            let (lower, _) = self.resolve(&gap.below)?;
            Some((
                gap,
                self.leaves[upper].bounds,
                self.leaves[lower].bounds,
                lower,
            ))
        });
        // Returning to the gap empties the selection, without mistaking
        // text in a neighboring table cell for the original gap.
        let in_gap = gap.is_some_and(|(_, upper, lower, _)| {
            position.y > upper.bottom()
                && position.y < lower.top()
                && position.x >= upper.left().max(lower.left())
                && position.x <= upper.right().min(lower.right())
        });
        let cell = self.table_cell_at(position, press.group.as_ref());
        let (head, gap_anchor) = if in_gap {
            (selection.anchor.0.clone(), None)
        } else if let Some((at, hit)) =
            self.hit_preferring_cell(position, press.group.as_ref(), press.block, cell, window)
        {
            let anchor = gap
                .filter(|(gap, ..)| !gap.anchored)
                .map(|(gap, upper, lower, after)| {
                    if position.y <= upper.bottom() || (position.y < lower.top() && at < after) {
                        gap.above.clone()
                    } else {
                        gap.below.clone()
                    }
                });
            (
                self.point(at, if press.block { hit.under } else { hit.caret }),
                anchor,
            )
        } else {
            return false;
        };
        let current = self.current.as_mut().expect("dragging a selection");
        let changed = current.head != head || gap_anchor.is_some();
        current.head = head;
        current.block_edges[1] = None;
        if let Some(anchor) = gap_anchor {
            if let Some(gap) = self.press.as_mut().and_then(|press| press.gap.as_mut()) {
                gap.anchored = true;
            }
            current.anchor = (anchor.clone(), anchor);
            current.block_edges[0] = None;
        }
        changed
    }

    fn table_cell_at(
        &self,
        position: Point<Pixels>,
        group: Option<&SharedString>,
    ) -> Option<TableCellTarget> {
        self.table_rows.iter().find_map(|row| {
            let local = position - row.offset;
            if row.group.as_ref() != group || !row.bounds.contains(&local) {
                return None;
            }
            let slot = row.cells.iter().position(|cell| cell.contains(&local))?;
            if let Some(origin) = row
                .continuations
                .as_deref()
                .and_then(|origins| origins.iter().find(|origin| origin.slot == slot))
            {
                return Some(TableCellTarget::Source((
                    row.id.0,
                    origin.row,
                    origin.column,
                )));
            }
            let mut cell = row.cells[slot];
            cell.origin += row.offset;
            Some(TableCellTarget::Slot(row.id, cell))
        })
    }

    /// The press ended: returns the selection to put on the primary
    /// clipboard when it made or extended one.
    fn release(&mut self) -> bool {
        let Some(press) = self.press.take() else {
            return false;
        };
        if press.dragging {
            // A drag into web view text leaves visual mode: it has no lines
            // for the keys to walk. The selection stays.
            if self.visual.is_some() && !self.adopt_visual() {
                self.visual = None;
            }
            // The cursor goes where the drag ended, as Vim's does.
            self.cursor = self.current.as_ref().map(|current| current.head.clone());
            return true;
        }
        // A click puts the cursor there, as in Vim. It leaves visual mode,
        // and `gv` brings its selection back.
        // A press in the gap between paragraphs is on no character.
        if press.anchor.is_some() && press.gap.is_none() {
            self.cursor = press.anchor.clone();
        }
        self.remember_visual();
        self.clear();
        self.visual = None;
        false
    }

    fn begin_frame(&mut self, now: Instant, motion: Motion, (color, head_color): (u32, u32)) {
        self.leaves.clear();
        self.table_rows.clear();
        self.link_hitboxes.clear();
        self.non_text.clear();
        self.index.clear();
        self.copy.begin_frame();
        self.scoped = true;
        self.drawn_offset = None;
        self.page_rows.clear();
        self.now = Some(now);
        self.motion = Some(motion);
        self.color = color;
        self.head_color = head_color;
        if std::mem::take(&mut self.arrive) {
            self.arriving = motion.start(motion::QUICK, now);
        }
        if let Some((selection, shown, block)) = self.leave.take() {
            self.leaving = motion
                .start(motion::FADE, now)
                .map(|fade| (selection, shown, fade));
            self.leaving_block = block;
        }
        if self.arriving.is_some_and(|fade| !fade.running(now)) {
            self.arriving = None;
        }
        if self
            .leaving
            .as_ref()
            .is_some_and(|(_, _, fade)| !fade.running(now))
        {
            self.leaving = None;
        }
    }

    /// After the leaves registered: find the selection's ends among them.
    /// A selection whose text is no longer drawn is gone.
    fn settle(&mut self, window: &mut Window, viewport: Bounds<Pixels>) {
        self.follow_pointer(window);
        self.current_span = self
            .current
            .as_ref()
            .and_then(|current| self.span_of(current));
        // A collapsed or replaced card can take the menu's target away.
        // A link-only menu belongs at the link where it was opened.
        let menu_lost = self.menu.as_ref().is_some_and(|menu| {
            // A person or subject menu belongs where it was opened, even
            // with text selected elsewhere.
            if let Some(target) = &menu.target.copy
                && !self.copy.has_region_at(target, menu.target.at)
            {
                return true;
            }
            if menu.target.has_text {
                self.current_span.is_none()
            } else if menu.target.copy.is_some() {
                false
            } else {
                !self.link_hitboxes.iter().any(|(hitbox, link)| {
                    menu.target.link.as_ref() == Some(link)
                        && hitbox.bounds.contains(&menu.target.at)
                })
            }
        });
        if menu_lost {
            self.close_menu();
            window.request_animation_frame();
        }
        // Visual mode ends with its text, even when nothing else is drawn:
        // its message collapsed or the reader moved on.
        if self.current.is_some()
            && self.current_span.is_none()
            && self.press.is_none()
            && (!self.leaves.is_empty() || self.visual.is_some())
        {
            self.current = None;
            self.arriving = None;
            self.visual = None;
        }
        if self.current.is_none() {
            self.visual = None;
        }
        // The message's text may take a frame or two to show. After that
        // it has none (an image, a web view): a miss, for a notice.
        if let Some((group, waited, start)) = self.visual_request.take() {
            let drawn = self
                .leaves
                .iter()
                .any(|leaf| leaf.group.as_ref() == Some(&group) && leaf.ctx.header.is_none());
            if drawn || waited >= VISUAL_WAIT_FRAMES {
                let started = self.begin_visual(&group, viewport, start);
                self.visual_missed = (!started).then_some(start);
                self.visual_reveal = started;
                self.current_span = self
                    .current
                    .as_ref()
                    .and_then(|current| self.span_of(current));
            } else {
                self.visual_request = Some((group, waited + 1, start));
            }
            window.request_animation_frame();
        }
        self.leaving_span = self
            .leaving
            .as_ref()
            .and_then(|(selection, _, _)| self.span_of(selection));
        self.refresh_block(window);
        let previous = self.leaving_block.take();
        self.leaving_block = self
            .leaving
            .as_ref()
            .and_then(|(selection, _, _)| Block::update(self, previous, selection, window));
    }

    fn animating(&self) -> bool {
        let Some(now) = self.now else {
            return false;
        };
        self.arriving.is_some_and(|fade| fade.running(now))
            || self
                .leaving
                .as_ref()
                .is_some_and(|(_, _, fade)| fade.running(now))
    }

    fn paint_header_joins(&self, leaves: Range<usize>, window: &mut Window) {
        let current = self
            .current
            .as_ref()
            .filter(|selection| selection.unit != Unit::Block)
            .and(self.current_span)
            .map(|span| {
                (
                    span,
                    motion::progress(
                        self.arriving.as_ref(),
                        self.now.unwrap_or_else(Instant::now),
                    ),
                )
            });
        let leaving = self
            .leaving
            .as_ref()
            .filter(|(selection, _, _)| selection.unit != Unit::Block)
            .and_then(|(_, shown, fade)| {
                Some((self.leaving_span?, *shown * fade.remaining(self.now?)))
            });
        for (((first, from), (last, to)), alpha) in [leaving, current].into_iter().flatten() {
            if alpha <= 0. {
                continue;
            }
            let color = gpui::Hsla::from(gpui::rgb(self.color)).opacity(alpha);
            let group = &self.leaves[first].group;
            let covered = leaves.start.max(first)..leaves.end.min(last + 1);
            for at in covered.start..covered.end.saturating_sub(1) {
                let before = &self.leaves[at];
                let after = &self.leaves[at + 1];
                if &before.group != group
                    || &after.group != group
                    || before.ctx.header.map(HeaderPart::field)
                        != after.ctx.header.map(HeaderPart::field)
                    || (at + 1 == last && to == 0)
                    || (at == first && (from == before.text.len() || from > 0 && before.rtl()))
                    || (at + 1 == last && to < after.text.len() && after.rtl())
                {
                    continue;
                }
                let Lines::Header { layout, .. } = &before.lines else {
                    continue;
                };
                let top = before.bounds.top().max(after.bounds.top());
                let bottom = before.bounds.bottom().min(after.bounds.bottom());
                let left = before.bounds.left() + layout.width;
                let right = after.bounds.left();
                if top < bottom && left < right {
                    window.paint_quad(gpui::fill(
                        Bounds {
                            origin: point(left, top),
                            size: size(right - left, bottom - top),
                        },
                        color,
                    ));
                }
            }
            header::paint_wrapped_joins(self, covered, ((first, from), (last, to)), color, window);
        }
    }

    /// The ranges of leaf `at` to highlight this frame, with their opacity.
    fn highlight(&self, at: usize) -> SmallVec<[HighlightLayer; 2]> {
        let now = self.now.unwrap_or_else(Instant::now);
        let mut out = SmallVec::new();
        let mut add =
            |selection: &Selection, span: Option<Span>, block: Option<&Block>, alpha: f32| {
                if alpha <= 0. || (self.leaves[at].is_object() && !selection.includes_images()) {
                    return;
                }
                if selection.unit == Unit::Block {
                    if let Some(ranges) = block.and_then(|block| block.ranges.get(&at)) {
                        out.push(HighlightLayer {
                            ranges: HighlightRanges::Block(ranges.clone()),
                            alpha,
                        });
                    }
                    return;
                }
                let Some(((first, start), (last, end))) = span else {
                    return;
                };
                if at < first || at > last || self.leaves[at].group != self.leaves[first].group {
                    return;
                }
                let from = if at == first { start } else { 0 };
                let to = if at == last {
                    end
                } else {
                    self.leaves[at].text.len() + 1
                };
                if from < to {
                    out.push(HighlightLayer {
                        ranges: HighlightRanges::Span(from..to),
                        alpha,
                    });
                }
            };
        if let Some((selection, shown, fade)) = &self.leaving {
            add(
                selection,
                self.leaving_span,
                self.leaving_block.as_ref(),
                shown * fade.remaining(now),
            );
        }
        if let Some(selection) = &self.current {
            add(
                selection,
                self.current_span,
                self.current_block.as_ref(),
                motion::progress(self.arriving.as_ref(), now),
            );
        }
        out
    }
}

fn floor_char(text: &str, mut offset: usize) -> usize {
    offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// Whether text drawn now is inside a [`Scope`] and can be selected.
pub(super) fn active() -> bool {
    ACTIVE.with_borrow(Option::is_some)
}

#[derive(Clone)]
struct TableRowBounds {
    id: (u32, u32),
    parent: Option<(u32, u32)>,
    group: Option<SharedString>,
    quote: u8,
    bounds: Bounds<Pixels>,
    cells: Rc<[Bounds<Pixels>]>,
    continuations: Option<Rc<[RowspanContinuation]>>,
    offset: Point<Pixels>,
}

pub(super) struct RowspanContinuation {
    pub slot: usize,
    pub row: u32,
    pub column: u32,
}

/// Record the entire row, including cells which have no selectable text.
pub(super) fn register_table_row(
    id: (u32, u32),
    parent: Option<(u32, u32)>,
    quote: u8,
    cells: Vec<Bounds<Pixels>>,
    continuations: Option<Rc<[RowspanContinuation]>>,
) {
    ACTIVE.with_borrow(|active| {
        let Some((selection, group)) = active else {
            return;
        };
        let Some(bounds) = cells.iter().copied().reduce(|row, cell| row.union(&cell)) else {
            return;
        };
        selection.0.borrow_mut().table_rows.push(TableRowBounds {
            id,
            parent,
            group: group.clone(),
            quote,
            bounds,
            cells: cells.into(),
            continuations,
            offset: Point::default(),
        });
    });
}

#[derive(Default)]
pub(super) struct RowCaptureStart {
    leaves: usize,
    table_rows: usize,
}

pub(super) struct RowSelection {
    pub(super) leaves: Vec<Leaf>,
    table_row: Option<TableRowBounds>,
}

/// The start of a table's selection geometry, before its contents prepaint.
pub(super) fn row_capture_start() -> RowCaptureStart {
    ACTIVE.with_borrow(|active| {
        active
            .as_ref()
            .map_or_else(RowCaptureStart::default, |(selection, _)| {
                let state = selection.0.borrow();
                RowCaptureStart {
                    leaves: state.leaves.len(),
                    table_rows: state.table_rows.len(),
                }
            })
    })
}

/// Save selection geometry relative to the row. Hitboxes belong to a frame.
pub(super) fn capture_rows(first: RowCaptureStart, rows: &[Bounds<Pixels>]) -> Vec<RowSelection> {
    ACTIVE.with_borrow(|active| {
        let Some((selection, _)) = active else {
            return Vec::new();
        };
        let selection = selection.0.borrow();
        let mut leaves = selection.leaves[first.leaves..].iter().peekable();
        let mut table_rows = selection.table_rows[first.table_rows..].iter().peekable();
        rows.iter()
            .map(|bounds| {
                let mut row = Vec::new();
                while let Some(leaf) = leaves.next_if(|leaf| leaf.bounds.top() < bounds.bottom()) {
                    let mut leaf = leaf.clone();
                    leaf.bounds.origin -= bounds.origin;
                    leaf.hitbox = None;
                    row.push(leaf);
                }
                let table_row = table_rows
                    .next_if(|row| row.bounds.top() < bounds.bottom())
                    .cloned()
                    .map(|mut row| {
                        row.offset -= bounds.origin;
                        row
                    });
                RowSelection {
                    leaves: row,
                    table_row,
                }
            })
            .collect()
    })
}

/// Offscreen table geometry remains available for selection and copy.
pub(super) fn replay_rows<'a>(rows: impl IntoIterator<Item = (&'a RowSelection, Point<Pixels>)>) {
    ACTIVE.with_borrow(|active| {
        let Some((selection, group)) = active else {
            return;
        };
        let mut selection = selection.0.borrow_mut();
        for (row, origin) in rows {
            if let Some(mut table_row) = row.table_row.clone() {
                table_row.offset += origin;
                table_row.group.clone_from(group);
                selection.table_rows.push(table_row);
            }
            for mut leaf in row.leaves.iter().cloned() {
                let at = selection.leaves.len();
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    selection.index.entry(leaf.id)
                {
                    entry.insert(at);
                    leaf.bounds.origin += origin;
                    leaf.group.clone_from(group);
                    selection.leaves.push(leaf);
                }
            }
        }
    });
}

/// Register a leaf drawn inside the active [`Scope`]. Returns its index for
/// [`Highlight::for_leaf`] when it paints.
pub(super) fn register(id: &GlobalElementId, parts: impl FnOnce() -> LeafParts) -> Option<usize> {
    register_leaf(LeafId::of(id, None), parts)
}

pub(super) fn register_snapshot(
    id: &GlobalElementId,
    layout: SnapshotLayout,
    window: &mut Window,
) -> Option<usize> {
    register_leaf(LeafId::of(id, Some(layout.map.fingerprint)), || LeafParts {
        text: layout.map.text.clone(),
        ctx: TextCtx::default(),
        skip: Vec::new(),
        bounds: layout.bounds,
        // Normal text-band and link hitboxes can hover alongside this one.
        // A blocking overlay can still prevent selection beneath it.
        hitbox: Some(window.insert_hitbox(layout.bounds, gpui::HitboxBehavior::Normal)),
        line_height: px(0.),
        lines: Lines::Snapshot(layout),
    })
}

fn register_leaf(leaf: LeafId, parts: impl FnOnce() -> LeafParts) -> Option<usize> {
    ACTIVE.with_borrow(|active| {
        let (selection, group) = active.as_ref()?;
        let mut state = selection.0.borrow_mut();
        if state.index.contains_key(&leaf) {
            return None;
        }
        let at = state.leaves.len();
        state.index.insert(leaf, at);
        let LeafParts {
            text,
            ctx,
            skip,
            bounds,
            hitbox,
            line_height,
            lines,
        } = parts();
        state.leaves.push(Leaf {
            id: leaf,
            group: group.clone(),
            text,
            ctx,
            skip,
            bounds,
            hitbox,
            line_height,
            lines,
        });
        Some(at)
    })
}

/// What a leaf paints of the selection this frame.
pub(super) struct Highlight {
    layers: SmallVec<[HighlightLayer; 2]>,
    color: u32,
    tail: Pixels,
    /// Visual mode's head: its character, whether the mark goes after it,
    /// and its opacity.
    head: Option<(Range<usize>, bool, f32)>,
    head_color: u32,
}

enum HighlightRanges {
    Span(Range<usize>),
    Block(Rc<[Range<usize>]>),
}

struct HighlightLayer {
    ranges: HighlightRanges,
    alpha: f32,
}

impl Highlight {
    pub(super) fn for_leaf(index: Option<usize>, font_size: Pixels) -> Option<Self> {
        let index = index?;
        ACTIVE.with_borrow(|active| {
            let (selection, _) = active.as_ref()?;
            let state = selection.0.borrow();
            let layers = state.highlight(index);
            let head = state.head_mark(index);
            (!layers.is_empty()
                || (head.is_some()
                    && state
                        .current
                        .as_ref()
                        .is_some_and(|current| current.unit == Unit::Block)))
            .then(|| Self {
                layers,
                color: state.color,
                tail: if state.leaves[index].ctx.header.is_some() {
                    px(0.)
                } else {
                    font_size * 0.3
                },
                head,
                head_color: state.head_color,
            })
        })
    }

    fn alpha(&self) -> f32 {
        self.layers
            .iter()
            .map(|layer| layer.alpha)
            .fold(0., f32::max)
    }

    fn ranges_on(&self, line: Range<usize>) -> impl Iterator<Item = (&Range<usize>, f32)> {
        self.layers.iter().flat_map(move |layer| {
            let (ranges, paints_tail) = match &layer.ranges {
                HighlightRanges::Span(range) => (std::slice::from_ref(range), true),
                HighlightRanges::Block(ranges) => (ranges.as_ref(), false),
            };
            let first = ranges.partition_point(|range| range.end <= line.start);
            let end = line.end;
            ranges[first..]
                .iter()
                .take_while(move |range| range.start < end || (paints_tail && range.start == end))
                .map(|range| (range, layer.alpha))
        })
    }

    /// `runs` recoloured to read on the highlight: each colour pushed to
    /// AA contrast against it, by as much as the highlight shows. The runs
    /// keep their lengths, so their lines shape from the cache. Painted
    /// only inside the selected glyphs ([`Highlight::paint_text`]), they
    /// keep dimmed history and links readable on the selection colour.
    pub(super) fn recolor_all(&self, runs: &[TextRun]) -> Vec<TextRun> {
        runs.iter()
            .map(|run| TextRun {
                color: self.readable(run.color),
                ..run.clone()
            })
            .collect()
    }

    /// `color` as selected text shows it on the highlight.
    pub(super) fn readable(&self, color: gpui::Hsla) -> gpui::Hsla {
        readable_on(color, self.color, self.alpha())
    }

    /// The selected glyphs of one line, as rectangles in visual order.
    pub(super) fn glyph_rects(
        &self,
        text: &str,
        line: Range<usize>,
        layout: &LineLayout,
        origin: Point<Pixels>,
        line_height: Pixels,
    ) -> Vec<Bounds<Pixels>> {
        let source = &text[line.clone()];
        let mut rects: Vec<Bounds<Pixels>> = self
            .ranges_on(line.clone())
            .filter(|(range, _)| range.start < line.end)
            .flat_map(|(range, _)| {
                let start = range.start.saturating_sub(line.start);
                let end = range.end.saturating_sub(line.start).min(source.len());
                line_rects(layout, source, origin, line_height, (start, end))
            })
            .collect();
        rects.sort_by(|a, b| f32::from(a.left()).total_cmp(&f32::from(b.left())));
        let mut merged: Vec<Bounds<Pixels>> = Vec::with_capacity(rects.len());
        for rect in rects {
            match merged.last_mut() {
                Some(last) if rect.left() <= last.right() => {
                    let right = last.right().max(rect.right());
                    last.size.width = right - last.left();
                }
                _ => merged.push(rect),
            }
        }
        merged
    }

    /// Paint one line's glyphs so each selected glyph shows once, in its
    /// readable colour (`paint(window, true)` paints the recoloured line).
    /// At rest the whole line is painted, so italic overhangs keep their
    /// ink, and the highlight and the recoloured line are painted again
    /// over each selected rectangle. While the highlight fades, a second
    /// fill would darken it, so the original line is clipped to the gaps
    /// between rectangles instead.
    pub(super) fn paint_text(
        &self,
        rects: &[Bounds<Pixels>],
        (top, height): (Pixels, Pixels),
        window: &mut Window,
        mut paint: impl FnMut(&mut Window, bool),
    ) {
        let alpha = self.alpha();
        let band = |left: Pixels, right: Pixels| Bounds {
            origin: point(left, top),
            size: size((right - left).max(px(0.)), height),
        };
        let clipped = |window: &mut Window, bounds, paint: &mut dyn FnMut(&mut Window)| {
            window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| paint(window))
        };
        if rects.is_empty() {
            paint(window, false);
        } else if alpha >= 1. {
            paint(window, false);
            let fill = gpui::Hsla::from(gpui::rgb(self.color));
            for rect in rects {
                let bounds = band(rect.left(), rect.right());
                window.paint_quad(gpui::fill(bounds, fill));
                clipped(window, bounds, &mut |window| paint(window, true));
            }
        } else {
            let far = px(1e6);
            let mut left = -far;
            for rect in rects {
                if rect.left() > left {
                    clipped(window, band(left, rect.left()), &mut |window| {
                        paint(window, false)
                    });
                }
                clipped(window, band(rect.left(), rect.right()), &mut |window| {
                    paint(window, true)
                });
                left = left.max(rect.right());
            }
            clipped(window, band(left, far), &mut |window| paint(window, false));
        }
    }

    /// Paint the selection behind one line's glyphs. A selection that runs
    /// on past the line also covers a space's width after it, so blank lines
    /// and line ends read as part of it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_line(
        &self,
        text: &str,
        line: Range<usize>,
        layout: Option<&LineLayout>,
        origin: Point<Pixels>,
        line_height: Pixels,
        rtl: bool,
        window: &mut Window,
    ) {
        for (range, alpha) in self.ranges_on(line.clone()) {
            let color = gpui::Hsla::from(gpui::rgb(self.color)).opacity(alpha);
            if let Some(layout) = layout {
                let source = &text[line.clone()];
                let start = range.start.saturating_sub(line.start);
                let end = range.end.saturating_sub(line.start).min(source.len());
                for rect in line_rects(layout, source, origin, line_height, (start, end)) {
                    window.paint_quad(gpui::fill(rect, color));
                }
            }
            if self.tail > px(0.) && range.end > line.end && range.start <= line.end {
                let width = layout.map_or(px(0.), |layout| layout.width);
                let x = if rtl {
                    origin.x - self.tail
                } else {
                    origin.x + width
                };
                window.paint_quad(gpui::fill(
                    Bounds {
                        origin: point(x, origin.y),
                        size: size(self.tail, line_height),
                    },
                    color,
                ));
            }
        }
    }

    /// Visual mode's mark on the end that moves, like a cursor: a bar on
    /// its character's outer side, which `o` moves to the other end. Drawn
    /// after the line's text so the highlight cannot cover it. A head on a
    /// line's hard break, or on a blank line, sits at the line's end.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_head(
        &self,
        text: &str,
        line: Range<usize>,
        layout: Option<&LineLayout>,
        origin: Point<Pixels>,
        line_height: Pixels,
        rtl: bool,
        window: &mut Window,
    ) {
        let Some((head, after, alpha)) = &self.head else {
            return;
        };
        let on_break = head.start == line.end
            && (line.end >= text.len() || text[line.end..].starts_with('\n'));
        if head.start < line.start || (head.start >= line.end && !on_break) {
            return;
        }
        let width = layout.map_or(px(0.), |layout| layout.width);
        let rects = match layout {
            Some(layout) if !on_break => {
                let source = &text[line.clone()];
                // A glyph after a soft hyphen the line left out is shaped
                // from the hyphen's byte.
                let start = head.start
                    - if text[..head.start].ends_with(SOFT_HYPHEN) && head.start > line.start {
                        SOFT_HYPHEN.len_utf8()
                    } else {
                        0
                    };
                let start = start - line.start;
                let end = head.end.saturating_sub(line.start).min(source.len());
                line_rects(layout, source, origin, line_height, (start, end.max(start)))
            }
            _ => Vec::new(),
        };
        let half = px(HEAD_BAR_PX / 2.);
        let x = if *after != rtl {
            rects.last().map_or(origin.x + width, |rect| rect.right())
        } else {
            rects.first().map_or(origin.x, |rect| rect.left())
        };
        // Whole device pixels, so the bar is as wide at rest as it fades in.
        let scale = window.scale_factor();
        let left = px((f32::from(x - half) * scale).round() / scale);
        let width = px((HEAD_BAR_PX * scale).round().max(1.) / scale);
        let color = gpui::Hsla::from(gpui::rgb(self.head_color)).opacity(*alpha);
        window.paint_quad(gpui::fill(
            Bounds {
                origin: point(left, origin.y),
                size: size(width, line_height),
            },
            color,
        ));
    }
}

/// `color` as it reads on the selection `background`: moved toward AA
/// contrast by `alpha`, the share of the highlight that shows.
fn readable_on(color: gpui::Hsla, background: u32, alpha: f32) -> gpui::Hsla {
    let rgba = gpui::Rgba::from(color);
    let channel = |value: f32| (value.clamp(0., 1.) * 255.).round() as u32;
    let raw = channel(rgba.r) << 16 | channel(rgba.g) << 8 | channel(rgba.b);
    // A little over AA, so rounding through Hsla never lands under it.
    let readable = crate::theme::ensure_all(raw, &[background], crate::theme::TEXT_CONTRAST + 0.05);
    let mut mixed = gpui::Hsla::from(gpui::rgb(motion::mix(raw, readable, alpha)));
    mixed.a = color.a;
    mixed
}

fn with_active<R>(
    selection: &ReaderSelection,
    group: Option<SharedString>,
    f: impl FnOnce() -> R,
) -> R {
    let previous = ACTIVE.replace(Some((selection.clone(), group)));
    let result = f();
    ACTIVE.set(previous);
    result
}

/// Lay out a renderer's hidden layer for its image probes without exposing
/// any of its text or link regions to the reader selection.
pub(crate) fn without_selection_scope<R>(f: impl FnOnce() -> R) -> R {
    let previous = ACTIVE.replace(None);
    let result = f();
    ACTIVE.set(previous);
    result
}

pub(super) fn active_group() -> Option<SharedString> {
    ACTIVE.with_borrow(|active| active.as_ref()?.1.clone())
}

/// Share the drawn link fragments with the reader's context menu.
pub(super) fn register_link(
    target: &Arc<str>,
    rects: &[Bounds<Pixels>],
    clip: Bounds<Pixels>,
    window: &mut Window,
) {
    let Some(selection) =
        ACTIVE.with_borrow(|active| active.as_ref().map(|(state, _)| state.clone()))
    else {
        return;
    };
    selection.0.borrow_mut().link_hitboxes.extend(
        rects
            .iter()
            .map(|rect| rect.intersect(&clip))
            .filter(|rect| !rect.is_empty())
            .map(|rect| {
                (
                    window.insert_hitbox(rect, HitboxBehavior::Normal),
                    target.clone(),
                )
            }),
    );
}

enum RegionKind {
    Message(SharedString),
    HeaderRow,
    NonText(Option<ImageStop>),
    /// A person or the subject, which a button beside it copies whole:
    /// the row's key, what it copies, and the fill the button covers.
    Copy(SharedString, CopyTarget, u32),
    /// A one-line control in a body that a page should not cut.
    PageRow,
}

struct ImageStop {
    id: ElementId,
    alt: SharedString,
    ctx: TextCtx,
}

pub(crate) struct Region {
    kind: RegionKind,
    child: AnyElement,
}

/// The leaves drawn inside `child` belong to one message.
pub(crate) fn group(id: impl Into<SharedString>, child: AnyElement) -> Region {
    Region {
        kind: RegionKind::Message(id.into()),
        child,
    }
}

/// Offer to copy `target` whole beside the text drawn inside `child`.
/// `key` tells this row from others naming the same person.
pub(crate) fn copy_region(
    key: impl Into<SharedString>,
    target: CopyTarget,
    fill: u32,
    child: AnyElement,
) -> AnyElement {
    Region {
        kind: RegionKind::Copy(key.into(), target, fill),
        child,
    }
    .into_any_element()
}

/// Paint continuous selection across the layout gaps of a header row.
pub(crate) fn join_header_text(child: AnyElement) -> AnyElement {
    Region {
        kind: RegionKind::HeaderRow,
        child,
    }
    .into_any_element()
}

/// A one-line control in the reader, such as a folded quote, that a page
/// keeps whole like a line of text.
pub(crate) fn page_row(child: AnyElement) -> AnyElement {
    Region {
        kind: RegionKind::PageRow,
        child,
    }
    .into_any_element()
}

/// Mark the occupied space between text leaves without registering text.
pub(super) fn non_text(child: AnyElement) -> AnyElement {
    Region {
        kind: RegionKind::NonText(None),
        child,
    }
    .into_any_element()
}

/// An image keeps its mouse geometry and is one keyboard stop.
pub(super) fn visual_object(
    source: usize,
    alt: &str,
    ctx: TextCtx,
    child: AnyElement,
) -> AnyElement {
    Region {
        kind: RegionKind::NonText(Some(ImageStop {
            id: ElementId::NamedInteger("reader-image".into(), source as u64),
            alt: alt.to_owned().into(),
            ctx,
        })),
        child,
    }
    .into_any_element()
}

impl Element for Region {
    type RequestLayoutState = ();
    type PrepaintState = Option<Range<usize>>;

    fn id(&self) -> Option<ElementId> {
        match &self.kind {
            RegionKind::NonText(Some(image)) => Some(image.id.clone()),
            _ => None,
        }
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let child = &mut self.child;
        let active = ACTIVE.with_borrow(|active| active.as_ref().map(|(state, _)| state.clone()));
        match (&self.kind, active) {
            (RegionKind::Message(id), Some(state)) => {
                with_active(&state, Some(id.clone()), || child.prepaint(window, cx));
            }
            (RegionKind::HeaderRow, Some(state)) => {
                let first = state.0.borrow().leaves.len();
                child.prepaint(window, cx);
                return Some(first..state.0.borrow().leaves.len());
            }
            (RegionKind::Copy(key, target, fill), Some(state)) => {
                let first = state.0.borrow().leaves.len();
                child.prepaint(window, cx);
                let visible = bounds.intersect(&window.content_mask().bounds);
                // Text with nothing safe to copy offers no button.
                if !visible.is_empty() && !target.is_empty() {
                    let mut state = state.0.borrow_mut();
                    let leaves = first..state.leaves.len();
                    state.copy.register(
                        (key.clone(), target.clone(), *fill),
                        visible,
                        leaves,
                        window,
                    );
                }
            }
            (RegionKind::NonText(image), Some(state)) => {
                let visible = bounds.intersect(&window.content_mask().bounds);
                if !visible.is_empty() {
                    let mut state = state.0.borrow_mut();
                    let next_leaf = state.leaves.len();
                    state.non_text.push(NonText {
                        bounds: visible,
                        next_leaf,
                    });
                }
                let image = id.zip(image.as_ref()).filter(|_| !bounds.is_empty());
                let leaf = image.and_then(|(id, image)| {
                    register(id, || LeafParts {
                        // One addressable character, whatever the length of the alt text.
                        text: "\u{fffc}".into(),
                        ctx: TextCtx {
                            omit_from_quote: true,
                            ..image.ctx
                        },
                        skip: Vec::new(),
                        bounds,
                        hitbox: None,
                        line_height: bounds.size.height,
                        lines: Lines::Object(image.alt.clone()),
                    })
                });
                child.prepaint(window, cx);
                return leaf.map(|at| at..at + 1);
            }
            (RegionKind::PageRow, Some(state)) => {
                child.prepaint(window, cx);
                state.0.borrow_mut().page_rows.push(bounds);
            }
            (_, None) => {
                child.prepaint(window, cx);
            }
        }
        None
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        leaves: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
        let Some(leaves) = leaves else {
            return;
        };
        if matches!(self.kind, RegionKind::NonText(_)) {
            if let Some(highlight) = Highlight::for_leaf(Some(leaves.start), px(0.)) {
                let (color, alpha) = highlight
                    .head
                    .as_ref()
                    .map_or((highlight.color, highlight.alpha()), |&(_, _, alpha)| {
                        (highlight.head_color, alpha)
                    });
                let mut color = gpui::Hsla::from(gpui::rgb(color));
                color.a *= alpha;
                window.paint_quad(gpui::outline(bounds, color, gpui::BorderStyle::Solid));
            }
        } else {
            ACTIVE.with_borrow(|active| {
                if let Some((selection, _)) = active.as_ref() {
                    selection
                        .0
                        .borrow()
                        .paint_header_joins(leaves.clone(), window);
                }
            });
        }
    }
}

/// The selectable part of the reader: it takes the mouse presses and
/// drags over `child`, and the leaves drawn in it register with `state`.
pub(crate) struct Scope {
    state: ReaderSelection,
    child: AnyElement,
    now: Instant,
    motion: Motion,
    color: u32,
    head_color: u32,
    scroll: Option<ScrollHandle>,
    copy: Option<(CopyColors, OnCopy)>,
}

impl Scope {
    pub(crate) fn new(
        state: ReaderSelection,
        child: AnyElement,
        (now, motion): (Instant, Motion),
        color: u32,
        scroll: Option<ScrollHandle>,
    ) -> Self {
        Self {
            state,
            child,
            now,
            motion,
            color,
            head_color: color,
            scroll,
            copy: None,
        }
    }

    /// Show copy buttons beside people and the subject, in `colors`. A
    /// click on one calls `on_copy`.
    pub(crate) fn copy_buttons(mut self, colors: CopyColors, on_copy: OnCopy) -> Self {
        self.copy = Some((colors, on_copy));
        self
    }

    /// The colour of visual mode's mark on the head.
    pub(crate) fn head_color(mut self, color: u32) -> Self {
        self.head_color = color;
        self
    }
}

impl Element for Scope {
    type RequestLayoutState = ();
    type PrepaintState = (Hitbox, Vec<Hitbox>);

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.state
            .0
            .borrow_mut()
            .begin_frame(self.now, self.motion, (self.color, self.head_color));
        let child = &mut self.child;
        with_active(&self.state, None, || child.prepaint(window, cx));
        self.state.0.borrow_mut().drawn_offset =
            self.scroll.as_ref().map(|scroll| scroll.offset().y);
        let visible = bounds.intersect(&window.content_mask().bounds);
        let arrows = self
            .state
            .0
            .borrow()
            .covered_gap_bands()
            .map(|bounds| window.insert_hitbox(bounds, HitboxBehavior::Normal))
            .collect();
        let hitbox = window.insert_hitbox(visible, HitboxBehavior::Normal);
        let mut state = self.state.0.borrow_mut();
        let state = &mut *state;
        if self.copy.is_some() {
            state
                .copy
                .settle(&state.leaves, visible, (self.now, self.motion), window);
        } else {
            state.copy.reset();
        }
        (hitbox, arrows)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        (hitbox, arrows): &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let viewport = self
            .scroll
            .as_ref()
            .map_or(hitbox.bounds, ScrollHandle::bounds);
        self.state.0.borrow_mut().settle(window, viewport);
        let child = &mut self.child;
        with_active(&self.state, None, || child.paint(window, cx));
        let dragging = {
            let state = self.state.0.borrow();
            state.press.as_ref().is_some_and(|press| press.dragging)
        };
        if dragging {
            window.set_cursor_style(CursorStyle::IBeam, hitbox);
            if let Some(scroll) = &self.scroll {
                self.edge_scroll(scroll, viewport, window);
            }
        } else {
            for arrow in arrows {
                window.set_cursor_style(CursorStyle::Arrow, arrow);
            }
        }
        if self.state.0.borrow().animating() {
            window.request_animation_frame();
        }
        if let Some((colors, on_copy)) = self.copy.clone() {
            self.paint_copy_buttons(colors, on_copy, window);
        }
        let state = self.state.clone();
        let target = hitbox.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, _| {
            if phase != DispatchPhase::Capture {
                return;
            }
            // A right-click on a copy button is one on its person.
            let on_button =
                || event.button == MouseButton::Right && state.0.borrow().copy.over_button(window);
            let hovered = target.is_hovered(window);
            let trace = event.button == MouseButton::Left
                && crate::render::selection_trace_enabled()
                && target.bounds.contains(&event.position);
            if !hovered && !on_button() {
                if trace {
                    eprintln!("fell-selection reader down obscured");
                }
                return;
            }
            match event.button {
                MouseButton::Left => {
                    let mut state = state.0.borrow_mut();
                    state.press(event, window);
                    if trace {
                        let web_leaves = state
                            .leaves
                            .iter()
                            .filter(|leaf| matches!(leaf.lines, Lines::Snapshot(_)))
                            .count();
                        let start = match state.press.as_ref() {
                            Some(press) if press.gap.is_some() => "gap",
                            Some(press) if press.dragging => "selection",
                            Some(press) if press.anchor.is_some() => "text",
                            _ => "no-text",
                        };
                        eprintln!(
                            "fell-selection reader down start={start} leaves={} web_leaves={web_leaves}",
                            state.leaves.len(),
                        );
                    }
                    window.refresh();
                }
                MouseButton::Right => {
                    let mut state = state.0.borrow_mut();
                    if state.press.is_some() {
                        return;
                    }
                    let copy = state.copy.target_under(window);
                    // Nothing selected: the word under the pointer is, as
                    // in other text views, and the menu acts on it. A
                    // person or the subject is offered whole as well, and
                    // alone from its copy button, which covers no word.
                    if !state.has_text() && !state.copy.over_button(window) {
                        state.select_word_at(event.position, window);
                    }
                    let has_text = state.has_text();
                    let link = state
                        .link_hitboxes
                        .iter()
                        .rev()
                        .find(|(hitbox, _)| hitbox.is_hovered(window))
                        .map(|(_, target)| target.clone());
                    let show_menu = has_text || link.is_some() || copy.is_some();
                    if show_menu {
                        state.menu = Some(Menu {
                            target: MenuTarget {
                                at: event.position,
                                has_text,
                                link,
                                copy,
                            },
                            fade: None,
                            drawn: false,
                            hovered: None,
                        });
                        state.menu_leaving = None;
                    }
                    if show_menu {
                        window.refresh();
                    }
                }
                _ => {}
            }
        });
        let state = self.state.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || state.0.borrow().press.is_none() {
                return;
            }
            if event.pressed_button != Some(MouseButton::Left) {
                // The release happened where the window could not see it.
                if crate::render::selection_trace_enabled() {
                    eprintln!("fell-selection reader move lost-left-button");
                }
                if state.0.borrow_mut().release() {
                    write_primary(&state, window, cx);
                }
                window.refresh();
                return;
            }
            let changed = state.0.borrow_mut().drag(event.position, window);
            if crate::render::selection_trace_enabled() {
                eprintln!("fell-selection reader drag changed={changed}");
            }
            if changed {
                window.refresh();
            }
        });
        let state = self.state.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                return;
            }
            let had_press = state.0.borrow().press.is_some();
            if !had_press {
                return;
            }
            let publish = state.0.borrow_mut().release();
            if crate::render::selection_trace_enabled() {
                eprintln!("fell-selection reader up publish={publish}");
            }
            if publish {
                write_primary(&state, window, cx);
            }
            window.refresh();
        });
    }
}

impl Scope {
    /// Draw the copy buttons over the text, and let them follow the
    /// pointer and take their own clicks.
    fn paint_copy_buttons(&self, colors: CopyColors, on_copy: OnCopy, window: &mut Window) {
        {
            let mut state = self.state.0.borrow_mut();
            let pressing = state.press.is_some();
            // A scroll or a reflow can move the text under a still pointer.
            // Only a move can tell that the left button came up unseen.
            if state.copy.track(window, (pressing, true, false)) || state.copy.animating(self.now) {
                window.request_animation_frame();
            }
            state.copy.paint(colors, self.now, window);
        }
        let state = self.state.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
            if phase != DispatchPhase::Capture {
                return;
            }
            let mut state = state.0.borrow_mut();
            let pressing = state.press.is_some();
            let left_held = event.pressed_button == Some(MouseButton::Left);
            if state.copy.track(window, (pressing, left_held, true)) {
                window.refresh();
            }
        });
        let state = self.state.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture {
                return;
            }
            let mut state = state.0.borrow_mut();
            // The button covers the text and the recipient row: a press on
            // it is its own. A right-click opens its person's menu instead.
            let left = event.button == MouseButton::Left;
            if state.press.is_none()
                && event.button != MouseButton::Right
                && state.copy.press(window, left)
            {
                if left {
                    state.close_menu();
                }
                cx.stop_propagation();
                window.refresh();
            }
        });
        let state = self.state.clone();
        window.on_mouse_event(move |event: &MouseExitEvent, phase, window, _| {
            if phase == DispatchPhase::Capture
                && state
                    .0
                    .borrow_mut()
                    .copy
                    .leave_window(event.pressed_button == Some(MouseButton::Left))
            {
                window.refresh();
            }
        });
        let state = self.state.clone();
        let motion = self.motion;
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture
                || event.button != MouseButton::Left
                || !state.0.borrow().copy.pressed()
            {
                return;
            }
            let copied = {
                let mut state = state.0.borrow_mut();
                let now = state.now.unwrap_or_else(Instant::now);
                state.copy.release(window, (now, motion))
            };
            if let Some(target) = copied {
                on_copy(&target, window, cx);
            }
            cx.stop_propagation();
            window.refresh();
        });
    }

    /// While a drag is past the top or bottom of the reader, scroll toward
    /// it, faster the farther out it is.
    fn edge_scroll(&self, scroll: &ScrollHandle, bounds: Bounds<Pixels>, window: &mut Window) {
        const EDGE: f32 = 12.;
        const MAX_STEP: f32 = 40.;
        let state = self.state.0.borrow();
        let Some(pointer) = state.pointer else {
            return;
        };
        if let (Some(title), Some(press)) = (state.leaves.first(), state.press.as_ref())
            && title.pinned()
            && title.group == press.group
            && title.bounds.contains(&pointer)
        {
            return;
        }
        drop(state);
        let above = f32::from(bounds.top() - pointer.y) + EDGE;
        let below = f32::from(pointer.y - bounds.bottom()) + EDGE;
        let step = if above > 0. {
            (above / 3.).clamp(1., MAX_STEP)
        } else if below > 0. {
            -(below / 3.).clamp(1., MAX_STEP)
        } else {
            return;
        };
        let offset = scroll.offset();
        let max = scroll.max_offset().y;
        let y = (offset.y + px(step)).clamp(-max, px(0.));
        if y != offset.y {
            scroll.set_offset(point(offset.x, y));
            window.request_animation_frame();
        }
    }
}

/// Ends a reader press whose release came while no [`Scope`] was drawn
/// to take it: a focus change can redraw the reader for a frame without
/// its text. Drawn by the window root on every frame.
pub(crate) fn release(state: ReaderSelection) -> impl IntoElement {
    use gpui::Styled as _;
    gpui::canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            let state = state.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture
                    || event.button != MouseButton::Left
                    || state.0.borrow().press.is_none()
                {
                    return;
                }
                if state.0.borrow_mut().release() {
                    write_primary(&state, window, cx);
                }
                window.refresh();
            });
        },
    )
    .absolute()
    .size_0()
}

fn write_primary(state: &ReaderSelection, window: &Window, cx: &mut App) {
    state.refresh_block(window);
    let text = state.text();
    if crate::render::selection_trace_enabled() {
        eprintln!("fell-selection reader primary has_text={}", text.is_some());
    }
    if let Some(text) = text {
        cx.write_to_primary(ClipboardItem::new_string(text));
    }
}

mod visual;
pub(crate) use visual::{Find, Move, Object, OnScreen, VisualKind, VisualStart};

#[cfg(test)]
mod tests;
