//! Keyboard visual mode over reader text: `v` starts it on a character,
//! motions move the far end (the head) and `V` switches to whole lines.
//! Motions cross from one text element to the next within the message.

use super::*;

/// Characters or whole visual lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VisualKind {
    Char,
    Line,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Visual {
    pub kind: VisualKind,
    /// The column `j` and `k` keep, set by the first of a run of them.
    pub goal_x: Option<Pixels>,
    /// After `$`, `j` and `k` keep to the ends of lines.
    pub line_end: bool,
}

/// A visual-mode motion of the head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Move {
    Left,
    Right,
    WordNext,
    WordBack,
    WordEnd,
    Down,
    Up,
    LineStart,
    LineEnd,
    ParagraphNext,
    ParagraphBack,
    /// `o`: the other end becomes the head.
    SwapEnds,
    /// `gg`: the message's first character.
    MessageStart,
    /// `G`: the message's last character.
    MessageEnd,
}

/// The start of the grapheme after the one at `offset`, or the end.
pub(super) fn next_grapheme(text: &str, offset: usize) -> usize {
    let offset = floor_char(text, offset);
    text[offset..]
        .graphemes(true)
        .next()
        .map_or(offset, |grapheme| offset + grapheme.len())
}

/// The start of the grapheme before `offset`, or the start.
pub(super) fn prev_grapheme(text: &str, offset: usize) -> usize {
    let offset = floor_char(text, offset);
    text[..offset]
        .grapheme_indices(true)
        .next_back()
        .map_or(0, |(at, _)| at)
}

/// The last character a cursor can sit on in `text`.
fn last_char(text: &str) -> usize {
    prev_grapheme(text, text.len())
}

/// Word starts and the starts of their last graphemes, skipping spaces.
fn words(text: &str) -> impl Iterator<Item = (usize, usize)> + '_ {
    text.split_word_bound_indices()
        .filter(|(_, word)| !word.trim().is_empty())
        .map(|(at, word)| (at, prev_grapheme(text, at + word.len())))
}

/// The middle of the glyph for byte `index` of a shaped line. In
/// mixed-direction text, glyph order on screen is not byte order, so this
/// looks the glyph up by its byte rather than by position.
pub(super) fn glyph_middle(spans: &[(Pixels, Pixels, usize)], index: usize) -> Pixels {
    spans
        .iter()
        .filter(|(_, _, at)| *at <= index)
        .max_by_key(|(_, _, at)| *at)
        .map_or(px(0.), |(left, right, _)| (*left + *right) / 2.)
}

impl ReaderSelection {
    /// Keyboard visual mode, if it is on.
    pub(crate) fn visual(&self) -> Option<VisualKind> {
        self.0.borrow().visual.map(|visual| visual.kind)
    }

    /// `v`: start visual mode on the selection there is, or on the first
    /// character of `group`'s text in view. Before the reader has drawn
    /// that message, it starts on the next frame.
    pub(crate) fn start_visual(&self, group: &str, viewport: Bounds<Pixels>) -> bool {
        let mut state = self.0.borrow_mut();
        if state.leaves.iter().any(|leaf| {
            leaf.group
                .as_ref()
                .is_some_and(|known| known.as_ref() == group)
        }) {
            state.start_visual(group, viewport)
        } else {
            state.visual_request = Some((group.to_owned().into(), 0));
            true
        }
    }

    /// `v` and `V` within visual mode: switch between characters and lines.
    /// Both ends stay where they are; lines are worked out from them.
    pub(crate) fn set_visual_kind(&self, kind: VisualKind) {
        let mut state = self.0.borrow_mut();
        let Some(visual) = state.visual.as_mut() else {
            return;
        };
        visual.kind = kind;
        if let Some(current) = state.current.as_mut() {
            current.unit = match kind {
                VisualKind::Char => Unit::Char,
                VisualKind::Line => Unit::Line,
            };
            current.inclusive = kind == VisualKind::Char;
        }
    }

    /// Whether a `v` found no text in its message, once: for a notice.
    pub(crate) fn take_visual_missed(&self) -> bool {
        std::mem::take(&mut self.0.borrow_mut().visual_missed)
    }

    /// Whether a `v` that waited for its message has just started, once:
    /// its line may be out of view.
    pub(crate) fn take_visual_reveal(&self) -> bool {
        std::mem::take(&mut self.0.borrow_mut().visual_reveal)
    }

    /// Forget a `v` still waiting for its message to be drawn.
    pub(crate) fn cancel_visual_request(&self) {
        self.0.borrow_mut().visual_request = None;
    }

    /// Leave visual mode; the highlight fades out.
    pub(crate) fn end_visual(&self) {
        let mut state = self.0.borrow_mut();
        state.visual = None;
        state.close_menu();
        state.clear();
    }

    /// Move the head `count` times. Returns where the head's line is on
    /// screen, to keep it in view.
    pub(crate) fn visual_move(
        &self,
        motion: Move,
        count: usize,
        window: &Window,
    ) -> Option<Bounds<Pixels>> {
        let mut state = self.0.borrow_mut();
        state.visual?;
        // The mouse has the selection until it lets go.
        if state.press.is_some() {
            return None;
        }
        if !matches!(motion, Move::Down | Move::Up)
            && let Some(visual) = state.visual.as_mut()
        {
            visual.goal_x = None;
            visual.line_end = motion == Move::LineEnd;
        }
        for _ in 0..count.clamp(1, 10_000) {
            let head = state
                .current
                .as_ref()
                .and_then(|current| state.resolve(&current.head))?;
            // At the message's first or last line a count stops early.
            let Some(next) = state.moved(head, motion, window) else {
                break;
            };
            if motion == Move::SwapEnds || next == head {
                break;
            }
            let point = state.point(next.0, next.1);
            if let Some(current) = state.current.as_mut() {
                current.head = point;
            }
        }
        state.head_line()
    }

    /// `Ctrl-d` and `Ctrl-u`: move the head about `distance` down (or up,
    /// if negative) on screen. Returns its line before and after.
    pub(crate) fn visual_page(
        &self,
        distance: Pixels,
        window: &Window,
    ) -> Option<(Bounds<Pixels>, Bounds<Pixels>)> {
        let mut state = self.0.borrow_mut();
        state.visual?;
        if state.press.is_some() {
            return None;
        }
        let before = state.head_line()?;
        let (at, offset) = state.page(distance, window)?;
        let head = state.point(at, offset);
        if let Some(current) = state.current.as_mut() {
            current.head = head;
        }
        Some((before, state.head_line()?))
    }

    /// Where the head's line is on screen, to keep it in view.
    pub(crate) fn head_line(&self) -> Option<Bounds<Pixels>> {
        self.0.borrow().head_line()
    }
}

impl State {
    fn head_line(&self) -> Option<Bounds<Pixels>> {
        let (at, offset) = self
            .current
            .as_ref()
            .and_then(|current| self.resolve(&current.head))?;
        let leaf = &self.leaves[at];
        if !leaf.keyed() {
            return None;
        }
        let line = leaf.line_of(offset).0;
        Some(Bounds {
            origin: point(
                leaf.bounds.left(),
                leaf.bounds.top() + leaf.line_height * line as f32,
            ),
            size: size(leaf.bounds.size.width, leaf.line_height),
        })
    }

    pub(super) fn start_visual(&mut self, group: &str, viewport: Bounds<Pixels>) -> bool {
        let selected = self
            .current
            .as_ref()
            .and_then(|current| self.span_of(current))
            .is_some_and(|(start, end)| start != end);
        if self.adopt_visual() {
            return true;
        }
        // A selection visual mode can't take over (it touches web view
        // text) stays as it is; a fresh start is only for no selection.
        if selected {
            return false;
        }
        self.start_visual_in(group, viewport)
    }

    /// Visual mode over the selection there is, from the mouse: keep it
    /// and move it, with the head on its last character as a keyboard
    /// cursor sits. Whole lines stay whole lines.
    pub(super) fn adopt_visual(&mut self) -> bool {
        // Only native text: web view text has no lines for the keys.
        if let Some(current) = self.current.as_ref()
            && let Some(((first, _), (last, _))) = self.span_of(current)
            && !(self.leaves[first].keyed() && self.leaves[last].keyed())
        {
            return false;
        }
        if let Some(current) = self.current.clone()
            && current.unit == Unit::Line
            && self.span_of(&current).is_some()
        {
            self.visual = Some(Visual {
                kind: VisualKind::Line,
                goal_x: None,
                line_end: false,
            });
            return true;
        }
        if let Some(current) = self.current.clone()
            && let Some((start, (last, end))) = self.span_of(&current)
            && let (Some(anchor), Some(head)) =
                (self.resolve(&current.anchor.0), self.resolve(&current.head))
        {
            // The span's last character, not the caret after it. A drag
            // backwards keeps its head at the start.
            let last_char = if (last, end) <= start {
                start
            } else if end > 0 {
                (last, prev_grapheme(&self.leaves[last].text, end))
            } else {
                self.prev_leaf(last)
                    .map_or(start, |prev| (prev, last_char(&self.leaves[prev].text)))
            };
            let (from, to) = if head < anchor {
                (last_char, start)
            } else {
                (start, last_char)
            };
            let (from, to) = (self.point(from.0, from.1), self.point(to.0, to.1));
            if let Some(current) = self.current.as_mut() {
                current.anchor = (from.clone(), from);
                current.head = to;
                current.unit = Unit::Char;
                current.inclusive = true;
            }
            self.visual = Some(Visual {
                kind: VisualKind::Char,
                goal_x: None,
                line_end: false,
            });
            return true;
        }
        false
    }

    fn start_visual_in(&mut self, group: &str, viewport: Bounds<Pixels>) -> bool {
        let ours: Vec<usize> = (0..self.leaves.len())
            .filter(|&at| {
                self.leaves[at].keyed()
                    && self.leaves[at]
                        .group
                        .as_ref()
                        .is_some_and(|known| known.as_ref() == group)
            })
            .collect();
        let Some(&first) = ours.first() else {
            return false;
        };
        // The first of its lines the viewport shows any of, as the reader
        // counts a line visible. Scrolled away from all of them, the
        // nearest line, which the reader then glides into view.
        let in_view = ours.iter().copied().find(|&at| {
            let bounds = self.leaves[at].bounds;
            bounds.bottom() > viewport.top() && bounds.top() < viewport.bottom()
        });
        let (at, line) = match in_view {
            Some(at) => {
                let leaf = &self.leaves[at];
                let line = (f32::from(viewport.top() - leaf.bounds.top())
                    / f32::from(leaf.line_height).max(1.))
                .floor()
                .max(0.) as usize;
                (at, line)
            }
            // No text in view (the reader is parked on an image or a gap,
            // or past the message): the line nearest the viewport, the
            // first line of text below it or the last line above it.
            None => {
                let distance = |at: usize| {
                    let bounds = self.leaves[at].bounds;
                    if bounds.top() >= viewport.bottom() {
                        (f32::from(bounds.top() - viewport.bottom()), 0)
                    } else {
                        (f32::from(viewport.top() - bounds.bottom()), usize::MAX)
                    }
                };
                ours.iter()
                    .map(|&at| (at, distance(at)))
                    .min_by(|a, b| a.1.0.total_cmp(&b.1.0))
                    .map_or((first, 0), |(at, (_, line))| (at, line))
            }
        };
        let leaf = &self.leaves[at];
        let line = line.min(leaf.line_count().saturating_sub(1));
        let offset = if leaf.line_count() == 0 {
            0
        } else {
            leaf.line_range(line).start
        };
        let point = self.point(at, offset);
        self.clear_for_replacement();
        self.select(Selection {
            anchor: (point.clone(), point.clone()),
            head: point,
            unit: Unit::Char,
            inclusive: true,
        });
        self.visual = Some(Visual {
            kind: VisualKind::Char,
            goal_x: None,
            line_end: false,
        });
        true
    }

    /// In visual mode, the head's character in leaf `at`, whether the head
    /// is the selection's far end (so its mark goes after the character),
    /// and how far it has faded in.
    pub(super) fn head_mark(&self, at: usize) -> Option<(Range<usize>, bool, f32)> {
        self.visual?;
        let current = self.current.as_ref()?;
        let (leaf, offset) = self.resolve(&current.head)?;
        if leaf != at || self.current_span.is_none() {
            return None;
        }
        let anchor = self.resolve(&current.anchor.0)?;
        let text = &self.leaves[at].text;
        let end = next_grapheme(text, offset);
        let shown = self
            .now
            .map_or(1., |now| motion::progress(self.arriving.as_ref(), now));
        Some((offset..end.max(offset), (leaf, offset) >= anchor, shown))
    }

    /// The leaves of `at`'s message, in order.
    fn siblings(&self, at: usize) -> Vec<usize> {
        let group = &self.leaves[at].group;
        (0..self.leaves.len())
            .filter(|&other| self.leaves[other].keyed() && &self.leaves[other].group == group)
            .collect()
    }

    fn next_leaf(&self, at: usize) -> Option<usize> {
        let siblings = self.siblings(at);
        let index = siblings.iter().position(|&leaf| leaf == at)?;
        siblings.get(index + 1).copied()
    }

    fn prev_leaf(&self, at: usize) -> Option<usize> {
        let siblings = self.siblings(at);
        let index = siblings.iter().position(|&leaf| leaf == at)?;
        index.checked_sub(1).map(|index| siblings[index])
    }

    /// Where `motion` takes the head at `(at, offset)`.
    fn moved(
        &mut self,
        (at, offset): (usize, usize),
        motion: Move,
        window: &Window,
    ) -> Option<(usize, usize)> {
        let text = self.leaves[at].text.clone();
        let len = text.len();
        Some(match motion {
            Move::Right => {
                let next = next_grapheme(&text, offset);
                if next < len {
                    (at, next)
                } else {
                    self.next_leaf(at).map_or((at, offset), |next| (next, 0))
                }
            }
            Move::Left => {
                if offset > 0 {
                    (at, prev_grapheme(&text, offset))
                } else {
                    self.prev_leaf(at).map_or((at, offset), |prev| {
                        (prev, last_char(&self.leaves[prev].text))
                    })
                }
            }
            Move::WordNext => match words(&text).find(|&(start, _)| start > offset) {
                Some((start, _)) => (at, start),
                None => self.next_leaf(at).map_or((at, offset), |next| {
                    let text = &self.leaves[next].text;
                    (next, words(text).next().map_or(0, |(start, _)| start))
                }),
            },
            Move::WordBack => match words(&text).filter(|&(start, _)| start < offset).last() {
                Some((start, _)) => (at, start),
                None => self.prev_leaf(at).map_or((at, 0), |prev| {
                    let text = &self.leaves[prev].text;
                    (prev, words(text).last().map_or(0, |(start, _)| start))
                }),
            },
            Move::WordEnd => match words(&text).find(|&(_, end)| end > offset) {
                Some((_, end)) => (at, end),
                None => self.next_leaf(at).map_or((at, offset), |next| {
                    let text = &self.leaves[next].text;
                    (next, words(text).next().map_or(0, |(_, end)| end))
                }),
            },
            Move::LineStart => (at, self.leaves[at].line_of(offset).1.start),
            Move::LineEnd => {
                let range = self.leaves[at].line_of(offset).1;
                (at, prev_grapheme(&text, range.end).max(range.start))
            }
            Move::Down | Move::Up => {
                return self.vertical(at, offset, motion == Move::Down, window);
            }
            Move::ParagraphNext => match text[offset..].find("\n\n") {
                Some(gap) => {
                    // Past the gap, and any lines of only spaces or tabs
                    // in it: a code block keeps those.
                    let after = offset + gap + 2;
                    let start = after + text[after..].len() - text[after..].trim_start().len();
                    if start < len {
                        (at, start)
                    } else {
                        self.next_leaf(at).map_or((at, offset), |next| (next, 0))
                    }
                }
                None => self
                    .next_leaf(at)
                    .map_or((at, last_char(&text)), |next| (next, 0)),
            },
            Move::ParagraphBack => {
                let start = paragraph_at(&text, offset).start;
                // The text before this paragraph, less the blank lines
                // between: a run of them is one gap.
                let before = text[..start].trim_end().len();
                if start < offset && !text[start..offset].trim_matches('\n').is_empty() {
                    (at, start)
                } else if before > 0 {
                    (at, paragraph_at(&text, before).start)
                } else {
                    self.prev_leaf(at).map_or((at, 0), |prev| {
                        // Its last paragraph, not blank lines at its end.
                        let text = &self.leaves[prev].text;
                        (prev, paragraph_at(text, text.trim_end().len()).start)
                    })
                }
            }
            Move::MessageStart => {
                let first = *self.siblings(at).first()?;
                (first, 0)
            }
            Move::MessageEnd => {
                let last = *self.siblings(at).last()?;
                (last, last_char(&self.leaves[last].text))
            }
            Move::SwapEnds => {
                let current = self.current.as_mut()?;
                let head = current.head.clone();
                current.head = current.anchor.0.clone();
                current.anchor = (head.clone(), head);
                return Some((at, offset));
            }
        })
    }

    /// `j` and `k`: the character on the line below or above, as near the
    /// column the run of them started from as the line allows.
    fn vertical(
        &mut self,
        at: usize,
        offset: usize,
        down: bool,
        window: &Window,
    ) -> Option<(usize, usize)> {
        let (line, _) = self.leaves[at].line_of(offset);
        let count = self.leaves[at].line_count();
        let goal = self.goal_x(at, offset, window);
        let (target, target_line) = if down && line + 1 < count {
            (at, line + 1)
        } else if !down && line > 0 {
            (at, line - 1)
        } else {
            self.line_beside(at, line, down, goal)?
        };
        Some(self.on_line(target, target_line, goal, window))
    }

    /// The head's place on line `line` of leaf `at`: at the goal column, or
    /// at the line's end after `$`.
    fn on_line(&self, at: usize, line: usize, goal: Pixels, window: &Window) -> (usize, usize) {
        let leaf = &self.leaves[at];
        if self.visual.is_some_and(|visual| visual.line_end) {
            let range = leaf.line_range(line);
            return (at, prev_grapheme(&leaf.text, range.end).max(range.start));
        }
        let y = leaf.bounds.top() + leaf.line_height * (line as f32 + 0.5);
        (at, leaf.hit(point(goal, y), window).under)
    }

    /// The column `j`, `k` and paging keep: set by the first of a run of
    /// them from the head's glyph.
    fn goal_x(&mut self, at: usize, offset: usize, window: &Window) -> Pixels {
        let (line, range) = self.leaves[at].line_of(offset);
        let count = self.leaves[at].line_count();
        match self.visual.and_then(|visual| visual.goal_x) {
            Some(goal) => goal,
            None => {
                let leaf = &self.leaves[at];
                let x = if range.is_empty() || count == 0 {
                    leaf.bounds.left()
                } else {
                    let (shaped, origin) = leaf.shape(line, window);
                    let source = &leaf.text[range.clone()];
                    let before = &source[..offset.saturating_sub(range.start).min(source.len())];
                    let visible =
                        before.len() - before.matches(SOFT_HYPHEN).count() * SOFT_HYPHEN.len_utf8();
                    origin.x + glyph_middle(&glyph_spans(shaped.layout()), visible)
                };
                if let Some(visual) = self.visual.as_mut() {
                    visual.goal_x = Some(x);
                }
                x
            }
        }
    }

    /// Paging: the line about `distance` below (or above, if negative) the
    /// head's line on screen, by position rather than line by line, so a
    /// tall image between paragraphs counts as its height.
    fn page(&mut self, distance: Pixels, window: &Window) -> Option<(usize, usize)> {
        let (at, offset) = self
            .current
            .as_ref()
            .and_then(|current| self.resolve(&current.head))?;
        let goal = self.goal_x(at, offset, window);
        let (line, _) = self.leaves[at].line_of(offset);
        let from = &self.leaves[at];
        let top = from.bounds.top() + from.line_height * line as f32;
        let target = top + distance;
        let down = distance > px(0.);
        let mut best: Option<(usize, usize, Pixels, Pixels)> = None;
        let mut edge: Option<(usize, usize, Pixels, Pixels)> = None;
        // Lines on one row (table cells side by side): the one under the
        // column the head keeps.
        let off_column = |leaf: &Leaf| {
            if goal < leaf.bounds.left() {
                leaf.bounds.left() - goal
            } else if goal > leaf.bounds.right() {
                goal - leaf.bounds.right()
            } else {
                px(0.)
            }
        };
        for other in self.siblings(at) {
            let leaf = &self.leaves[other];
            let aside = off_column(leaf);
            for index in 0..leaf.line_count() {
                let line_top = leaf.bounds.top() + leaf.line_height * index as f32;
                let same_row = |known: Pixels| (line_top - known).abs() < leaf.line_height / 2.;
                // Beyond `known` in this direction, or on its row and nearer
                // the column.
                let beyond = |known: Pixels, known_aside: Pixels, outward: bool| {
                    if same_row(known) {
                        aside < known_aside
                    } else if down == outward {
                        line_top > known
                    } else {
                        line_top < known
                    }
                };
                // The farthest line in this direction, if none is far enough.
                if edge.is_none_or(|(_, _, known, known_aside)| beyond(known, known_aside, true)) {
                    edge = Some((other, index, line_top, aside));
                }
                let reached = if down {
                    line_top >= target
                } else {
                    line_top <= target
                };
                if reached
                    && best
                        .is_none_or(|(_, _, known, known_aside)| beyond(known, known_aside, false))
                {
                    best = Some((other, index, line_top, aside));
                }
            }
        }
        let (leaf, index, ..) = best.or(edge)?;
        Some(self.on_line(leaf, index, goal, window))
    }

    /// The nearest line below (or above) line `line` of leaf `at` in
    /// another of the message's leaves, by where it is on screen: table
    /// cells sit side by side, so the next leaf can be on the same row.
    /// Among lines on the same row, the one nearest the column wins.
    fn line_beside(
        &self,
        at: usize,
        line: usize,
        down: bool,
        goal: Pixels,
    ) -> Option<(usize, usize)> {
        let from = &self.leaves[at];
        let top = from.bounds.top() + from.line_height * line as f32;
        let bottom = top + from.line_height;
        let cell = from.ctx.cell;
        let siblings = self.siblings(at);
        // A table laid out as a grid: somewhere in it, two cells of one row
        // sit side by side. Stacked on a narrow screen, its cells read top
        // to bottom like paragraphs.
        let grid = cell.is_some_and(|(table, ..)| {
            // Each column's extent within each row, then a comparison of
            // the columns of a row: one pass over the table's text.
            let mut rows: std::collections::HashMap<
                u32,
                std::collections::HashMap<u32, (Pixels, Pixels)>,
            > = std::collections::HashMap::new();
            for &other in &siblings {
                let leaf = &self.leaves[other];
                if let Some((t, row, column)) = leaf.ctx.cell
                    && t == table
                {
                    let span = rows
                        .entry(row)
                        .or_default()
                        .entry(column)
                        .or_insert((leaf.bounds.top(), leaf.bounds.bottom()));
                    span.0 = span.0.min(leaf.bounds.top());
                    span.1 = span.1.max(leaf.bounds.bottom());
                }
            }
            rows.values().any(|columns| {
                let spans: Vec<(Pixels, Pixels)> = columns.values().copied().collect();
                spans.iter().enumerate().any(|(index, &(top, bottom))| {
                    spans[index + 1..]
                        .iter()
                        .any(|&(other_top, other_bottom)| other_bottom > top && other_top < bottom)
                })
            })
        });
        let same_cell = |other: usize| cell.is_some() && self.leaves[other].ctx.cell == cell;
        // Down the column in a grid: a taller cell beside this one must not
        // pull the head across the row.
        let same_column = |other: usize| {
            grid && cell.zip(self.leaves[other].ctx.cell).is_some_and(
                |((table, row, column), (other_table, other_row, other_column))| {
                    table == other_table
                        && column == other_column
                        && if down {
                            other_row > row
                        } else {
                            other_row < row
                        }
                },
            )
        };
        // The rest of this cell first, then this column, then whatever is
        // nearest on screen.
        let tiers: [&dyn Fn(usize) -> bool; 3] = [&same_cell, &same_column, &|_| true];
        tiers
            .iter()
            .find_map(|keep| self.nearest_line(&siblings, at, (top, bottom), down, goal, keep))
    }

    /// The nearest line below (or above) the line from `top` to `bottom` of
    /// leaf `at`, among `candidates` that `keep` allows.
    fn nearest_line(
        &self,
        candidates: &[usize],
        at: usize,
        (top, bottom): (Pixels, Pixels),
        down: bool,
        goal: Pixels,
        keep: &dyn Fn(usize) -> bool,
    ) -> Option<(usize, usize)> {
        let slack = px(1.);
        let mut found: Option<(usize, usize, Pixels, Pixels)> = None;
        for &other in candidates {
            let leaf = &self.leaves[other];
            let count = leaf.line_count();
            if other == at || count == 0 || leaf.line_height <= px(0.) || !keep(other) {
                continue;
            }
            let height = f32::from(leaf.line_height);
            // Its first line at or below this one's bottom, or its last at
            // or above this one's top.
            let index = if down {
                let index = (f32::from(bottom - slack - leaf.bounds.top()) / height)
                    .ceil()
                    .max(0.) as usize;
                if index >= count {
                    continue;
                }
                index
            } else {
                let fits = (f32::from(top + slack - leaf.bounds.top()) / height).floor();
                if fits < 1. {
                    continue;
                }
                (fits as usize - 1).min(count - 1)
            };
            let line_top = leaf.bounds.top() + leaf.line_height * index as f32;
            let distance = if goal < leaf.bounds.left() {
                leaf.bounds.left() - goal
            } else if goal > leaf.bounds.right() {
                goal - leaf.bounds.right()
            } else {
                px(0.)
            };
            let better = match found {
                None => true,
                Some((_, _, best_top, best_distance)) => {
                    let row = (line_top - best_top).abs() < leaf.line_height / 2.;
                    if row {
                        distance < best_distance
                    } else if down {
                        line_top < best_top
                    } else {
                        line_top > best_top
                    }
                }
            };
            if better {
                found = Some((other, index, line_top, distance));
            }
        }
        found.map(|(leaf, line, _, _)| (leaf, line))
    }
}
