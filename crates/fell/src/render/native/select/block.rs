use std::collections::{BTreeMap, HashMap};

use super::*;

pub(super) struct Block {
    anchor: TextPoint,
    head: TextPoint,
    to_end: bool,
    geometry: Vec<LeafGeometry>,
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
            _ => false,
        }
    }
}

struct BlockLine {
    at: usize,
    start: usize,
    left: Pixels,
    ranges: Vec<Range<usize>>,
}

struct BlockRow {
    top: Pixels,
    lines: Vec<BlockLine>,
}

impl Block {
    fn matches(&self, selection: &Selection) -> bool {
        self.anchor == selection.anchor.0
            && self.head == selection.head
            && self.to_end == selection.block_to_end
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

        let a_top = first.bounds.top() + first.line_height * first.line_of(anchor.1).0 as f32;
        let h_top = last.bounds.top() + last.line_height * last.line_of(head.1).0 as f32;
        let (top, bottom) = if a_top < h_top {
            (a_top, h_top + last.line_height)
        } else if a_top > h_top {
            (h_top, a_top + first.line_height)
        } else {
            (a_top, a_top + first.line_height.max(last.line_height))
        };
        let (a_left, a_right) = first.glyph_edges(anchor.1, window);
        let (h_left, h_right) = last.glyph_edges(head.1, window);
        let left = a_left.min(h_left);
        let right = (!selection.block_to_end).then(|| a_right.max(h_right));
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
            let height = f32::from(leaf.line_height);
            let centre = leaf.bounds.top() + leaf.line_height / 2.;
            let start = (f32::from(top - centre) / height).ceil() as usize;
            let end = ((f32::from(bottom - centre) / height).floor() + 1.) as usize;
            let mut highlights = Vec::new();
            for row in start..end.min(leaf.line_count()) {
                let range = leaf.line_range(row);
                let (piece_left, selected) = if range.is_empty() {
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
                    bounds.top() + leaf.line_height * row as f32,
                    BlockLine {
                        at,
                        start: range.start,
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
            geometry,
            rows,
            ranges,
            head_on_right: h_left >= a_left,
        })
    }

    pub(super) fn text(&self, leaves: &[Leaf]) -> Option<String> {
        self.rows.first()?;
        Some(
            self.lines(leaves, false)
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

    pub(super) fn quote(&self, leaves: &[Leaf]) -> Vec<QuoteLine> {
        self.lines(leaves, true).collect()
    }

    fn lines<'a>(
        &'a self,
        leaves: &'a [Leaf],
        quoting: bool,
    ) -> impl Iterator<Item = QuoteLine> + 'a {
        self.rows.iter().map(move |row| {
            let mut depth = None;
            let mut text = String::new();
            for line in &row.lines {
                let leaf = &leaves[line.at];
                if line.ranges.is_empty() || (quoting && leaf.ctx.omit_from_quote) {
                    continue;
                }
                if depth.is_some() {
                    text.push('\t');
                }
                depth.get_or_insert(leaf.ctx.quote);
                for range in &line.ranges {
                    text.push_str(&clean(&leaf.text, range.clone(), &leaf.skip));
                }
            }
            text.truncate(text.trim_end().len());
            QuoteLine {
                depth: depth.unwrap_or_default(),
                text,
            }
        })
    }

    pub(super) fn source_text(&self, leaves: &[Leaf]) -> String {
        // A source line can appear on several screen rows. Take it once.
        let mut extents = BTreeMap::<_, (usize, usize)>::new();
        for line in self.rows.iter().flat_map(|row| &row.lines) {
            extents
                .entry(line.at)
                .and_modify(|(_, last)| *last = line.start)
                .or_insert((line.start, line.start));
        }
        let pieces: Vec<_> = extents
            .into_iter()
            .map(|(at, (first, last))| {
                let leaf = &leaves[at];
                let last = leaf.source_line(last);
                let mut range = leaf.source_line(first).start..last.end;
                if last.is_empty() {
                    if range.end < leaf.text.len() {
                        range.end += 1;
                    } else if range.is_empty() {
                        range.start = range.start.saturating_sub(1);
                    }
                }
                Piece {
                    text: &leaf.text,
                    range,
                    ctx: leaf.ctx,
                    skip: &leaf.skip,
                }
            })
            .collect();
        plain_text(&pieces)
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
