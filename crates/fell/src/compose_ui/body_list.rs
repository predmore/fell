//! Mount only the onscreen part of large drafts. The list measures wrapped
//! rows as they enter its viewport and keeps the scroll position in source
//! rows, so unseen text does not have to be laid out.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::*;

const OVERSCAN: Pixels = px(120.);
const ESTIMATED_ROW_HEIGHT: Pixels = px(20.);
const STYLE_CACHE_SIZE: usize = 256;
// Bound the work for a pasted paragraph with thousands of source lines.
const PARAGRAPH_LINES_PER_ITEM: usize = 32;

#[derive(Default)]
pub(super) struct LineStyles(RefCell<HashMap<String, Rc<[StyleSpan]>>>);

impl LineStyles {
    pub(super) fn get(&self, line: &str) -> Rc<[StyleSpan]> {
        let mut cache = self.0.borrow_mut();
        if let Some(spans) = cache.get(line) {
            return spans.clone();
        }
        let spans: Rc<[StyleSpan]> = line_styles(line).into();
        if cache.len() == STYLE_CACHE_SIZE {
            cache.clear();
        }
        cache.insert(line.to_owned(), spans.clone());
        spans
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Row {
    Raw(usize),
    Styled {
        index: usize,
        first: usize,
        count: usize,
        display: StyledRow,
        gap: bool,
    },
    Blank(usize),
    Signature,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StyledRow {
    Source,
    Joined,
    ParsedListItem,
    ParsedBlock,
}

impl Row {
    fn spans_rows(self) -> bool {
        matches!(self, Self::Styled { count, .. } if count > 1)
    }

    fn source_row(self, signature: Option<usize>) -> Option<usize> {
        match self {
            Self::Raw(row) | Self::Blank(row) | Self::Styled { first: row, .. } => Some(row),
            Self::Signature => signature,
        }
    }
}

pub(super) struct JoinedRows {
    first: usize,
    rows: Vec<JoinedRow>,
}

struct JoinedRow {
    start: usize,
    leading: usize,
    source: String,
}

impl JoinedRows {
    fn paragraph(lines: &[String], first: usize, quoted: bool) -> (String, Self) {
        let mut text = String::new();
        let mut start = 0;
        let rows = lines
            .iter()
            .enumerate()
            .map(|(index, source)| {
                let body = if quoted {
                    let body = source.strip_prefix('>').unwrap_or(source);
                    body.strip_prefix(' ').unwrap_or(body)
                } else {
                    source
                };
                if index > 0 {
                    text.push(' ');
                    start += 1;
                }
                let mut content = if index == 0 {
                    body.trim_start()
                } else {
                    body.trim()
                };
                if index + 1 == lines.len() {
                    content = content.trim_end();
                }
                let leading = source.len() - body.trim_start().len();
                let leading = source[..leading].chars().count();
                let row = JoinedRow {
                    start,
                    leading,
                    source: source.clone(),
                };
                text.push_str(content);
                start += content.chars().count();
                row
            })
            .collect();
        (text, Self { first, rows })
    }

    pub(super) fn position(&self, column: usize) -> (usize, &str, usize) {
        let index = self
            .rows
            .partition_point(|row| row.start <= column)
            .saturating_sub(1);
        let row = &self.rows[index];
        (
            self.first + index,
            &row.source,
            column - row.start + row.leading,
        )
    }
}

fn soft_paragraph(body: &BlockBody) -> bool {
    matches!(body, BlockBody::Paragraph { inlines, .. }
        if !inlines.iter().any(fell_core::compose::Inline::has_line_break))
}

fn joined_quote(body: &BlockBody) -> bool {
    matches!(body, BlockBody::Quote { blocks }
        if matches!(blocks.as_slice(), [block] if soft_paragraph(&block.body)))
}

fn inactive_rows(body: &BlockBody, count: usize) -> (StyledRow, usize) {
    if soft_paragraph(body) || joined_quote(body) {
        return (StyledRow::Joined, PARAGRAPH_LINES_PER_ITEM);
    }
    match body {
        BlockBody::List { items, .. } if items.len() == count => (StyledRow::ParsedListItem, 1),
        BlockBody::List { .. }
        | BlockBody::Paragraph { .. }
        | BlockBody::Quote { .. }
        | BlockBody::Image { .. } => (StyledRow::ParsedBlock, count.max(1)),
        _ => (StyledRow::Source, 1),
    }
}

/// The original source for a styled renderer's hit targets. Child block
/// offsets are local to the dequoted text, so quote recursion keeps a
/// separate offset for each line and retains the original editor row.
#[derive(Clone, Copy)]
pub(super) struct StyledSource<'a> {
    pub(super) lines: &'a [StyledLine<'a>],
    pub(super) view: &'a gpui::WeakEntity<ComposeView>,
}

#[derive(Clone, Copy)]
pub(super) struct StyledLine<'a> {
    pub(super) text: &'a str,
    original: &'a str,
    row: usize,
    offset: usize,
}

impl<'a> StyledLine<'a> {
    fn from_source(lines: &'a [String], first: usize) -> Vec<Self> {
        let mut offset = 0;
        lines
            .iter()
            .enumerate()
            .map(|(index, line)| {
                let row = Self {
                    text: line,
                    original: line,
                    row: first + index,
                    offset,
                };
                offset += line.len() + 1;
                row
            })
            .collect()
    }
}

impl<'a> StyledSource<'a> {
    pub(super) fn dequoted(self) -> Vec<StyledLine<'a>> {
        let mut offset = 0;
        let mut rows = Vec::new();
        for line in self.lines {
            let text = line.text.strip_prefix('>').unwrap_or(line.text);
            let text = text.strip_prefix(' ').unwrap_or(text);
            if rows.is_empty() && text.is_empty() {
                continue;
            }
            rows.push(StyledLine {
                text,
                offset,
                ..*line
            });
            offset += text.len() + 1;
        }
        rows
    }

    pub(super) fn block(self, range: Option<(usize, usize)>) -> Option<Self> {
        let (start, end) = range?;
        let first = self.lines.partition_point(|row| row.offset < start);
        let last = self.lines.partition_point(|row| row.offset < end);
        Some(Self {
            lines: &self.lines[first..last],
            ..self
        })
    }

    pub(super) fn clickable(self, element: gpui::Div, line: Option<&StyledLine<'_>>) -> gpui::Div {
        match line {
            Some(line) => {
                let element = row_clicks(
                    element.cursor_text(),
                    self.view.clone(),
                    line.row,
                    line.original.to_owned(),
                );
                #[cfg(test)]
                let element = element.debug_selector({
                    let row = line.row;
                    move || format!("compose-styled-source-{row}")
                });
                element
            }
            None => element,
        }
    }

    pub(super) fn paragraph_lines(
        self,
        break_rows: &'a [usize],
    ) -> impl Iterator<Item = &'a StyledLine<'a>> {
        std::iter::once(0)
            .chain(break_rows.iter().copied())
            .filter_map(move |row| self.lines.get(row))
    }
}

struct Document {
    text: String,
    doc: StyledDoc,
    starts: Vec<usize>,
}

impl Document {
    fn new(text: String) -> Self {
        let mut starts = vec![0];
        starts.extend(text.match_indices('\n').map(|(at, _)| at + 1));
        let mut doc = markdown_to_doc(&text);
        // An unclosed fence consumes the rest of the source. The Markdown
        // parser reports only the opening row's range in that case.
        if let Some(block) = doc.blocks.last_mut()
            && matches!(block.body, BlockBody::Code { .. })
            && let Some((start, end)) = block.source
            && text[start..end].trim_end_matches('\n').find('\n').is_none()
        {
            block.source = Some((start, text.len()));
        }
        Self { text, doc, starts }
    }

    /// The usual insert edit changes one freestanding paragraph. Keep
    /// all other parsed blocks and shift their source offsets. Anything
    /// that changes the block boundaries uses the document parser.
    fn update(&mut self, text: String, row: usize, line: &str) {
        if self.text == text {
            return;
        }
        if !self.update_paragraph(&text, row, line) {
            *self = Self::new(text);
        } else {
            self.text = text;
        }
    }

    fn update_paragraph(&mut self, text: &str, row: usize, line: &str) -> bool {
        let (Some(&start), Some(&end)) = (self.starts.get(row), self.starts.get(row + 1)) else {
            return false;
        };
        let next = start + line.len() + 1;
        if line == identity::SIGNATURE_SEPARATOR
            || self.text[start..end].strip_suffix('\n') == Some(identity::SIGNATURE_SEPARATOR)
            || Some(&self.text[..start]) != text.get(..start)
            || Some(&self.text[end..]) != text.get(next..)
        {
            return false;
        }
        let index = self
            .doc
            .blocks
            .partition_point(|block| block.source.is_some_and(|(_, end)| end <= start));
        let Some(block) = self.doc.blocks.get_mut(index) else {
            return false;
        };
        if block.source != Some((start, end)) || !matches!(block.body, BlockBody::Paragraph { .. })
        {
            return false;
        }
        let mut parsed = markdown_to_doc(&text[start..next]);
        let [updated] = parsed.blocks.as_mut_slice() else {
            return false;
        };
        if !matches!(updated.body, BlockBody::Paragraph { .. }) {
            return false;
        }
        std::mem::swap(&mut block.body, &mut updated.body);
        block.source = Some((start, next));
        let shift = next as isize - end as isize;
        for byte in &mut self.starts[row + 1..] {
            *byte = byte.saturating_add_signed(shift);
        }
        for block in &mut self.doc.blocks[index + 1..] {
            if let Some((start, end)) = &mut block.source {
                *start = start.saturating_add_signed(shift);
                *end = end.saturating_add_signed(shift);
            }
        }
        true
    }

    fn transfer_row(&self, row: usize, text: &str) -> usize {
        let Some(&start) = self.starts.get(row) else {
            return row;
        };
        if Some(&self.text[..start]) == text.get(..start) {
            return row;
        }
        let suffix = &self.text[start..];
        text.strip_suffix(suffix).map_or(row, |prefix| {
            prefix.bytes().filter(|&byte| byte == b'\n').count()
        })
    }

    fn row(&self, byte: usize) -> usize {
        self.starts.partition_point(|&start| start <= byte) - 1
    }
}

struct State {
    draft: SharedString,
    raw: bool,
    document: Option<Document>,
    rows: Rc<[Row]>,
    caret: Option<(usize, usize, Mode)>,
    signature: Option<usize>,
    revision: u64,
    viewport: gpui::Size<Pixels>,
    glide: Option<(Glide, f32)>,
    clock: motion::Clock,
}

pub(super) struct BodyList {
    list: gpui::ListState,
    state: RefCell<State>,
    pub(super) styles: LineStyles,
    viewport: Rc<Cell<gpui::Size<Pixels>>>,
    seek: Rc<Cell<Option<CaretSeek>>>,
}

#[derive(Clone, Copy)]
struct CaretSeek {
    item: usize,
    align_bottom: bool,
}

impl BodyList {
    /// Replace every row. Unmeasured rows reserve an estimated height, so
    /// wheel scrolling after a distant caret jump does not skip them.
    fn reset_rows(&self, count: usize) {
        self.list
            .reset_with_uniform_height(count, ESTIMATED_ROW_HEIGHT);
    }
}

impl Default for BodyList {
    fn default() -> Self {
        Self {
            list: gpui::ListState::new(0, gpui::ListAlignment::Top, OVERSCAN),
            state: RefCell::new(State {
                draft: "".into(),
                raw: false,
                document: None,
                rows: Rc::from([]),
                caret: None,
                signature: None,
                revision: 0,
                viewport: gpui::Size::default(),
                glide: None,
                clock: motion::Clock::default(),
            }),
            styles: LineStyles::default(),
            viewport: Rc::default(),
            seek: Rc::default(),
        }
    }
}

impl BodyList {
    pub(super) fn animating(&self) -> bool {
        self.state.borrow().glide.is_some()
    }

    pub(super) fn render(
        &self,
        compose: &ComposeView,
        snapshot: &Snapshot,
        family: &str,
        colors: Palette,
        view: gpui::WeakEntity<ComposeView>,
    ) -> gpui::Div {
        let mut state = self.state.borrow_mut();
        if state.draft != compose.draft_id {
            *state = State {
                draft: compose.draft_id.clone(),
                raw: compose.raw,
                document: None,
                rows: Rc::from([]),
                caret: None,
                signature: None,
                revision: 0,
                viewport: gpui::Size::default(),
                glide: None,
                clock: motion::Clock::default(),
            };
            self.reset_rows(0);
            self.seek.set(None);
        }

        let editor = &compose.editor;
        let selection = registers::Selection::visual(editor);
        let previous_top = self.list.logical_scroll_top();
        let mut previous_caret = state.caret;
        let mut top_row = state
            .rows
            .get(previous_top.item_ix)
            .and_then(|item| item.source_row(state.signature));
        let old_caret_item = state.caret.and_then(|(row, _, _)| {
            row_slot(
                &state.rows,
                row.min(state.signature.unwrap_or(usize::MAX)),
                state.signature,
            )
        });
        let old_caret_bounds = (state.raw == compose.raw)
            .then(|| old_caret_item.and_then(|index| self.list.bounds_for_item(index)))
            .flatten();
        let edits = body_edit_ranges(snapshot);
        let mut signature = signature_start(editor);
        let caret = (!editor.caret_hidden).then_some(editor.row);
        let mut caret_item = None;
        let mut rows = Vec::new();
        if compose.raw {
            rows.extend((0..signature.unwrap_or(editor.lines.len())).map(Row::Raw));
            caret_item = caret.filter(|row| *row < rows.len());
        } else {
            let mut text = editor.text();
            signature = signature.filter(|row| {
                let start = cursor_byte(&text, *row, 0);
                if edits.iter().all(|(_, end, _, _)| *end <= start) {
                    text.truncate(start);
                    true
                } else {
                    false
                }
            });
            if let Some(document) = &mut state.document {
                top_row = top_row.map(|row| document.transfer_row(row, &text));
                previous_caret = previous_caret
                    .map(|(row, col, mode)| (document.transfer_row(row, &text), col, mode));
                document.update(text, editor.row, &editor.lines[editor.row]);
            } else {
                state.document = Some(Document::new(text));
            }
            let document = state.document.as_ref().unwrap();
            let mut next_line = 0;
            let mut previous = None;
            let mut previous_blank = false;
            for (index, block) in document.doc.blocks.iter().enumerate() {
                let (start, end) = block.source.unwrap_or_default();
                let first = document.row(start);
                for row in next_line..first {
                    if caret == Some(row) {
                        caret_item = Some(rows.len());
                    }
                    rows.push(Row::Blank(row));
                    previous_blank = true;
                }
                next_line = document.row(end.saturating_sub(1)) + 1;
                let (inactive, mut chunk_size) = inactive_rows(&block.body, next_line - first);
                let touched = edits
                    .iter()
                    .any(|(from, to, _, _)| start < *to && end > *from);
                let edit_whole_block = inactive == StyledRow::ParsedBlock
                    && (touched
                        || caret.is_some_and(|row| (first..next_line).contains(&row))
                        || selection.is_some_and(|selection| {
                            selection.touches_rows(first, next_line - first)
                        }));
                if edit_whole_block {
                    chunk_size = chunk_size.min(PARAGRAPH_LINES_PER_ITEM);
                }
                let paragraph = matches!(block.body, BlockBody::Paragraph { .. });
                let body = Some(&block.body);
                let gap = !rows.is_empty() && !previous_blank && !joins_previous(previous, body);
                for chunk in (first..next_line).step_by(chunk_size) {
                    let count = (next_line - chunk).min(chunk_size);
                    let has_caret = caret.is_some_and(|row| (chunk..chunk + count).contains(&row));
                    if has_caret {
                        caret_item = Some(rows.len());
                    }
                    let selected =
                        selection.is_some_and(|selection| selection.touches_rows(chunk, count));
                    rows.push(Row::Styled {
                        index,
                        first: chunk,
                        count,
                        display: if edit_whole_block
                            || touched
                            || selected
                            || has_caret && (count > 1 || !paragraph)
                        {
                            StyledRow::Source
                        } else {
                            inactive
                        },
                        gap: gap && chunk == first,
                    });
                }
                previous = body;
                previous_blank = false;
            }
            for row in next_line..signature.unwrap_or(editor.lines.len()) {
                if caret == Some(row) {
                    caret_item = Some(rows.len());
                }
                rows.push(Row::Blank(row));
            }
        }
        if signature.is_some() || compose.identity_display.footer().is_some() {
            if caret
                .zip(signature)
                .is_some_and(|(row, start)| row >= start)
            {
                caret_item = Some(rows.len());
            }
            rows.push(Row::Signature);
        }
        let caret_position = caret.map(|row| (row, editor.col, editor.mode));
        let viewport = self.viewport.get();
        let draft_changed = state.revision != snapshot.revision;
        let follow = state.raw != compose.raw
            || state.caret != caret_position
            || draft_changed
            || state.viewport != viewport;
        state.revision = snapshot.revision;
        // GPUI drops every row's height estimate when the list's width
        // changes, including its first layout. Restore it on the next frame,
        // which the viewport probe requests.
        if state.viewport.width != viewport.width {
            self.list
                .clone()
                .with_uniform_item_height(ESTIMATED_ROW_HEIGHT);
        }
        state.viewport = viewport;
        if follow {
            state.glide = None;
        }
        if state.glide.is_none() {
            state.clock.idle();
        }
        let now = state.clock.frame(Instant::now());
        if let Some((glide, drawn)) = state.glide {
            let next = if compose.motion.enabled() {
                glide.value(now)
            } else {
                glide.to
            };
            self.list.scroll_by(px(next - drawn));
            state.glide = (compose.motion.enabled() && glide.running(now)).then_some((glide, next));
        }
        let previous_row = previous_caret.map(|(row, _, _)| row);
        let moved_down = caret
            .zip(previous_row)
            .is_some_and(|(next, prev)| next > prev);
        let multi_row = caret_item.is_some_and(|index| rows[index].spans_rows());
        let old_multi_row = old_caret_item.is_some_and(|index| state.rows[index].spans_rows());
        let target_bounds = if multi_row || old_multi_row {
            caret_item.and_then(|index| self.list.bounds_for_item(index))
        } else if caret == previous_row {
            old_caret_bounds
        } else if rows.as_slice() == state.rows.as_ref() {
            caret_item.and_then(|index| self.list.bounds_for_item(index))
        } else {
            caret.zip(previous_row).and_then(|(row, previous)| {
                let delta = row as isize - previous as isize;
                (delta.abs() == 1)
                    .then_some(old_caret_bounds)
                    .flatten()
                    .map(|mut bounds| {
                        bounds.origin.y += body_line_height(compose.ui_px) * delta as f32;
                        bounds
                    })
            })
        }
        .or_else(|| caret_item.and_then(|index| self.list.bounds_for_item(index)))
        .filter(|_| state.raw == compose.raw);
        state.caret = caret_position;
        if state.raw != compose.raw {
            self.reset_rows(rows.len());
        } else if state.rows.as_ref() != rows {
            let prefix = state
                .rows
                .iter()
                .zip(&rows)
                .take_while(|(a, b)| a == b)
                .count();
            let suffix = state.rows[prefix..]
                .iter()
                .rev()
                .zip(rows[prefix..].iter().rev())
                .take_while(|(a, b)| a == b)
                .count();
            let top = self.list.logical_scroll_top();
            let inserted = rows.len() - prefix - suffix;
            self.list
                .splice(prefix..state.rows.len() - suffix, inserted);
            if inserted > 0 {
                // Rows the list has not measured count as zero height, so
                // wheel scrolling would skip new rows away from the caret,
                // such as an agent's edit. Give them GPUI's estimate.
                self.list
                    .clone()
                    .with_uniform_item_height(ESTIMATED_ROW_HEIGHT);
            }
            if let Some(item_ix) = top_row.and_then(|row| row_slot(&rows, row, signature)) {
                self.list.scroll_to(gpui::ListOffset { item_ix, ..top });
            }
        }
        state.raw = compose.raw;
        state.signature = signature;
        state.rows = rows.into();
        let rows = state.rows.clone();
        let align_downward_edit = draft_changed
            && moved_down
            && caret_item.is_some_and(|index| index >= self.list.logical_scroll_top().item_ix);
        let retry = self
            .seek
            .take()
            .filter(|seek| caret_item == Some(seek.item));
        let mut align_bottom = false;
        if let Some(seek) = retry {
            self.list.scroll_to(gpui::ListOffset {
                item_ix: seek.item,
                offset_in_item: px(0.),
            });
            align_bottom = seek.align_bottom;
            state.glide = None;
        } else if let Some(index) = caret_item.filter(|_| follow) {
            // A later key owns the destination. Reveal a clipped caret on
            // its key frame, and ease the extra breathing room while it is
            // already visible. The text row measures a tall wrapped caret.
            if let Some(row) = target_bounds {
                let top = self.list.viewport_bounds().top();
                let bottom = top + viewport.height - px(8.);
                if !multi_row && row.size.height < viewport.height {
                    let to_reveal = if row.top() < top {
                        row.top() - top
                    } else {
                        (row.bottom() - bottom).max(px(0.))
                    };
                    self.list.scroll_by(to_reveal);
                    if moved_down && to_reveal >= px(0.) {
                        let margin = body_line_height(compose.ui_px)
                            .min((viewport.height - row.size.height - px(8.)).max(px(0.)));
                        let extra =
                            (row.bottom() - to_reveal + margin - bottom).clamp(px(0.), margin);
                        state.glide = Glide::start(
                            &compose.motion,
                            0.,
                            f32::from(extra),
                            0.,
                            motion::SLIDE,
                            now,
                        )
                        .map(|glide| (glide, 0.));
                    }
                } else if row.top() >= bottom || row.bottom() <= top {
                    align_bottom = align_downward_edit && row.top() >= bottom;
                    self.list.scroll_to(gpui::ListOffset {
                        item_ix: index,
                        offset_in_item: px(0.),
                    });
                }
            } else {
                // Unseen rows have no measured height. Jump directly to
                // the source row so its wrapped caret can request a reveal.
                align_bottom = align_downward_edit;
                self.list.scroll_to(gpui::ListOffset {
                    item_ix: index,
                    offset_in_item: px(0.),
                });
            }
        }
        let gliding = state.glide.is_some();
        drop(state);

        let text_px = compose.ui_px;
        let links = draft_links(snapshot);
        let attachments = snapshot.attachments.clone();
        let raw_view = compose.raw;
        let font = gpui::font(if raw_view { "monospace" } else { family }.to_owned());
        let focused = compose.focused_hunk;
        let scroll_view = view.clone();
        self.list.set_scroll_handler(move |_, _, cx| {
            if let Some(entity) = scroll_view.upgrade() {
                let body = &entity.read(cx).body_list;
                body.seek.set(None);
                body.state.borrow_mut().glide = None;
            }
        });
        let seen_caret = Rc::new(Cell::new(false));
        let row_seen = seen_caret.clone();
        let list = gpui::list(self.list.clone(), move |index, window, cx| {
            let Some(entity) = view.upgrade() else {
                return div().into_any_element();
            };
            let compose = entity.read(cx);
            let editor = &compose.editor;
            let paint = SourcePaint {
                colors,
                text_px,
                font: font.clone(),
                view: view.clone(),
                row: editor.row,
                window,
                list_prefix: ("", 0.),
                signature_swap: compose.identity_display.footer(),
                line_styles: Some(&compose.body_list.styles),
                interactive: true,
                follow_caret: (follow || retry.is_some()).then(|| {
                    if align_bottom {
                        // The list's py_2 padding is not part of its content.
                        let padding = gpui::rems(0.5).to_pixels(window.rem_size()) * 2.;
                        super::CaretFollow::Bottom(viewport.height - padding)
                    } else {
                        super::CaretFollow::Reveal
                    }
                }),
                selection,
            };
            let row = match rows[index] {
                Row::Raw(row) => {
                    let cursor = (caret == Some(row)).then_some(editor.col);
                    let paint = SourcePaint { row, ..paint };
                    raw_line(
                        &editor.lines[row],
                        cursor,
                        Urls::Source,
                        editor.mode,
                        false,
                        &paint,
                    )
                    .font_family(font.family.clone())
                    .into_any_element()
                }
                Row::Blank(row) => {
                    let paint = SourcePaint { row, ..paint };
                    raw_line(
                        &editor.lines[row],
                        (caret == Some(row)).then_some(editor.col),
                        Urls::Source,
                        editor.mode,
                        false,
                        &paint,
                    )
                    .into_any_element()
                }
                Row::Signature => {
                    signature_view(editor, signature, (!raw_view).then_some(links), &paint)
                        .unwrap_or_else(|| div().into_any_element())
                }
                Row::Styled {
                    index,
                    first,
                    count,
                    display,
                    gap,
                } => {
                    let state = compose.body_list.state.borrow();
                    let document = state.document.as_ref().unwrap();
                    let block = &document.doc.blocks[index];
                    let (start, end) = block.source.unwrap_or_default();
                    let paragraph = matches!(block.body, BlockBody::Paragraph { .. });
                    let markup = Paint {
                        attachments: Some(&attachments),
                        ..Paint::compose(links, text_px)
                    };
                    let source_line = &editor.lines[first];
                    let painted = if count == 1
                        && paragraph
                        && (caret == Some(first) || source_line.trim() == source_line)
                        && !edits
                            .iter()
                            .any(|(from, to, _, _)| start < *to && end > *from)
                    {
                        let paint = SourcePaint {
                            row: first,
                            ..paint
                        };
                        let cursor = (caret == Some(first)).then_some(editor.col);
                        let urls = if cursor.is_some() {
                            Urls::Source
                        } else {
                            Urls::Fold(links)
                        };
                        raw_line(
                            &editor.lines[first],
                            cursor,
                            urls,
                            editor.mode,
                            false,
                            &paint,
                        )
                    } else if display == StyledRow::Joined {
                        let quoted = joined_quote(&block.body);
                        let (line, rows) = JoinedRows::paragraph(
                            &editor.lines[first..first + count],
                            first,
                            quoted,
                        );
                        let styles = compose.body_list.styles.get(&line);
                        let mut paint = paint;
                        // Selected chunks take the source path, where every
                        // displayed line has its own source coordinates.
                        paint.selection = None;
                        if quoted {
                            paint.colors.fg = colors.dim;
                        }
                        let source = Source {
                            line: &line,
                            cursor: None,
                            mode: editor.mode,
                        };
                        let row = clickable_source_line(
                            source,
                            &styles,
                            Urls::Fold(links),
                            false,
                            &paint,
                            false,
                            Some(rows),
                        );
                        if quoted {
                            quote_surface(colors).child(row)
                        } else {
                            row
                        }
                    } else if display == StyledRow::Source {
                        let chunk_start = document.starts[first];
                        let chunk_end = document
                            .starts
                            .get(first + count)
                            .copied()
                            .unwrap_or(end)
                            .min(end);
                        let touched = edits
                            .iter()
                            .filter(|(from, to, _, _)| start < *to && end > *from)
                            .collect::<Vec<_>>();
                        let measure =
                            |text: &str| super::text_px(window, text, text_px, &font.family);
                        let room = f32::from(window.viewport_size().width) - 56. - measure("was");
                        let wrapped = |text: &str| break_lines(text, room, &measure);
                        raw_source_block_at(
                            block,
                            &document.text,
                            SourceRows {
                                start: chunk_start,
                                end: chunk_end,
                                row: first,
                                first_item: first - document.row(start),
                            },
                            editor,
                            &touched,
                            focused,
                            links,
                            &paint,
                            &wrapped,
                        )
                    } else {
                        let lines =
                            StyledLine::from_source(&editor.lines[first..first + count], first);
                        let source = StyledSource {
                            lines: &lines,
                            view: &view,
                        };
                        let item = (display == StyledRow::ParsedListItem)
                            .then(|| first - document.row(start));
                        render_parsed_row(block, &compose.folder, markup, colors, source, item)
                            .w(compose_body_width(window))
                    };
                    painted.when(gap, |row| row.pt_2()).into_any_element()
                }
            };
            if follow && caret_item == Some(index) {
                let seen = row_seen.clone();
                div()
                    .relative()
                    .child(row)
                    .child(
                        gpui::canvas(move |_, _, _| seen.set(true), |_, _, _, _| {})
                            .absolute()
                            .inset_0(),
                    )
                    .into_any_element()
            } else {
                row
            }
        });
        let measured = self.viewport.clone();
        let seek = self.seek.clone();
        let missing = caret_item.filter(|_| follow && retry.is_none());
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(
                gpui::canvas(
                    move |bounds, window, _| {
                        if measured.replace(bounds.size) != bounds.size || gliding {
                            window.request_animation_frame();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .child(list.flex_1().min_h_0().py_2())
            .children(missing.map(|index| {
                gpui::canvas(
                    move |bounds, window, _| {
                        // A large reflow can put the caret beyond the rows
                        // the list just measured. Seek it once on the next frame.
                        if !seen_caret.get() && bounds.size.height > px(0.) {
                            seek.set(Some(CaretSeek {
                                item: index,
                                align_bottom: align_downward_edit,
                            }));
                            window.request_animation_frame();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
            }))
    }
}

fn render_parsed_row(
    block: &fell_core::compose::Block,
    folder: &Path,
    paint: Paint<'_>,
    colors: Palette,
    source: StyledSource<'_>,
    item: Option<usize>,
) -> gpui::Div {
    if let (
        BlockBody::List {
            ordered,
            start,
            items,
        },
        Some(item),
    ) = (&block.body, item)
    {
        let row = styled_list(paint).child(styled_list_item(
            *ordered,
            *start,
            item,
            &items[item],
            paint,
            colors,
        ));
        source.clickable(row, source.lines.first())
    } else {
        render_block_with_source(block, folder, paint, colors, Some(source))
    }
}

fn row_slot(rows: &[Row], row: usize, signature: Option<usize>) -> Option<usize> {
    let index = rows
        .partition_point(|item| item.source_row(signature).is_some_and(|first| first <= row))
        .checked_sub(1)?;
    let item = rows[index];
    let first = item.source_row(signature)?;
    let count = match item {
        Row::Styled { count, .. } => count,
        _ => 1,
    };
    (row - first < count).then_some(index)
}

pub(super) fn row_clicks(
    element: gpui::Div,
    view: gpui::WeakEntity<ComposeView>,
    row: usize,
    line: String,
) -> gpui::Div {
    let click = move |middle: bool, cx: &mut gpui::App| {
        let _ = view.update(cx, |this, cx| {
            if this.place_source_cursor(row, &line, 0, cx) && middle {
                this.paste_primary(cx);
            }
        });
    };
    let middle = click.clone();
    element
        .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| click(false, cx))
        .on_mouse_down(gpui::MouseButton::Middle, move |_, _, cx| {
            cx.stop_propagation();
            middle(true, cx);
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compose_ui::tests::compose_review_fixture;

    fn bounds_for_row(compose: &ComposeView, row: usize) -> gpui::Bounds<Pixels> {
        let body = &compose.body_list;
        let state = body.state.borrow();
        let item = row_slot(&state.rows, row, state.signature).expect("source row has a list item");
        body.list.bounds_for_item(item).unwrap_or_else(|| {
            panic!(
                "source row {row} (list item {item}) has no bounds at scroll offset {:?}",
                body.list.logical_scroll_top(),
            )
        })
    }

    #[test]
    fn consecutive_blank_rows_keep_the_same_height_with_the_caret() {
        let (_root, folder, hub) =
            compose_review_fixture("First paragraph.\n\n\nNext paragraph.\n");
        let mut app = gpui::TestAppContext::single();
        let (view, cx) = app.add_window_view(|_, cx| {
            let mut compose = ComposeView::new(hub, "draft", folder, cx);
            compose.field = Field::Body;
            compose.editor.row = 0;
            compose
        });
        let before = view.read_with(cx, |compose, _| {
            [1, 2, 3].map(|row| bounds_for_row(compose, row))
        });
        for row in 1..=2 {
            cx.simulate_keystrokes("j");
            let after = view.read_with(cx, |compose, _| {
                assert_eq!(compose.editor.row, row);
                [1, 2, 3].map(|row| bounds_for_row(compose, row))
            });
            assert_eq!(after, before);
        }
    }

    #[test]
    fn moving_focus_to_a_header_keeps_empty_and_signed_bodies_steady() {
        for (source, last_row) in [("", 0), ("\n\n-- \nStudio\n", 2)] {
            let (_root, folder, hub) = compose_review_fixture(source);
            let mut app = gpui::TestAppContext::single();
            let (view, cx) = app.add_window_view(|_, cx| {
                let mut compose = ComposeView::new(hub, "draft", folder, cx);
                compose.editor.row = 0;
                compose
            });
            let bounds = |compose: &ComposeView| {
                (0..=last_row)
                    .map(|row| bounds_for_row(compose, row))
                    .collect::<Vec<_>>()
            };
            let before = view.read_with(cx, |compose, _| bounds(compose));
            view.update(cx, |compose, cx| {
                compose.focus_header(Field::Subject);
                cx.notify();
            });
            cx.run_until_parked();
            assert_eq!(view.read_with(cx, |compose, _| bounds(compose)), before);
        }
    }

    #[test]
    fn a_large_paste_into_the_body_keeps_the_previous_lines_in_view() {
        let body = format!(
            "Before the paste.\n\n{}",
            "Original paragraph.\n\n".repeat(100)
        );
        let (_root, folder, hub) = compose_review_fixture(&body);
        let mut app = gpui::TestAppContext::single();
        let (view, cx) = app.add_window_view(|_, cx| {
            let mut compose = ComposeView::new(hub, "draft", folder, cx);
            compose.field = Field::Body;
            compose.editor.row = 0;
            compose.editor.col = 0;
            compose.editor.mode = Mode::Insert;
            compose
        });
        let paste = format!(
            "{}{}",
            "Inserted paragraph.\n\n".repeat(100),
            "Wrapped text ".repeat(25)
        );
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(paste));
        cx.simulate_keystrokes("ctrl-v");
        view.read_with(cx, |compose, _| {
            assert_eq!(compose.editor.row, 200);
            let row = bounds_for_row(compose, compose.editor.row);
            let previous = bounds_for_row(compose, compose.editor.row - 2);
            let viewport = compose.body_list.list.viewport_bounds();
            assert!(previous.top() >= viewport.top());
            assert!(row.top() > previous.bottom());
            assert!(row.top() > viewport.top() + viewport.size.height / 2.);
            assert!(row.bottom() <= viewport.bottom());
        });
    }

    #[test]
    fn a_counted_jump_reveals_the_destination_at_the_top() {
        let body = "Original paragraph.\n\n".repeat(100);
        let (_root, folder, hub) = compose_review_fixture(&body);
        let mut app = gpui::TestAppContext::single();
        let (view, cx) = app.add_window_view(|_, cx| ComposeView::new(hub, "draft", folder, cx));

        cx.simulate_keystrokes("1 0 1 shift-g->G");
        view.read_with(cx, |compose, _| {
            assert_eq!(compose.editor.row, 100);
            let row = bounds_for_row(compose, compose.editor.row);
            let viewport = compose.body_list.list.viewport_bounds();
            assert_eq!(row.top(), viewport.top());
        });
    }

    #[test]
    fn a_single_line_edit_reuses_the_other_paragraphs_and_shifts_their_ranges() {
        let initial = "Hello **draft**.\n\nKeep this paragraph.\n\nLast.\n";
        let edited = "Hi **ready**.\n\nKeep this paragraph.\n\nLast.\n";
        let mut document = Document::new(initial.into());
        let BlockBody::Paragraph { inlines, .. } = &document.doc.blocks[1].body else {
            panic!("expected paragraph");
        };
        let stable = inlines.as_ptr();

        document.update(edited.into(), 0, "Hi **ready**.");

        let BlockBody::Paragraph { inlines, .. } = &document.doc.blocks[1].body else {
            panic!("expected paragraph");
        };
        assert_eq!(inlines.as_ptr(), stable);
        assert_eq!(document.doc, markdown_to_doc(edited));
        assert_eq!(document.starts, Document::new(edited.into()).starts);
    }

    #[test]
    fn edits_that_merge_or_change_blocks_use_the_normal_parser() {
        let mut document = Document::new("One.\n\nTwo.\n".into());
        for (source, row, line) in [
            ("One.\nBetween.\nTwo.\n", 1, "Between."),
            ("One.\n# Between\nTwo.\n", 1, "# Between"),
            ("One.\n\n![chart](figure.png)\n", 2, "![chart](figure.png)"),
            ("One.\n\nTwo.\n", 2, "Two."),
        ] {
            document.update(source.into(), row, line);
            assert_eq!(document.doc, markdown_to_doc(source));
        }
    }

    #[test]
    fn a_viewport_row_translates_past_an_edit_above_it() {
        let before = Document::new("One.\n\nTwo.\n\nThree.\n".into());
        let new = "New.\n\nOne.\n\nTwo.\n\nThree.\n";
        assert_eq!(before.transfer_row(4, new), 6);
    }

    #[test]
    fn a_joined_paragraph_maps_each_visible_run_to_its_source_row() {
        let lines = ["First **part**.".to_owned(), "  Second part.  ".to_owned()];
        let (text, rows) = JoinedRows::paragraph(&lines, 7, false);
        assert_eq!(text, "First **part**. Second part.");
        assert_eq!(rows.position(6), (7, lines[0].as_str(), 6));
        assert_eq!(rows.position(16), (8, lines[1].as_str(), 2));
        assert_eq!(rows.position(23), (8, lines[1].as_str(), 9));
    }

    fn assert_parsed_rendering_matches_main(
        body: &'static str,
        block_index: usize,
        source_override: Option<&'static str>,
        markers: &[&'static str],
        clickable_rows: &[&'static str],
    ) {
        struct Comparison {
            body: &'static str,
            block_index: usize,
            source_override: Option<&'static str>,
            viewport: bool,
        }

        impl gpui::Render for Comparison {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let doc = Document::new(self.body.into());
                let block = &doc.doc.blocks[self.block_index];
                let (start, end) = block.source.unwrap();
                let source = self.source_override.unwrap_or(&self.body[start..end]);
                let lines: Vec<_> = source.lines().map(str::to_owned).collect();
                let colors = palette(ThemeKind::Dark);
                let paint = Paint::compose(Links::Label, 15.);
                let mut column = div().flex().flex_col();
                if self.viewport {
                    let (display, rows_per_item) = inactive_rows(&block.body, lines.len());
                    assert!(matches!(
                        display,
                        StyledRow::ParsedBlock | StyledRow::ParsedListItem
                    ));
                    let view = gpui::WeakEntity::new_invalid();
                    for (index, chunk) in lines.chunks(rows_per_item).enumerate() {
                        let lines = StyledLine::from_source(chunk, index * rows_per_item);
                        column = column.child(render_parsed_row(
                            block,
                            Path::new(""),
                            paint,
                            colors,
                            StyledSource {
                                lines: &lines,
                                view: &view,
                            },
                            (display == StyledRow::ParsedListItem).then_some(index),
                        ));
                    }
                } else {
                    column = column.child(render_block(block, Path::new(""), paint, colors));
                }
                column
                    .w(px(200.))
                    .text_size(px(15.))
                    .line_height(body_line_height(15.))
                    .debug_selector(|| "style-parity".into())
            }
        }

        let mut app = gpui::TestAppContext::single();
        let (view, cx) = app.add_window_view(|_, _| Comparison {
            body,
            block_index,
            source_override,
            viewport: false,
        });
        let baseline = cx.debug_bounds("style-parity").unwrap();
        let marker_bounds: Vec<_> = markers
            .iter()
            .map(|marker| cx.debug_bounds(marker).unwrap())
            .collect();
        view.update(cx, |view, cx| {
            view.viewport = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("style-parity").unwrap(), baseline);
        for (marker, expected) in markers.iter().zip(marker_bounds) {
            assert_eq!(cx.debug_bounds(marker).unwrap(), expected);
        }
        for selector in clickable_rows {
            assert!(cx.debug_bounds(selector).is_some(), "{selector}");
        }
    }

    #[test]
    fn inactive_lists_keep_the_parsed_markers_after_a_continuation() {
        assert_parsed_rendering_matches_main(
            "7. First item with some continuation text.\n8. Second item.\n9. Third item.\n",
            0,
            Some(
                "7. First item\n   with some continuation text.\n8. Second item.\n9. Third item.\n",
            ),
            &[
                "compose-styled-marker-7.",
                "compose-styled-marker-8.",
                "compose-styled-marker-9.",
            ],
            &[
                "compose-styled-source-0",
                "compose-styled-source-2",
                "compose-styled-source-3",
            ],
        );
        assert_parsed_rendering_matches_main(
            "7. First item.\n   Continuation.\n8. Second item.\n21. Third item.\n",
            2,
            None,
            &["compose-styled-marker-8.", "compose-styled-marker-9."],
            &["compose-styled-source-0", "compose-styled-source-1"],
        );
    }

    #[test]
    fn inactive_paragraphs_keep_sent_hard_breaks_in_the_shared_layout() {
        for body in ["First  \n**Second.**\n", "First\\\n**Second.**\n"] {
            let doc = markdown_to_doc(body);
            assert!(
                fell_core::compose::doc_to_html(&doc).contains("First<br><strong>Second.</strong>")
            );
            assert_parsed_rendering_matches_main(
                body,
                0,
                None,
                &[],
                &["compose-styled-source-0", "compose-styled-source-1"],
            );
        }
    }

    #[test]
    fn an_inactive_link_label_keeps_its_hard_break_and_source_rows() {
        assert_parsed_rendering_matches_main(
            "[the\\\nnotes](https://example.com)\n",
            0,
            None,
            &[],
            &["compose-styled-source-0", "compose-styled-source-1"],
        );
    }

    #[test]
    fn inactive_hard_breaks_skip_code_spans_when_mapping_to_source() {
        assert_parsed_rendering_matches_main(
            "> > `code\\\n> > continuation` **first\\\n> > second**\n",
            0,
            None,
            &[],
            &["compose-styled-source-0", "compose-styled-source-2"],
        );
    }

    #[test]
    fn editing_an_explicit_hard_break_keeps_the_next_block_steady() {
        let (_root, folder, hub) = compose_review_fixture("First\\\nSecond\n\nAfter\n");
        let mut app = gpui::TestAppContext::single();
        let (view, cx) = app.add_window_view(|_, cx| {
            let mut compose = ComposeView::new(hub, "draft", folder, cx);
            compose.editor.row = 3;
            compose
        });
        let position = |cx: &gpui::VisualTestContext| {
            view.read_with(cx, |compose, _| bounds_for_row(compose, 3).top())
        };
        let inactive = position(cx);
        cx.simulate_keystrokes("g g");
        view.read_with(cx, |compose, _| assert_eq!(compose.editor.row, 0));
        assert_eq!(position(cx), inactive);
        cx.simulate_keystrokes("shift-g->G");
        assert_eq!(position(cx), inactive);
    }

    #[test]
    fn inactive_quotes_keep_reflow_and_lists_in_the_shared_layout() {
        assert_parsed_rendering_matches_main(
            "> A first paragraph long enough to wrap in a narrow window.\n> Its continuation stays in flow.\n>\n> The second paragraph comes before the list.\n> 3. Check the route.\n> 4. Confirm the date.\n",
            0,
            None,
            &["compose-styled-marker-3.", "compose-styled-marker-4."],
            &[
                "compose-styled-source-0",
                "compose-styled-source-3",
                "compose-styled-source-4",
                "compose-styled-source-5",
            ],
        );
    }

    #[test]
    fn scrolling_across_unmeasured_rows_keeps_the_source_anchor() {
        let body = BodyList::default();
        body.reset_rows(5_000);
        body.list.scroll_to(gpui::ListOffset {
            item_ix: 4_900,
            offset_in_item: px(0.),
        });

        body.list.scroll_by(-ESTIMATED_ROW_HEIGHT * 16.);

        assert_eq!(body.list.logical_scroll_top().item_ix, 4_884);
    }

    #[test]
    fn rows_spliced_in_later_get_the_estimate() {
        let body = BodyList::default();
        body.reset_rows(100);
        // An edit away from the caret inserts rows GPUI has not measured.
        body.list.splice(40..40, 4);
        body.list
            .clone()
            .with_uniform_item_height(ESTIMATED_ROW_HEIGHT);
        body.list.scroll_to(gpui::ListOffset {
            item_ix: 60,
            offset_in_item: px(0.),
        });

        body.list.scroll_by(-ESTIMATED_ROW_HEIGHT * 18.);

        assert_eq!(body.list.logical_scroll_top().item_ix, 42);
    }

    #[test]
    fn an_unclosed_fence_accounts_for_every_source_row() {
        let document = Document::new("```\ncode\n\nmore code\n".into());
        let (start, end) = document.doc.blocks[0].source.unwrap();
        assert_eq!((start, end), (0, document.text.len()));
        assert_eq!(document.row(end - 1), 3);
    }
}
