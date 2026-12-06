use std::collections::{HashMap, HashSet};

use super::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct CornerEdges {
    pub left: Pixels,
    pub right: Pixels,
}

impl CornerEdges {
    pub(super) fn at(leaf: &Leaf, offset: usize, saved: Option<Self>, window: &Window) -> Self {
        let (left, right) = leaf.glyph_edges(offset, window);
        saved.map_or(Self { left, right }, |saved| saved.shift(left))
    }

    pub(super) fn shift(self, x: Pixels) -> Self {
        Self {
            left: self.left + x,
            right: self.right + x,
        }
    }

    pub(super) fn center(self) -> Pixels {
        (self.left + self.right) / 2.
    }
}

pub(super) struct Block {
    anchor: TextPoint,
    head: TextPoint,
    to_end: bool,
    edges: [Option<CornerEdges>; 2],
    geometry: Vec<LeafGeometry>,
    bounds: Bounds<Pixels>,
    rows: Vec<BlockRow>,
    pub(super) ranges: HashMap<usize, Rc<[Range<usize>]>>,
    pub(super) head_on_right: bool,
}

struct LeafGeometry {
    at: usize,
    id: LeafId,
    bounds: Bounds<Pixels>,
    line_height: Pixels,
    text: SharedString,
    lines: Lines,
}

impl LeafGeometry {
    fn matches(&self, at: usize, leaf: &Leaf, bounds: Bounds<Pixels>) -> bool {
        if self.at != at
            || self.id != leaf.id
            || self.bounds != bounds
            || self.line_height != leaf.line_height
        {
            return false;
        }
        match (&self.lines, &leaf.lines) {
            (
                Lines::Mail {
                    wrapped: a, rtl, ..
                },
                Lines::Mail {
                    wrapped: b,
                    rtl: next_rtl,
                    ..
                },
            ) => Rc::ptr_eq(a, b) && rtl == next_rtl,
            (
                Lines::Pre {
                    rows: a,
                    font,
                    font_size,
                },
                Lines::Pre {
                    rows: b,
                    font: next_font,
                    font_size: next_size,
                },
            ) => font == next_font && font_size == next_size && a == b && self.text == leaf.text,
            (Lines::Header { layout: a, .. }, Lines::Header { layout: b, .. }) => Arc::ptr_eq(a, b),
            (Lines::Object(a), Lines::Object(b)) => a == b,
            _ => false,
        }
    }
}

struct BlockLine {
    at: usize,
    left: Pixels,
    ranges: Vec<Range<usize>>,
}

struct BlockRow {
    top: Pixels,
    lines: Vec<BlockLine>,
}

struct TableLine {
    top: Pixels,
    parent: Option<(u32, u32)>,
    quote: u8,
    depth: Option<u8>,
    fields: Vec<Option<(Pixels, String)>>,
}

impl TableLine {
    fn push(&mut self, column: usize, text: &str, depth: u8) {
        let Some(Some((_, field))) = self.fields.get_mut(column) else {
            return;
        };
        let text = text.trim_end();
        if text.is_empty() {
            return;
        }
        self.depth.get_or_insert(depth);
        if field.is_empty() {
            field.push_str(text);
        } else {
            field.push(' ');
            field.push_str(text.trim_start());
        }
    }

    fn finish(self) -> (Pixels, QuoteLine) {
        let mut fields: Vec<_> = self.fields.into_iter().flatten().collect();
        fields.sort_by(|a, b| f32::from(a.0).total_cmp(&f32::from(b.0)));
        let mut text = fields
            .into_iter()
            .map(|(_, text)| text)
            .collect::<Vec<_>>()
            .join("\t");
        text.truncate(text.trim_end().len());
        (
            self.top,
            QuoteLine {
                depth: self.depth.unwrap_or(self.quote),
                text,
            },
        )
    }
}

impl Block {
    fn matches(&self, selection: &Selection) -> bool {
        self.anchor == selection.anchor.0
            && self.head == selection.head
            && self.to_end == selection.block_to_end
            && self.edges == selection.block_edges
    }

    pub(super) fn update(
        state: &State,
        previous: Option<Self>,
        selection: &Selection,
        window: &Window,
    ) -> Option<Self> {
        if selection.unit != Unit::Block {
            return None;
        }
        let anchor = state.resolve(&selection.anchor.0)?;
        let head = state.resolve(&selection.head)?;
        let first = &state.leaves[anchor.0];
        let last = &state.leaves[head.0];
        if !first.keyed() || !last.keyed() || first.group != last.group {
            return None;
        }

        // Store geometry relative to the anchor so scrolling reuses the block.
        let leaves = || {
            state.leaves.iter().enumerate().filter_map(|(at, leaf)| {
                if !leaf.keyed() || leaf.group != last.group {
                    return None;
                }
                let mut bounds = leaf.bounds;
                bounds.origin -= first.bounds.origin;
                Some((at, leaf, bounds))
            })
        };
        if let Some(block) = previous
            && block.matches(selection)
        {
            let mut old = block.geometry.iter();
            if leaves().all(|(at, leaf, bounds)| {
                old.next().is_some_and(|old| old.matches(at, leaf, bounds))
            }) && old.next().is_none()
            {
                return Some(block);
            }
        }

        let a_line = first.line_of(anchor.1).0;
        let h_line = last.line_of(head.1).0;
        let a_top = first.line_top(a_line);
        let h_top = last.line_top(h_line);
        let (top, bottom) = if a_top < h_top {
            (a_top, last.line_bottom(h_line))
        } else if a_top > h_top {
            (h_top, first.line_bottom(a_line))
        } else {
            (
                a_top,
                first.line_bottom(a_line).max(last.line_bottom(h_line)),
            )
        };
        let a = CornerEdges::at(first, anchor.1, selection.block_edges[0], window);
        let h = CornerEdges::at(last, head.1, selection.block_edges[1], window);
        let left = a.left.min(h.left);
        let right = (!selection.block_to_end).then(|| a.right.max(h.right));
        let mut geometry = Vec::new();
        let mut lines = Vec::new();
        let mut ranges = HashMap::new();
        for (at, leaf, bounds) in leaves() {
            geometry.push(LeafGeometry {
                at,
                id: leaf.id,
                bounds,
                line_height: leaf.line_height,
                text: leaf.text.clone(),
                lines: leaf.lines.clone(),
            });
            let (start, end) = if leaf.is_object() {
                // An image is atomic. Even a rectangle over its visible edge
                // selects it when the rest extends beyond the viewport.
                let overlaps = leaf.bounds.bottom() > top
                    && leaf.bounds.top() < bottom
                    && leaf.bounds.right() > left
                    && right.is_none_or(|right| leaf.bounds.left() < right);
                (0, usize::from(overlaps))
            } else {
                let first = leaf.line_at(top);
                let last = leaf.line_at(bottom);
                let start = first + usize::from(leaf.line_centre(first) < top);
                let end = last + usize::from(leaf.line_centre(last) <= bottom);
                (start, end)
            };
            let mut highlights = Vec::new();
            for row in start..end.min(leaf.line_count()) {
                let range = leaf.line_range(row);
                let (piece_left, selected) = if leaf.is_object() {
                    (leaf.bounds.left(), vec![range])
                } else if range.is_empty() {
                    (leaf.bounds.left(), Vec::new())
                } else {
                    let (shaped, origin) = leaf.shape(row, window);
                    block_ranges(
                        &glyph_spans(shaped.layout()),
                        &leaf.text[range.clone()],
                        &range,
                        origin.x,
                        left,
                        right,
                    )
                };
                highlights.extend(selected.iter().cloned());
                lines.push((
                    bounds.top() + leaf.line_boxes().top(row),
                    BlockLine {
                        at,
                        left: piece_left,
                        ranges: selected,
                    },
                ));
            }
            if !highlights.is_empty() {
                ranges.insert(at, highlights.into());
            }
        }
        lines.sort_by(|a, b| f32::from(a.0).total_cmp(&f32::from(b.0)));
        let mut rows: Vec<BlockRow> = Vec::new();
        for (top, line) in lines {
            if let Some(row) = rows
                .last_mut()
                .filter(|row| (row.top - top).abs() < px(0.5))
            {
                row.lines.push(line);
            } else {
                rows.push(BlockRow {
                    top,
                    lines: vec![line],
                });
            }
        }
        for row in &mut rows {
            row.lines
                .sort_by(|a, b| f32::from(a.left).total_cmp(&f32::from(b.left)));
        }
        Some(Self {
            anchor: selection.anchor.0.clone(),
            head: selection.head.clone(),
            to_end: selection.block_to_end,
            edges: selection.block_edges,
            geometry,
            bounds: Bounds::from_corners(
                point(left, top) - first.bounds.origin,
                point(right.unwrap_or(px(f32::INFINITY)), bottom) - first.bounds.origin,
            ),
            rows,
            ranges,
            head_on_right: h.left >= a.left,
        })
    }

    pub(super) fn text(&self, state: &State) -> Option<String> {
        self.rows.first()?;
        Some(
            self.lines(state, false)
                .into_iter()
                .map(|line| line.text)
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }

    pub(super) fn start(&self) -> Option<(usize, usize)> {
        self.rows
            .first()?
            .lines
            .iter()
            .find_map(|line| Some((line.at, line.ranges.first()?.start)))
    }

    pub(super) fn quote(&self, state: &State) -> Vec<QuoteLine> {
        self.lines(state, true)
    }

    fn lines(&self, state: &State, quoting: bool) -> Vec<QuoteLine> {
        let Some((at, _)) = state.resolve(&self.anchor) else {
            return Vec::new();
        };
        let anchor = &state.leaves[at];
        let mut table_lines = HashMap::new();
        for row in state
            .table_rows
            .iter()
            .filter(|row| row.group == anchor.group)
        {
            let offset = row.offset - anchor.bounds.origin;
            let top = row.bounds.top() + offset.y;
            if top >= self.bounds.bottom() || row.bounds.bottom() + offset.y <= self.bounds.top() {
                continue;
            }
            let left = row.bounds.left() + offset.x;
            table_lines.entry(row.id).or_insert_with(|| {
                (
                    left,
                    TableLine {
                        top,
                        parent: row.parent,
                        quote: row.quote,
                        depth: None,
                        fields: row
                            .cells
                            .iter()
                            .map(|cell| {
                                let left = cell.left() + offset.x;
                                (left < self.bounds.right()
                                    && cell.right() + offset.x > self.bounds.left())
                                .then(|| (left, String::new()))
                            })
                            .collect(),
                    },
                )
            });
        }

        let mut lines = Vec::new();
        for row in &self.rows {
            let mut depth = None;
            let mut text = String::new();
            let mut screen_row = row.lines.is_empty();
            for line in &row.lines {
                let leaf = &state.leaves[line.at];
                if matches!(&leaf.lines, Lines::Object(alt) if alt.is_empty() || quoting) {
                    continue;
                }
                if let Some((table, index, column)) = leaf.ctx.cell
                    && let Some((_, table_row)) = table_lines.get_mut(&(table, index))
                {
                    if !line.ranges.is_empty() && !(quoting && leaf.ctx.omit_from_quote) {
                        let piece: String = line
                            .ranges
                            .iter()
                            .map(|range| {
                                let piece = leaf.copy_piece(range.clone());
                                clean(piece.text, piece.range, piece.skip)
                            })
                            .collect();
                        table_row.push(column as usize, &piece, leaf.ctx.quote);
                    }
                    continue;
                }
                screen_row = true;
                if line.ranges.is_empty() || (quoting && leaf.ctx.omit_from_quote) {
                    continue;
                }
                if depth.is_some() {
                    text.push('\t');
                }
                depth.get_or_insert(leaf.ctx.quote);
                for range in &line.ranges {
                    let piece = leaf.copy_piece(range.clone());
                    text.push_str(&clean(piece.text, piece.range, piece.skip));
                }
            }
            if screen_row {
                text.truncate(text.trim_end().len());
                lines.push((
                    row.top,
                    QuoteLine {
                        depth: depth.unwrap_or_default(),
                        text,
                    },
                ));
            }
        }
        // An outer row with selected text keeps its fields. If only a
        // nested table contributes text, its rows already carry the copy.
        let mut containing_rows = HashSet::new();
        for (_, line) in table_lines
            .values()
            .filter(|(_, line)| line.depth.is_some())
        {
            let mut parent = line.parent;
            while let Some(id) = parent {
                if !containing_rows.insert(id) {
                    break;
                }
                parent = table_lines.get(&id).and_then(|(_, line)| line.parent);
            }
        }
        // Rows side by side (nested tables in one outer row) share a top:
        // left to right, the same on every copy. The sort below is stable.
        let mut tables: Vec<_> = table_lines
            .into_iter()
            .filter_map(|(id, row)| {
                (row.1.depth.is_some() || !containing_rows.contains(&id)).then_some(row)
            })
            .collect();
        tables.sort_by(|a, b| {
            f32::from(a.1.top)
                .total_cmp(&f32::from(b.1.top))
                .then(f32::from(a.0).total_cmp(&f32::from(b.0)))
        });
        lines.extend(tables.into_iter().map(|(_, line)| line.finish()));
        lines.sort_by(|a, b| f32::from(a.0).total_cmp(&f32::from(b.0)));
        lines.into_iter().map(|(_, line)| line).collect()
    }
}

/// Each cluster ends at the next byte in logical order, even on a bidi line.
fn block_ranges(
    spans: &[(Pixels, Pixels, usize)],
    source: &str,
    range: &Range<usize>,
    x: Pixels,
    left: Pixels,
    right: Option<Pixels>,
) -> (Pixels, Vec<Range<usize>>) {
    let mut first_x = None;
    let mut glyphs: Vec<_> = spans
        .iter()
        .filter_map(|&(start, end, index)| {
            let centre = x + (start + end) / 2.;
            let byte = range.start + source_offset(source, index);
            if byte >= range.end {
                return None;
            }
            let selected =
                start < end && centre >= left && right.is_none_or(|right| centre <= right);
            if selected {
                first_x.get_or_insert(x + start);
            }
            Some((byte, selected))
        })
        .collect();
    glyphs.sort_unstable_by_key(|&(byte, _)| byte);
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut groups = glyphs.chunk_by(|a, b| a.0 == b.0).peekable();
    while let Some(group) = groups.next() {
        if group.iter().any(|&(_, selected)| selected) {
            let start = group[0].0;
            let end = groups.peek().map_or(range.end, |next| next[0].0);
            if let Some(previous) = ranges.last_mut()
                && previous.end == start
            {
                previous.end = end;
            } else {
                ranges.push(start..end);
            }
        }
    }
    (first_x.unwrap_or(x), ranges)
}

impl Leaf {
    pub(super) fn glyph_edges(&self, offset: usize, window: &Window) -> (Pixels, Pixels) {
        if self.is_object() {
            return (self.bounds.left(), self.bounds.right());
        }
        let (line, range) = self.line_of(offset);
        if range.is_empty() {
            return (self.bounds.left(), self.bounds.left());
        }
        let (shaped, origin) = self.shape(line, window);
        let before = &self.text[range.start..offset.clamp(range.start, range.end)];
        let visible = before.len() - before.matches(SOFT_HYPHEN).count() * SOFT_HYPHEN.len_utf8();
        let spans = glyph_spans(shaped.layout());
        visual::glyph_edges(&spans, visible).map_or((origin.x, origin.x), |(left, right)| {
            (origin.x + left, origin.x + right)
        })
    }
}

impl State {
    pub(super) fn refresh_block(&mut self, window: &Window) {
        let previous = self.current_block.take();
        self.current_block = self
            .current
            .as_ref()
            .and_then(|selection| Block::update(self, previous, selection, window));
    }

    pub(super) fn block_now(&self) -> Option<&Block> {
        let selection = self.current.as_ref()?;
        self.current_block.as_ref().filter(|block| {
            self.scoped && selection.unit == Unit::Block && block.matches(selection)
        })
    }
}

impl ReaderSelection {
    /// A copy or reply can follow a motion before the next frame draws.
    pub(crate) fn refresh_block(&self, window: &Window) {
        self.0.borrow_mut().refresh_block(window);
    }
}
