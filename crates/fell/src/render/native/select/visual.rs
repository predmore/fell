//! Keyboard visual mode over reader text: `v` starts it on a character,
//! motions move the far end (the head) and `V` switches to whole lines.
//! Motions cross from one text element to the next within the message.

use super::*;
use smallvec::SmallVec;
use std::collections::{HashMap, HashSet, VecDeque};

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

/// Word starts or the starts of their last graphemes, skipping spaces.
fn word_stops(text: &str, ends: bool) -> impl Iterator<Item = usize> + '_ {
    let mut graphemes = text.grapheme_indices(true).peekable();
    let mut last = 0;
    text.split_word_bound_indices()
        .filter(|(_, word)| !word.trim().is_empty())
        .map(move |(at, word)| {
            if !ends {
                return at;
            }
            // Advance the grapheme iterator alongside the word iterator.
            // Repeated backward probes can rescan a run of flag characters.
            while let Some((index, _)) = graphemes.next_if(|&(index, _)| index < at + word.len()) {
                last = index;
            }
            last
        })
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
        let count = count.clamp(1, 10_000);
        let mut head = state
            .current
            .as_ref()
            .and_then(|current| state.resolve(&current.head))?;
        head = match motion {
            Move::WordNext | Move::WordBack | Move::WordEnd => {
                state.move_words(head, motion, count)
            }
            Move::Down | Move::Up => state.vertical(head, motion == Move::Down, count, window),
            _ => {
                for _ in 0..count {
                    let Some(next) = state.moved(head, motion) else {
                        break;
                    };
                    if motion == Move::SwapEnds {
                        return state.head_line();
                    }
                    if next == head {
                        break;
                    }
                    head = next;
                }
                head
            }
        };
        let point = state.point(head.0, head.1);
        if let Some(current) = state.current.as_mut() {
            current.head = point;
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
        (0..self.leaves.len())
            .filter(|&other| self.is_sibling(at, other))
            .collect()
    }

    fn next_leaf(&self, at: usize) -> Option<usize> {
        (at + 1..self.leaves.len()).find(|&other| self.is_sibling(at, other))
    }

    fn prev_leaf(&self, at: usize) -> Option<usize> {
        (0..at).rev().find(|&other| self.is_sibling(at, other))
    }

    fn is_sibling(&self, at: usize, other: usize) -> bool {
        self.leaves[other].keyed() && self.leaves[other].group == self.leaves[at].group
    }

    fn move_words(
        &self,
        mut head: (usize, usize),
        motion: Move,
        mut count: usize,
    ) -> (usize, usize) {
        if motion == Move::WordBack {
            return self.move_words_back(head, count);
        }
        let mut at = head.0;
        loop {
            for stop in word_stops(&self.leaves[at].text, motion == Move::WordEnd) {
                if head.0 == at && stop <= head.1 {
                    continue;
                }
                head = (at, stop);
                count -= 1;
                if count == 0 {
                    return head;
                }
            }
            if head.0 != at {
                // A whitespace-only element still has a first character.
                head = (at, 0);
                count -= 1;
                if count == 0 {
                    return head;
                }
            }
            let Some(next) = self.next_leaf(at) else {
                return head;
            };
            at = next;
        }
    }

    fn move_words_back(&self, (start, offset): (usize, usize), mut count: usize) -> (usize, usize) {
        let mut at = start;
        let mut recent = VecDeque::new();
        loop {
            // Word boundaries are defined from the start of the text. Retain
            // the last `count` before the head without rescanning for each.
            recent.clear();
            for stop in word_stops(&self.leaves[at].text, false)
                .take_while(|&stop| at != start || stop < offset)
            {
                if recent.len() == count {
                    recent.pop_front();
                }
                recent.push_back(stop);
            }
            if recent.len() == count {
                return (at, recent[0]);
            }
            // Crossing into a whitespace-only element takes one step.
            count -= recent.len().max(usize::from(at != start));
            if count == 0 {
                return (at, 0);
            }
            let Some(previous) = self.prev_leaf(at) else {
                return (at, 0);
            };
            at = previous;
        }
    }

    /// Where `motion` takes the head at `(at, offset)`.
    fn moved(&mut self, (at, offset): (usize, usize), motion: Move) -> Option<(usize, usize)> {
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
            Move::WordNext | Move::WordBack | Move::WordEnd | Move::Down | Move::Up => {
                unreachable!("word and line motions apply their count together")
            }
            Move::LineStart => (at, self.leaves[at].line_of(offset).1.start),
            Move::LineEnd => {
                let range = self.leaves[at].line_of(offset).1;
                (at, prev_grapheme(&text, range.end).max(range.start))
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
        (mut at, offset): (usize, usize),
        down: bool,
        mut count: usize,
        window: &Window,
    ) -> (usize, usize) {
        let (mut line, _) = self.leaves[at].line_of(offset);
        let goal = self.goal_x(at, offset, window);
        let start = (at, line);
        let mut layout = None;
        loop {
            let remaining = if down {
                self.leaves[at].line_count().saturating_sub(line + 1)
            } else {
                line
            };
            let step = count.min(remaining);
            line = if down { line + step } else { line - step };
            count -= step;
            if count == 0 {
                break;
            }
            let geometry = layout.get_or_insert_with(|| VerticalLayout::new(self, at));
            let Some(next) = geometry.beside(self, at, line, down, goal) else {
                break;
            };
            (at, line) = next;
            count -= 1;
            if count == 0 {
                break;
            }
        }
        if (at, line) == start {
            (at, offset)
        } else {
            self.on_line(at, line, goal, window)
        }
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
        let siblings = self.siblings(at);
        let along = |y: Pixels| if down { y } else { -y };
        let mut reached: Option<Pixels> = None;
        let mut edge: Option<Pixels> = None;
        for &other in &siblings {
            let leaf = &self.leaves[other];
            for index in 0..leaf.line_count() {
                let y = leaf.bounds.top() + leaf.line_height * index as f32;
                if edge.is_none_or(|known| along(y) > along(known)) {
                    edge = Some(y);
                }
                if along(y) >= along(target) && reached.is_none_or(|known| along(y) < along(known))
                {
                    reached = Some(y);
                }
            }
        }
        // Pick the row before the column. A line in a staggered table cell
        // can be just short of the page target and still belong to that row.
        let row = reached.or(edge)?;
        let (leaf, index, _) = siblings
            .into_iter()
            .filter_map(|at| {
                let leaf = &self.leaves[at];
                let index =
                    (f32::from(row - leaf.bounds.top()) / f32::from(leaf.line_height)).round();
                let y = leaf.bounds.top() + leaf.line_height * index;
                (index >= 0.
                    && (index as usize) < leaf.line_count()
                    && (y - row).abs() < leaf.line_height / 2.)
                    .then(|| {
                        let aside = (leaf.bounds.left() - goal)
                            .max(goal - leaf.bounds.right())
                            .max(px(0.));
                        (at, index as usize, aside)
                    })
            })
            .min_by(|a, b| f32::from(a.2).total_cmp(&f32::from(b.2)))?;
        Some(self.on_line(leaf, index, goal, window))
    }

    /// The nearest line below (or above) the line from `top` to `bottom` of
    /// leaf `at`, among `candidates` that `keep` allows.
    /// `LineBands` uses the reach and row tolerance of this search.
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

/// One vertical motion's line ranges. Nearby ranges share a band when
/// their lines could compete by column. Across bands, the closer one wins.
struct LineBands {
    leaves: Vec<usize>,
    bands: Vec<LineBand>,
}

struct LineBand {
    first: Pixels,
    last: Pixels,
    start: usize,
}

impl LineBands {
    fn new(mut leaves: Vec<usize>, state: &State) -> Self {
        let mut row_slack = px(0.);
        leaves.retain(|&at| {
            let leaf = &state.leaves[at];
            row_slack = row_slack.max(leaf.line_height / 2.);
            leaf.line_height > px(0.) && leaf.line_count() > 0
        });
        // Pixel offsets are signed when the reader is scrolled.
        leaves.sort_unstable_by(|&a, &b| {
            f32::from(state.leaves[a].bounds.top())
                .total_cmp(&f32::from(state.leaves[b].bounds.top()))
        });
        let mut bands: Vec<LineBand> = Vec::new();
        for (index, &at) in leaves.iter().enumerate() {
            let leaf = &state.leaves[at];
            let first = leaf.bounds.top();
            let last = first + leaf.line_height * (leaf.line_count() - 1) as f32;
            if let Some(band) = bands.last_mut()
                && first - band.last < row_slack
            {
                band.last = band.last.max(last);
            } else {
                bands.push(LineBand {
                    first,
                    last,
                    start: index,
                });
            }
        }
        // Keep the original tie-breaking order among candidates in each band.
        for index in 0..bands.len() {
            let end = bands.get(index + 1).map_or(leaves.len(), |band| band.start);
            leaves[bands[index].start..end].sort_unstable();
        }
        Self { leaves, bands }
    }

    fn nearest(
        &self,
        state: &State,
        at: usize,
        bounds: (Pixels, Pixels),
        down: bool,
        goal: Pixels,
        keep: impl Fn(usize) -> bool,
    ) -> Option<(usize, usize)> {
        let find = |index: usize| {
            let start = self.bands[index].start;
            let end = self
                .bands
                .get(index + 1)
                .map_or(self.leaves.len(), |band| band.start);
            state.nearest_line(&self.leaves[start..end], at, bounds, down, goal, &keep)
        };
        // Leave a little room for the rounding in nearest_line's line math.
        if down {
            let start = self
                .bands
                .partition_point(|band| band.last < bounds.1 - px(2.));
            (start..self.bands.len()).find_map(find)
        } else {
            let end = self
                .bands
                .partition_point(|band| band.first <= bounds.0 + px(2.));
            (0..end).rev().find_map(find)
        }
    }
}

type TableCell = (u32, u32, u32);
type CellLeaves = SmallVec<[usize; 2]>;
type RowSpans = SmallVec<[(Pixels, Pixels); 4]>;

struct VerticalLayout {
    siblings: LineBands,
    cells: HashMap<TableCell, LineBands>,
    columns: HashMap<(u32, u32), LineBands>,
}

impl VerticalLayout {
    fn new(state: &State, at: usize) -> Self {
        let siblings = state.siblings(at);
        let mut cells: HashMap<TableCell, CellLeaves> = HashMap::new();
        for &at in &siblings {
            if let Some(cell) = state.leaves[at].ctx.cell {
                cells.entry(cell).or_default().push(at);
            }
        }
        // A table is a grid if two cells in any row overlap vertically.
        // Once a table qualifies there is no need to compare its other rows.
        let mut rows: HashMap<(u32, u32), RowSpans> = HashMap::new();
        let mut grids = HashSet::new();
        for (&(table, row, _), leaves) in &cells {
            if grids.contains(&table) {
                continue;
            }
            let (top, bottom) = leaves.iter().map(|&at| state.leaves[at].bounds).fold(
                (px(f32::INFINITY), px(f32::NEG_INFINITY)),
                |(top, bottom), bounds| (top.min(bounds.top()), bottom.max(bounds.bottom())),
            );
            let spans = rows.entry((table, row)).or_default();
            if spans
                .iter()
                .any(|&(other_top, other_bottom)| other_bottom > top && other_top < bottom)
            {
                grids.insert(table);
            } else {
                spans.push((top, bottom));
            }
        }
        let mut columns: HashMap<(u32, u32), Vec<usize>> = HashMap::new();
        for &at in &siblings {
            if let Some((table, _, column)) = state.leaves[at].ctx.cell
                && grids.contains(&table)
            {
                columns.entry((table, column)).or_default().push(at);
            }
        }
        Self {
            siblings: LineBands::new(siblings, state),
            cells: cells
                .into_iter()
                .filter(|(_, leaves)| leaves.len() > 1)
                .map(|(cell, leaves)| (cell, LineBands::new(leaves.into_vec(), state)))
                .collect(),
            columns: columns
                .into_iter()
                .map(|(column, leaves)| (column, LineBands::new(leaves, state)))
                .collect(),
        }
    }

    fn beside(
        &self,
        state: &State,
        at: usize,
        line: usize,
        down: bool,
        goal: Pixels,
    ) -> Option<(usize, usize)> {
        let from = &state.leaves[at];
        let top = from.bounds.top() + from.line_height * line as f32;
        let bounds = (top, top + from.line_height);
        let find = |bands: &LineBands| bands.nearest(state, at, bounds, down, goal, |_| true);
        if let Some(cell @ (table, row, column)) = from.ctx.cell {
            // Finish the cell, then stay in its column if it is a grid.
            if let Some(next) = self.cells.get(&cell).and_then(find) {
                return Some(next);
            }
            if let Some(next) = self.columns.get(&(table, column)).and_then(|bands| {
                bands.nearest(state, at, bounds, down, goal, |other| {
                    let (_, other_row, _) = state.leaves[other].ctx.cell.expect("column leaf");
                    if down {
                        other_row > row
                    } else {
                        other_row < row
                    }
                })
            }) {
                return Some(next);
            }
        }
        find(&self.siblings)
    }
}
