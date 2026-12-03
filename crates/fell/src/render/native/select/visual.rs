//! Keyboard visual mode over reader text: `v` starts it on a character,
//! motions move the far end (the head) and `V` switches to whole lines.
//! Motions cross from one text element to the next within the message.
//!
//! Lines follow Vim with `wrap` on. A source line runs between hard breaks
//! (or the ends of a text element) however many screen lines it wraps
//! onto: `j`, `k`, `0`, `^`, `$`, `g_`, `{count}G` and `V` work on source
//! lines, and `gj`, `gk`, `g0`, `g$` and paging on screen lines.

use super::text_motion::{self, word_stops};

mod objects;
use super::*;
pub(crate) use objects::Object;
use smallvec::SmallVec;
use std::collections::{HashMap, HashSet, VecDeque};

/// Characters, whole source lines, or a block of screen lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VisualKind {
    Char,
    Line,
    Block,
}

impl VisualKind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Char => "visual",
            Self::Line => "visual line",
            Self::Block => "visual block",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Visual {
    pub kind: VisualKind,
    /// The column `j` and `k` keep, set by the first of a run of them.
    pub goal_x: Option<Pixels>,
    goal_edges: Option<CornerEdges>,
    /// With `goal_x`, the screen line within its source line `j` and `k`
    /// keep: together, Vim's column on a line that wraps.
    pub goal_row: Option<usize>,
    /// The character that set both coordinates of the source-line goal.
    source_origin: Option<SourceGoal>,
    /// After `$`, `j` and `k` keep to the ends of lines.
    pub line_end: bool,
    /// Geometry of the head's element at the end of the last vertical move.
    goal_from: Option<GoalLayout>,
}

/// The geometry that makes a saved screen column meaningful.
#[derive(Clone, Copy, Debug, PartialEq)]
struct GoalLayout {
    leaf: LeafId,
    left: Pixels,
    width: Pixels,
    rows: usize,
}

impl GoalLayout {
    fn of(leaf: &Leaf) -> Self {
        Self {
            leaf: leaf.id,
            left: leaf.bounds.left(),
            width: leaf.bounds.size.width,
            rows: leaf.line_count(),
        }
    }
}

/// The original character can recover a source goal after the reader rewraps,
/// even when the head is currently clamped to a shorter line.
#[derive(Clone, Copy, Debug)]
struct SourceGoal {
    layout: GoalLayout,
    offset: usize,
    edges: Option<CornerEdges>,
}

fn source_screen_row(leaf: &Leaf, offset: usize) -> usize {
    let start = leaf.source_line(offset).start;
    leaf.line_of(offset).0 - leaf.line_of(start).0
}

enum HeadColumn {
    Glyph,
    Keep,
    Step,
}

impl Visual {
    pub(super) fn new(kind: VisualKind) -> Self {
        Self {
            kind,
            goal_x: None,
            goal_edges: None,
            goal_row: None,
            source_origin: None,
            line_end: false,
            goal_from: None,
        }
    }
}

/// A character find: `f` (forward), `F`, `t` (till, forward) or `T`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Find {
    pub target: char,
    pub forward: bool,
    pub till: bool,
}

/// `H`, `M` and `L`: a line of the message on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OnScreen {
    Top,
    Middle,
    Bottom,
}

/// The selection visual mode last left, for `gv`.
#[derive(Clone, Debug)]
pub(crate) struct LastVisual {
    selection: Selection,
    kind: VisualKind,
}

/// A visual-mode motion of the head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Move {
    Left,
    Right,
    /// `w`, `b`, `e` and `ge`.
    WordNext,
    WordBack,
    WordEnd,
    WordEndBack,
    /// `W`, `B`, `E` and `gE`: WORDs, runs of anything but blanks.
    BigNext,
    BigBack,
    BigEnd,
    BigEndBack,
    /// `)` and `(`: the next sentence's start, or this one's.
    SentenceNext,
    SentenceBack,
    /// `f`, `F`, `t` and `T` with their character, on the source line.
    Find(Find),
    /// `;` and, reversed, `,`: the last find again.
    RepeatFind {
        reverse: bool,
    },
    /// `%`: the bracket matching the next one on the line.
    MatchBracket,
    /// `{count}%`: the line that far through the message.
    Percent,
    /// `j`: the next source line.
    Down,
    /// `k`: the source line before.
    Up,
    /// `gj`: the next screen line.
    ScreenDown,
    /// `gk`: the screen line before.
    ScreenUp,
    /// `0`: the source line's first character.
    LineStart,
    /// `^`: the source line's first character that is not a space.
    FirstNonBlank,
    /// `$`: the source line's last character. With a count, that many
    /// lines on, counting this one.
    LineEnd,
    /// `g_`: the source line's last character that is not a space.
    LastNonBlank,
    /// `g0`: the screen line's first character.
    ScreenLineStart,
    /// `g$`: the screen line's last character.
    ScreenLineEnd,
    /// `{count}G` and `{count}gg`: the first non-blank character of the
    /// message's source line `count`.
    ToLine,
    ParagraphNext,
    ParagraphBack,
    /// `o`: the other end becomes the head.
    SwapEnds,
    /// `O`: the other corner on the same screen row.
    SwapCorners,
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

/// The last character of `line` in `text`: its start when it is empty.
pub(super) fn line_last(text: &str, line: Range<usize>) -> usize {
    prev_grapheme(text, line.end).max(line.start)
}

/// `^`: the first character of `line` that is not a space, or its last
/// when it is all spaces.
pub(super) fn first_non_blank(text: &str, line: Range<usize>) -> usize {
    let source = &text[line.clone()];
    let lead = source.len() - source.trim_start().len();
    if lead < source.len() {
        line.start + lead
    } else {
        line_last(text, line)
    }
}

/// The edges of the glyph for byte `index` of a shaped line. In
/// mixed-direction text, glyph order on screen is not byte order, so this
/// looks the glyph up by its byte rather than by position.
pub(super) fn glyph_edges(
    spans: &[(Pixels, Pixels, usize)],
    index: usize,
) -> Option<(Pixels, Pixels)> {
    let mut best: Option<(Pixels, Pixels, usize)> = None;
    for &(left, right, at) in spans.iter().filter(|(_, _, at)| *at <= index) {
        match best.as_mut() {
            Some((start, end, byte)) if at == *byte => {
                *start = (*start).min(left);
                *end = (*end).max(right);
            }
            Some((_, _, byte)) if at < *byte => {}
            _ => best = Some((left, right, at)),
        }
    }
    best.map(|(left, right, _)| (left, right))
}

/// How visual mode starts, or reselects with `gv`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VisualStart {
    Char,
    Line,
    Block,
    Reselect,
}

impl ReaderSelection {
    /// Keyboard visual mode, if it is on.
    pub(crate) fn visual(&self) -> Option<VisualKind> {
        self.0.borrow().visual.map(|visual| visual.kind)
    }

    /// `v`: start visual mode on the selection there is, or on the first
    /// character of `group`'s text in view.
    #[cfg(test)]
    pub(crate) fn start_visual(&self, group: &str, viewport: Bounds<Pixels>) -> bool {
        self.start_visual_as(group, viewport, VisualStart::Char)
    }

    /// Start visual mode in message `group`. Before the reader has drawn
    /// that message, it starts on the next frame. In visual mode, `gv`
    /// swaps the selection with the one visual mode last left.
    pub(crate) fn start_visual_as(
        &self,
        group: &str,
        viewport: Bounds<Pixels>,
        start: VisualStart,
    ) -> bool {
        let mut state = self.0.borrow_mut();
        if state.leaves.iter().any(|leaf| {
            leaf.group
                .as_ref()
                .is_some_and(|known| known.as_ref() == group)
        }) {
            state.begin_visual(group, viewport, start)
        } else {
            state.visual_request = Some((group.to_owned().into(), 0, start));
            true
        }
    }

    /// Switch the selection's shape without moving its ends.
    pub(crate) fn set_visual_kind(&self, kind: VisualKind) {
        self.0.borrow_mut().set_visual_kind(kind);
    }

    /// How a start found nothing to select once its message was drawn,
    /// once: for a notice.
    pub(crate) fn take_visual_missed(&self) -> Option<VisualStart> {
        self.0.borrow_mut().visual_missed.take()
    }

    /// The selection as visual mode has it now, for `gv` to bring back
    /// after `Y` widens it to lines.
    pub(crate) fn visual_snapshot(&self) -> Option<LastVisual> {
        let state = self.0.borrow();
        Some(LastVisual {
            selection: state.current.clone()?,
            kind: state.visual?.kind,
        })
    }

    /// The kind of selection `gv` would bring back.
    pub(crate) fn last_visual_kind(&self) -> Option<VisualKind> {
        self.0.borrow().last_visual.as_ref().map(|last| last.kind)
    }

    pub(crate) fn last_visual_group(&self) -> Option<SharedString> {
        let state = self.0.borrow();
        let ((first, _), _) = state.span_of(&state.last_visual.as_ref()?.selection)?;
        state.leaves[first].group.clone()
    }

    /// What `gv` brings back next.
    pub(crate) fn set_last_visual(&self, last: LastVisual) {
        self.0.borrow_mut().last_visual = Some(last);
    }

    /// A mouse button is down on the reader's text.
    pub(crate) fn pressed(&self) -> bool {
        self.0.borrow().press.is_some()
    }

    /// Whether a `v` that waited for its message has just started, once:
    /// its line may be out of view.
    pub(crate) fn take_visual_reveal(&self) -> bool {
        std::mem::take(&mut self.0.borrow_mut().visual_reveal)
    }

    /// The `v`, `V` or `gv` waiting for its message to be drawn.
    pub(crate) fn visual_requested(&self) -> Option<VisualStart> {
        self.0
            .borrow()
            .visual_request
            .as_ref()
            .map(|request| request.2)
    }

    /// Forget a `v` still waiting for its message to be drawn.
    pub(crate) fn cancel_visual_request(&self) {
        self.0.borrow_mut().visual_request = None;
    }

    /// Leave visual mode and keep the selection, as a mouse selection;
    /// `gv` can bring visual mode back.
    pub(crate) fn leave_visual(&self) {
        let mut state = self.0.borrow_mut();
        state.remember_visual();
        state.visual = None;
    }

    /// Leave visual mode; the highlight fades out and `gv` can bring it
    /// back. The cursor stays at the head.
    pub(crate) fn end_visual(&self) {
        let mut state = self.0.borrow_mut();
        state.cursor = state.current.as_ref().map(|current| current.head.clone());
        state.remember_visual();
        state.visual = None;
        state.close_menu();
        state.clear();
    }

    /// After `y`: leave visual mode with the cursor where Vim puts it after
    /// a yank, at the selection's start (the start of its first line when
    /// it is whole lines), unless it is already on that first line.
    pub(crate) fn end_visual_yanked(&self) {
        let block_start = {
            let state = self.0.borrow();
            state
                .block_now()
                .and_then(|block| block.start())
                .map(|(at, offset)| state.point(at, offset))
        };
        self.end_visual();
        let mut state = self.0.borrow_mut();
        if let Some(start) = block_start {
            state.cursor = Some(start);
            return;
        }
        let Some(last) = state.last_visual.clone() else {
            return;
        };
        let (Some(anchor), Some(head)) = (
            state.resolve(&last.selection.anchor.0),
            state.resolve(&last.selection.head),
        ) else {
            return;
        };
        let lines = last.kind == VisualKind::Line;
        let start = anchor.min(head);
        let head_line = state.leaves[head.0].source_line(head.1);
        let on_first = head.0 == start.0 && head_line.start <= start.1 && start.1 <= head_line.end;
        // Only a yank of several lines made from the first keeps the
        // cursor's column there, as Vim 9.1 does.
        let end = anchor.max(head);
        let one_line = end.0 == start.0 && state.leaves[end.0].source_line(end.1) == head_line;
        let on_first = on_first && !one_line;
        let spot = if lines {
            if on_first {
                head
            } else {
                (start.0, state.leaves[start.0].source_line(start.1).start)
            }
        } else {
            start
        };
        state.cursor = Some(state.point(spot.0, spot.1));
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
        let kind = state.visual?.kind;
        // The mouse has the selection until it lets go.
        if state.press.is_some() {
            return None;
        }
        // A motion that cannot move keeps the column, as in Vim.
        let goal_before = state.visual;
        if let Some(visual) = state.visual.as_mut() {
            match motion {
                Move::Down | Move::Up => {}
                // The screen column stays; the row is the source line's.
                Move::ScreenDown | Move::ScreenUp => visual.goal_row = None,
                _ => {
                    visual.goal_x = None;
                    visual.goal_row = None;
                    visual.line_end = motion == Move::LineEnd;
                }
            }
        }
        // A line number can be past any count of steps.
        let count = if motion == Move::ToLine {
            count.max(1)
        } else {
            count.clamp(1, 10_000)
        };
        let mut head = state
            .current
            .as_ref()
            .and_then(|current| state.resolve(&current.head))?;
        let start = head;
        head = match motion {
            Move::SwapEnds | Move::SwapCorners => {
                state.swap_ends(
                    motion == Move::SwapCorners && kind == VisualKind::Block,
                    window,
                )?;
                return state.head_line();
            }
            Move::WordNext
            | Move::WordBack
            | Move::WordEnd
            | Move::WordEndBack
            | Move::BigNext
            | Move::BigBack
            | Move::BigEnd
            | Move::BigEndBack => state.move_words(head, motion, count),
            Move::SentenceNext | Move::SentenceBack => {
                state.move_sentences(head, count, motion == Move::SentenceNext)
            }
            Move::Find(find) => {
                state.last_find = Some(find);
                state.find(head, find, count, false)
            }
            Move::RepeatFind { reverse } => match state.last_find {
                Some(find) => state.find(
                    head,
                    Find {
                        forward: find.forward != reverse,
                        ..find
                    },
                    count,
                    true,
                ),
                None => head,
            },
            Move::MatchBracket => state.match_bracket(head).unwrap_or(head),
            // Vim moves nowhere past 100%.
            Move::Percent if count > 100 => head,
            Move::Percent => {
                let total = state.message_lines(head.0);
                let line = (count * total).div_ceil(100);
                state.to_line(head.0, line).unwrap_or(head)
            }
            Move::Down | Move::Up => {
                let head = state.source_vertical(head, motion == Move::Down, count, window);
                state.keep_goal_from(head.0);
                head
            }
            Move::ScreenDown | Move::ScreenUp => {
                let head = state.vertical(head, motion == Move::ScreenDown, count, window);
                state.keep_goal_from(head.0);
                head
            }
            // `3$` and `3g$`: two lines on, then to the end.
            Move::LineEnd | Move::LastNonBlank | Move::ScreenLineEnd => {
                if count > 1 {
                    head = if motion == Move::ScreenLineEnd {
                        state.vertical(head, true, count - 1, window)
                    } else {
                        state.source_vertical(head, true, count - 1, window)
                    };
                    if let Some(visual) = state.visual.as_mut() {
                        visual.goal_x = None;
                        visual.goal_row = None;
                    }
                }
                state.moved(head, motion).unwrap_or(head)
            }
            Move::ToLine => state.to_line(head.0, count).unwrap_or(head),
            _ => {
                for _ in 0..count {
                    let Some(next) = state.moved(head, motion) else {
                        break;
                    };
                    if next == head {
                        break;
                    }
                    head = next;
                }
                head
            }
        };
        // A motion that fails (nothing to move to) keeps the column, as in
        // Vim. One that names a column (`$`, `0`, `^`, `gg`, `G`) sets it
        // even where the head already is.
        let failed = head == start
            && matches!(
                motion,
                Move::Left
                    | Move::Right
                    | Move::WordNext
                    | Move::WordBack
                    | Move::WordEnd
                    | Move::WordEndBack
                    | Move::BigNext
                    | Move::BigBack
                    | Move::BigEnd
                    | Move::BigEndBack
                    | Move::SentenceNext
                    | Move::SentenceBack
                    | Move::ParagraphNext
                    | Move::ParagraphBack
                    | Move::Find(_)
                    | Move::RepeatFind { .. }
                    | Move::MatchBracket
                    | Move::Percent
            );
        if failed {
            state.visual = goal_before;
        }
        let column = match motion {
            _ if failed => HeadColumn::Keep,
            Move::Down | Move::Up | Move::ScreenDown | Move::ScreenUp => HeadColumn::Keep,
            Move::Left | Move::Right => HeadColumn::Step,
            _ => HeadColumn::Glyph,
        };
        state.move_visual_head(head, column, window);
        let to_end =
            kind == VisualKind::Block && state.visual.is_some_and(|visual| visual.line_end);
        if let Some(current) = state.current.as_mut() {
            current.block_to_end = to_end;
        }
        state.head_line()
    }

    /// `H`, `M` and `L`: the head to a line of its message on screen, in
    /// `viewport`. Returns the head's line.
    pub(crate) fn visual_on_screen(
        &self,
        place: OnScreen,
        count: usize,
        viewport: Bounds<Pixels>,
    ) -> Option<Bounds<Pixels>> {
        let mut state = self.0.borrow_mut();
        state.visual?;
        if state.press.is_some() {
            return None;
        }
        let (at, _) = state
            .current
            .as_ref()
            .and_then(|current| state.resolve(&current.head))?;
        let (at, offset) = state.on_screen(at, place, count.clamp(1, 10_000), viewport)?;
        if let Some(visual) = state.visual.as_mut() {
            visual.goal_x = None;
            visual.goal_row = None;
            visual.line_end = false;
        }
        let head = state.point(at, offset);
        if let Some(current) = state.current.as_mut() {
            current.head = head;
            current.block_edges[1] = None;
            current.block_to_end = false;
        }
        state.head_line()
    }

    /// Where paging stops at the message's edges. A tall image at the
    /// end can be paged up to its bottom.
    pub(crate) fn message_extent(&self, page_height: Pixels) -> Option<(Pixels, Pixels)> {
        let state = self.0.borrow();
        let (at, _) = state
            .current
            .as_ref()
            .and_then(|current| state.resolve(&current.head))?;
        let mut extent: Option<(Pixels, Pixels)> = None;
        for leaf in state.siblings(at) {
            let leaf = &state.leaves[leaf];
            if leaf.pinned() || leaf.line_count() == 0 {
                continue;
            }
            let first_top = leaf.bounds.top();
            let last_top = if leaf.is_object() {
                first_top.max(leaf.bounds.bottom() - page_height)
            } else {
                first_top + leaf.line_height * (leaf.line_count() - 1) as f32
            };
            extent = Some(match extent {
                None => (first_top, last_top),
                Some((first, last)) => (first.min(first_top), last.max(last_top)),
            });
        }
        extent
    }

    /// `Ctrl-d` and `Ctrl-u`: move the head about `distance` down (or up,
    /// if negative) on screen. Returns its line before and after.
    pub(crate) fn visual_page(
        &self,
        distance: Pixels,
        viewport: Bounds<Pixels>,
        window: &Window,
    ) -> Option<(Bounds<Pixels>, Bounds<Pixels>)> {
        let mut state = self.0.borrow_mut();
        state.visual?;
        if state.press.is_some() {
            return None;
        }
        let before = state.head_line()?;
        // Paging keeps the screen column, as `gj` does.
        if let Some(visual) = state.visual.as_mut() {
            visual.goal_row = None;
        }
        let (at, offset) = state.page(distance, viewport, window)?;
        state.move_visual_head((at, offset), HeadColumn::Keep, window);
        Some((before, state.head_line()?))
    }

    /// Where the head's line is on screen, to keep it in view.
    pub(crate) fn head_line(&self) -> Option<Bounds<Pixels>> {
        self.0.borrow().head_line()
    }

    /// Link painted over the character at the visual head, using the
    /// drawn hitboxes and the shape of just that screen line.
    pub(crate) fn visual_head_link(&self, window: &Window) -> Option<Arc<str>> {
        let state = self.0.borrow();
        if state.link_hitboxes.is_empty() {
            return None;
        }
        state.visual.as_ref()?;
        let selection = state.current.as_ref()?;
        let (at, offset) = state.resolve(&selection.head)?;
        let leaf = &state.leaves[at];
        if !matches!(leaf.lines, Lines::Mail { .. }) {
            return None;
        }
        let (line, range) = leaf.line_of(offset);
        let text = leaf.text.get(offset..range.end)?;
        let end = offset + text.chars().next()?.len_utf8();
        let (shaped, origin) = leaf.shape(line, window);
        let character = line_rects(
            shaped.layout(),
            &leaf.text[range.clone()],
            origin,
            leaf.line_height,
            (offset - range.start, end - range.start),
        );
        state
            .link_hitboxes
            .iter()
            .rev()
            .find_map(|(hitbox, target)| {
                character
                    .iter()
                    .any(|rect| !rect.intersect(&hitbox.bounds).is_empty())
                    .then(|| target.clone())
            })
    }

    pub(crate) fn image_on_screen(image: Bounds<Pixels>, viewport: Bounds<Pixels>) -> bool {
        let height = image.bottom().min(viewport.bottom()) - image.top().max(viewport.top());
        height > px(0.) && height >= image.size.height.min(viewport.size.height).min(px(20.))
    }

    pub(crate) fn head_is_object(&self) -> bool {
        let state = self.0.borrow();
        state
            .current
            .as_ref()
            .and_then(|current| state.resolve(&current.head))
            .is_some_and(|(at, _)| state.leaves[at].is_object())
    }

    pub(crate) fn head_is_pinned(&self) -> bool {
        let state = self.0.borrow();
        state
            .current
            .as_ref()
            .and_then(|current| state.resolve(&current.head))
            .is_some_and(|(at, _)| state.leaves[at].pinned())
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

    pub(super) fn begin_visual(
        &mut self,
        group: &str,
        viewport: Bounds<Pixels>,
        start: VisualStart,
    ) -> bool {
        match start {
            VisualStart::Reselect => self.reselect_visual(),
            VisualStart::Char | VisualStart::Line | VisualStart::Block => {
                let started = self.start_visual(group, viewport);
                if started {
                    match start {
                        VisualStart::Line => self.set_visual_kind(VisualKind::Line),
                        VisualStart::Block => self.set_visual_kind(VisualKind::Block),
                        _ => {}
                    }
                }
                started
            }
        }
    }

    fn set_visual_kind(&mut self, kind: VisualKind) {
        let Some(visual) = self.visual.as_mut() else {
            return;
        };
        visual.kind = kind;
        if let Some(current) = self.current.as_mut() {
            let unit = match kind {
                VisualKind::Char => Unit::Char,
                VisualKind::Line => Unit::Line,
                VisualKind::Block => Unit::Block,
            };
            if unit != current.unit {
                current.block_edges = [None; 2];
            }
            current.unit = unit;
            current.inclusive = kind != VisualKind::Line;
            current.block_to_end = kind == VisualKind::Block && visual.line_end;
        }
    }

    /// `gv`: the selection visual mode last left, while its text is still
    /// drawn natively. In visual mode, it and the current one swap.
    fn reselect_visual(&mut self) -> bool {
        if self.press.is_some() {
            return false;
        }
        let Some(last) = self.last_visual.clone() else {
            return false;
        };
        let drawn = |point: &TextPoint| {
            self.resolve(point)
                .is_some_and(|(at, _)| self.leaves[at].keyed())
        };
        if !(drawn(&last.selection.anchor.0)
            && drawn(&last.selection.anchor.1)
            && drawn(&last.selection.head))
        {
            return false;
        }
        // From visual mode the two swap; from normal mode it stays the last.
        self.remember_visual();
        self.clear_for_replacement();
        let line_end = last.selection.block_to_end;
        self.select(last.selection);
        self.visual = Some(Visual {
            line_end,
            ..Visual::new(last.kind)
        });
        true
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
        if let Some(current) = self.current.as_ref()
            && matches!(current.unit, Unit::Line | Unit::Block)
            && self.span_of(current).is_some()
        {
            let kind = if current.unit == Unit::Block {
                VisualKind::Block
            } else {
                VisualKind::Line
            };
            self.visual = Some(Visual {
                line_end: current.block_to_end,
                ..Visual::new(kind)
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
                current.block_to_end = false;
            }
            self.visual = Some(Visual::new(VisualKind::Char));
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
        // Where the cursor is, as Vim's stays where visual mode, a yank or
        // a click left it, while that line is in this message and any of it
        // is in view (the reader then glides it in whole): `vf(`, `Esc`,
        // then `vi(`. Scrolled up past it, the last line in view, as Vim
        // moves the cursor into the window.
        let cursor = self.cursor.as_ref().and_then(|cursor| {
            let (at, offset) = self.resolve(cursor)?;
            let leaf = &self.leaves[at];
            let top = leaf.bounds.top() + leaf.line_height * leaf.line_of(offset).0 as f32;
            if !ours.contains(&at) {
                return None;
            }
            if leaf.pinned() || (top < viewport.bottom() && top + leaf.line_height > viewport.top())
            {
                // A caret past the text's last character is on it.
                return Some((at, offset.min(last_char(&leaf.text))));
            }
            if top < viewport.bottom() {
                return None;
            }
            // Below the view: the last whole line of the message in it.
            ours.iter().rev().find_map(|&at| {
                let leaf = &self.leaves[at];
                (0..leaf.line_count()).rev().find_map(|line| {
                    let top = leaf.bounds.top() + leaf.line_height * line as f32;
                    (top >= viewport.top() && top + leaf.line_height <= viewport.bottom())
                        .then(|| (at, leaf.line_range(line).start))
                })
            })
        });
        if let Some((at, offset)) = cursor {
            let point = self.point(at, offset);
            self.clear_for_replacement();
            self.select(Selection {
                anchor: (point.clone(), point.clone()),
                head: point,
                unit: Unit::Char,
                inclusive: true,
                block_to_end: false,
                block_edges: [None; 2],
            });
            self.visual = Some(Visual::new(VisualKind::Char));
            return true;
        }
        // The first of its lines the viewport shows any of, as the reader
        // counts a line visible. Scrolled away from all of them, the
        // nearest line, which the reader then glides into view.
        let visible = |at: usize| {
            let leaf = &self.leaves[at];
            let bounds = leaf.bounds;
            !leaf.pinned() && bounds.bottom() > viewport.top() && bounds.top() < viewport.bottom()
        };
        let in_view = ours
            .iter()
            .copied()
            .find(|&at| self.leaves[at].ctx.header.is_none() && visible(at))
            .or_else(|| ours.iter().copied().find(|&at| visible(at)));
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
            block_to_end: false,
            block_edges: [None; 2],
        });
        self.visual = Some(Visual::new(VisualKind::Char));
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
        let after = if current.unit == Unit::Block {
            self.block_now()?.head_on_right != self.leaves[at].rtl()
        } else {
            (leaf, offset) >= self.resolve(&current.anchor.0)?
        };
        let text = &self.leaves[at].text;
        let end = next_grapheme(text, offset);
        let shown = self
            .now
            .map_or(1., |now| motion::progress(self.arriving.as_ref(), now));
        Some((offset..end.max(offset), after, shown))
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

    /// Word motions, `count` times across the message's elements: an
    /// element's end is a word boundary.
    fn move_words(&self, head: (usize, usize), motion: Move, count: usize) -> (usize, usize) {
        let big = matches!(
            motion,
            Move::BigNext | Move::BigBack | Move::BigEnd | Move::BigEndBack
        );
        let ends = matches!(
            motion,
            Move::WordEnd | Move::BigEnd | Move::WordEndBack | Move::BigEndBack
        );
        if matches!(
            motion,
            Move::WordBack | Move::BigBack | Move::WordEndBack | Move::BigEndBack
        ) {
            self.move_words_back(head, count, ends, big)
        } else {
            self.move_words_on(head, count, ends, big)
        }
    }

    fn move_words_on(
        &self,
        mut head: (usize, usize),
        mut count: usize,
        ends: bool,
        big: bool,
    ) -> (usize, usize) {
        let mut at = head.0;
        loop {
            for stop in word_stops(&self.leaves[at].text, ends, big, !ends) {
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
                // `w` past the last word goes to the message's end, as Vim
                // goes to the end of the buffer.
                let end = (at, last_char(&self.leaves[at].text));
                return if ends { head } else { head.max(end) };
            };
            at = next;
        }
    }

    fn move_words_back(
        &self,
        (start, offset): (usize, usize),
        mut count: usize,
        ends: bool,
        big: bool,
    ) -> (usize, usize) {
        let mut at = start;
        let mut recent = VecDeque::new();
        loop {
            // Word boundaries are defined from the start of the text. Retain
            // the last `count` before the head without rescanning for each.
            recent.clear();
            for stop in word_stops(&self.leaves[at].text, ends, big, true)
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

    /// `)` and `(`, `count` times: sentence starts, with each element's
    /// first sentence starting it.
    fn move_sentences(
        &self,
        (start, offset): (usize, usize),
        mut count: usize,
        forward: bool,
    ) -> (usize, usize) {
        let mut at = start;
        let mut reached = (start, offset);
        loop {
            let mut starts = text_motion::sentence_starts(&self.leaves[at].text);
            if starts.is_empty() {
                starts.push(0);
            }
            let steps: Vec<usize> = if forward {
                starts
                    .into_iter()
                    .filter(|&stop| at != start || stop > offset)
                    .collect()
            } else {
                starts
                    .into_iter()
                    .rev()
                    .filter(|&stop| at != start || stop < offset)
                    .collect()
            };
            if let Some(&stop) = steps.get(count - 1) {
                return (at, stop);
            }
            count -= steps.len();
            if let Some(&stop) = steps.last() {
                reached = (at, stop);
            }
            let Some(next) = (if forward {
                self.next_leaf(at)
            } else {
                self.prev_leaf(at)
            }) else {
                // `)` past the last sentence goes to the message's end.
                if forward {
                    return reached.max((at, last_char(&self.leaves[at].text)));
                }
                return reached;
            };
            at = next;
        }
    }

    /// `f`, `F`, `t` or `T`: on the head's source line, or no move.
    fn find(
        &self,
        (at, offset): (usize, usize),
        find: Find,
        count: usize,
        repeat: bool,
    ) -> (usize, usize) {
        let leaf = &self.leaves[at];
        let line = leaf.source_line(offset);
        text_motion::find_in_line(
            &leaf.text,
            line,
            offset,
            (find.target, find.forward, find.till),
            count,
            repeat,
        )
        .map_or((at, offset), |found| (at, found))
    }

    /// `%`: the bracket matching the first one at or after the head on its
    /// source line, through the message's following (or earlier) elements.
    fn match_bracket(&self, (at, offset): (usize, usize)) -> Option<(usize, usize)> {
        let leaf = &self.leaves[at];
        let (start, bracket) =
            text_motion::first_bracket(&leaf.text, leaf.source_line(offset), offset)?;
        let mut depth = 0;
        let mut from = Some(at);
        let mut first = true;
        while let Some(index) = from {
            let text = &self.leaves[index].text;
            let found = if first {
                text_motion::scan_bracket(text, start, bracket, &mut depth)
            } else if bracket.forward {
                text_motion::scan_bracket(text, 0, bracket, &mut depth)
            } else {
                text_motion::scan_bracket(text, text.len(), bracket, &mut depth)
            };
            if let Some(found) = found {
                return Some((index, found));
            }
            first = false;
            from = if bracket.forward {
                self.next_leaf(index)
            } else {
                self.prev_leaf(index)
            };
        }
        None
    }

    /// How many source lines `at`'s message has.
    fn message_lines(&self, at: usize) -> usize {
        self.siblings(at)
            .into_iter()
            .map(|leaf| source_line_count(&self.leaves[leaf].text))
            .sum()
    }

    /// `H`, `M` and `L`: the first character that is not blank of the
    /// `count`th screen line of `at`'s message from the top of `viewport`
    /// (or the middle one, or the `count`th from the bottom), among the
    /// lines it shows whole.
    pub(super) fn on_screen(
        &self,
        at: usize,
        place: OnScreen,
        count: usize,
        viewport: Bounds<Pixels>,
    ) -> Option<(usize, usize)> {
        let mut rows: Vec<(Pixels, usize, usize, Pixels)> = Vec::new();
        for leaf_at in self.siblings(at) {
            let leaf = &self.leaves[leaf_at];
            if leaf.is_object() {
                let top = leaf.bounds.top().max(viewport.top());
                if ReaderSelection::image_on_screen(leaf.bounds, viewport) {
                    rows.push((top, leaf_at, 0, px(1.)));
                }
                continue;
            }
            if leaf.line_height <= px(0.) {
                continue;
            }
            let first = (f32::from(viewport.top() - leaf.bounds.top())
                / f32::from(leaf.line_height))
            .ceil()
            .max(0.) as usize;
            for line in first..leaf.line_count() {
                let top = leaf.bounds.top() + leaf.line_height * line as f32;
                if top + leaf.line_height > viewport.bottom() {
                    break;
                }
                rows.push((top, leaf_at, line, leaf.line_height));
            }
        }
        // One row per line on screen: a table row's lines count once, by
        // the cell that comes first, with paging's half-line tolerance for
        // staggered cells.
        rows.sort_by(|a, b| {
            f32::from(a.0)
                .total_cmp(&f32::from(b.0))
                .then(a.1.cmp(&b.1))
        });
        rows.dedup_by(|later, kept| (later.0 - kept.0).abs() < kept.3 / 2.);
        let last = rows.len().checked_sub(1)?;
        let index = match place {
            OnScreen::Top => (count - 1).min(last),
            OnScreen::Middle => last / 2,
            OnScreen::Bottom => last - (count - 1).min(last),
        };
        let (_, leaf_at, line, _) = rows[index];
        let leaf = &self.leaves[leaf_at];
        Some((leaf_at, first_non_blank(&leaf.text, leaf.line_range(line))))
    }

    /// Where `motion` takes the head at `(at, offset)`.
    fn moved(&self, (at, offset): (usize, usize), motion: Move) -> Option<(usize, usize)> {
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
            Move::WordNext
            | Move::WordBack
            | Move::WordEnd
            | Move::WordEndBack
            | Move::BigNext
            | Move::BigBack
            | Move::BigEnd
            | Move::BigEndBack
            | Move::SentenceNext
            | Move::SentenceBack
            | Move::Find(_)
            | Move::RepeatFind { .. }
            | Move::MatchBracket
            | Move::Percent
            | Move::Down
            | Move::Up
            | Move::ScreenDown
            | Move::ScreenUp
            | Move::ToLine => {
                unreachable!("word and line motions apply their count together")
            }
            Move::LineStart => (at, self.leaves[at].source_line(offset).start),
            Move::LineEnd => (at, line_last(&text, self.leaves[at].source_line(offset))),
            Move::FirstNonBlank => (
                at,
                first_non_blank(&text, self.leaves[at].source_line(offset)),
            ),
            Move::LastNonBlank => {
                let line = self.leaves[at].source_line(offset);
                let trimmed = text[line.clone()].trim_end().len();
                (at, line_last(&text, line.start..line.start + trimmed))
            }
            Move::ScreenLineStart => (at, self.leaves[at].line_of(offset).1.start),
            Move::ScreenLineEnd => (at, line_last(&text, self.leaves[at].line_of(offset).1)),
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
            Move::SwapEnds | Move::SwapCorners => unreachable!("swaps move both ends"),
        })
    }

    fn swap_ends(&mut self, same_row: bool, window: &Window) -> Option<()> {
        let current = self.current.as_ref()?;
        let (anchor, head, block_edges) = if same_row {
            let anchor = self.resolve(&current.anchor.0)?;
            let head = self.resolve(&current.head)?;
            let [anchor_edges, head_edges] = current.block_edges;
            let anchor_edges =
                CornerEdges::at(&self.leaves[anchor.0], anchor.1, anchor_edges, window);
            let head_edges = CornerEdges::at(&self.leaves[head.0], head.1, head_edges, window);
            let (anchor, a) = self.block_corner(anchor, head_edges, window)?;
            let (head, h) = self.block_corner(head, anchor_edges, window)?;
            (anchor, head, [Some(a), Some(h)])
        } else {
            (
                current.head.clone(),
                current.anchor.0.clone(),
                [current.block_edges[1], current.block_edges[0]],
            )
        };
        let current = self.current.as_mut()?;
        current.head = head;
        current.anchor = (anchor.clone(), anchor);
        current.block_to_end = false;
        current.block_edges = block_edges;
        Some(())
    }

    fn block_corner(
        &self,
        (at, offset): (usize, usize),
        edges: CornerEdges,
        window: &Window,
    ) -> Option<(TextPoint, CornerEdges)> {
        let row = &self.leaves[at];
        if row.is_object() {
            return Some((self.point(at, offset), edges.shift(-row.bounds.left())));
        }
        let y = row.bounds.top() + row.line_height * (row.line_of(offset).0 as f32 + 0.5);
        let (at, hit) = self.hit(point(edges.center(), y), row.group.as_ref(), true, window)?;
        let left = self.leaves[at].glyph_edges(hit.under, window).0;
        Some((self.point(at, hit.under), edges.shift(-left)))
    }

    fn move_visual_head(
        &mut self,
        (at, offset): (usize, usize),
        column: HeadColumn,
        window: &Window,
    ) {
        let head = self.point(at, offset);
        if let Some(selection) = self.current.as_mut() {
            selection.block_edges[1] = match column {
                HeadColumn::Glyph => None,
                // The edges are relative to the head glyph, so moving it
                // horizontally shifts the whole band by one glyph.
                HeadColumn::Step => selection.block_edges[1],
                HeadColumn::Keep if selection.head == head => selection.block_edges[1],
                HeadColumn::Keep => self
                    .visual
                    .and_then(|visual| visual.goal_x.and(visual.goal_edges))
                    .and_then(|edges| {
                        let (left, right) = self.leaves[at].glyph_edges(offset, window);
                        // Clamp the drawn block on short rows and keep the
                        // exact goal for a later row that reaches it.
                        (left..=right)
                            .contains(&edges.center())
                            .then(|| edges.shift(-left))
                    }),
            };
            selection.head = head;
        }
    }

    pub(super) fn remember_visual(&mut self) {
        if let (Some(visual), Some(selection)) = (self.visual, self.current.clone()) {
            self.last_visual = Some(LastVisual {
                selection,
                kind: visual.kind,
            });
        }
    }

    /// `j` and `k`: the source line below or above, `count` times. Within
    /// an element that is the next hard line; past its end, the line
    /// beside it on screen, as `gj` finds it, so a table keeps its column.
    fn source_vertical(
        &mut self,
        (mut at, offset): (usize, usize),
        down: bool,
        count: usize,
        window: &Window,
    ) -> (usize, usize) {
        let (goal_row, goal) = self.source_goal(at, offset, window);
        let mut line = self.leaves[at].source_line(offset);
        let start = (at, line.start);
        let mut layout = None;
        for _ in 0..count {
            let leaf = &self.leaves[at];
            if down && line.end < source_end(&leaf.text) {
                line = leaf.source_line(line.end + 1);
                continue;
            }
            if !down && line.start > 0 {
                line = leaf.source_line(line.start - 1);
                continue;
            }
            // Past the element's edge, from the source line's last (or
            // first) screen line.
            let edge = leaf.line_of(if down { line.end } else { line.start }).0;
            let bottom = leaf.bounds.top() + leaf.line_height * (edge + 1) as f32;
            let pinned = leaf.pinned();
            let geometry = layout.get_or_insert_with(|| VerticalLayout::new(self, at));
            // Going down, a source line that starts beside this one (a
            // wrapped cell in the same table row) is not below it: look
            // past its end.
            let mut from = (at, edge);
            let mut found = None;
            for _ in 0..self.leaves.len() {
                let Some((next, screen)) = geometry.beside(self, from.0, from.1, down, goal) else {
                    break;
                };
                let leaf = &self.leaves[next];
                let mut source = leaf.source_line(leaf.line_range(screen).start);
                // Its own next source line may already be below.
                loop {
                    let first = leaf.line_of(source.start).0;
                    let top = leaf.bounds.top() + leaf.line_height * first as f32;
                    if !down || pinned || top >= bottom - px(1.) {
                        found = Some((next, source.clone()));
                        break;
                    }
                    if source.end >= source_end(&leaf.text) {
                        break;
                    }
                    source = leaf.source_line(source.end + 1);
                }
                if found.is_some() {
                    break;
                }
                from = (next, leaf.line_of(source.end).0);
            }
            let Some((next, source)) = found else {
                break;
            };
            at = next;
            line = source;
        }
        if (at, line.start) == start {
            return (at, offset);
        }
        self.on_source_line(at, line, goal_row, goal, window)
    }

    /// The head's place on source line `line` of leaf `at`: on the goal's
    /// screen line within it at the goal column, or at its end after `$`
    /// or when it has fewer screen lines, as Vim keeps a column.
    fn on_source_line(
        &self,
        at: usize,
        line: Range<usize>,
        goal_row: usize,
        goal: Pixels,
        window: &Window,
    ) -> (usize, usize) {
        let leaf = &self.leaves[at];
        let first = leaf.line_of(line.start).0;
        let last = leaf.line_of(line.end).0;
        let row = first + goal_row;
        if self.visual.is_some_and(|visual| visual.line_end) || row > last {
            return (at, line_last(&leaf.text, line));
        }
        self.on_line(at, row, goal, window)
    }

    /// The column and the screen line within its source line that `j` and
    /// `k` keep: set by the first of a run of them from the head.
    fn source_goal(&mut self, at: usize, offset: usize, window: &Window) -> (usize, Pixels) {
        let (goal, origin) = self.column_goal(at, offset, window);
        if let Some(row) = self.visual.and_then(|visual| visual.goal_row) {
            return (row, goal);
        }
        let leaf = &self.leaves[at];
        let row = source_screen_row(leaf, offset);
        if let Some(visual) = self.visual.as_mut() {
            visual.goal_row = Some(row);
            // An x carried in from a screen motion may come from a different
            // character, especially when the head is on a short line.
            visual.source_origin = origin;
        }
        (row, goal)
    }

    /// `{count}G`: the first non-blank character of source line `number`
    /// of `at`'s message, counting from 1, or of its last line.
    fn to_line(&self, at: usize, number: usize) -> Option<(usize, usize)> {
        let siblings = self.siblings(at);
        let mut left = number.max(1) - 1;
        let mut previous_field = None;
        for &leaf in &siblings {
            let current = &self.leaves[leaf];
            let field = current.ctx.header.map(HeaderPart::field);
            if std::mem::replace(&mut previous_field, field)
                .is_some_and(|previous| field == Some(previous))
            {
                continue;
            }
            let text = &current.text;
            let lines = source_line_count(text);
            if left < lines {
                let start = match left {
                    0 => 0,
                    _ => text
                        .match_indices('\n')
                        .nth(left - 1)
                        .map_or(0, |(at, _)| at + 1),
                };
                return Some((leaf, first_non_blank(text, source_line(text, start))));
            }
            left -= lines;
        }
        let last = *siblings.last()?;
        let text = &self.leaves[last].text;
        Some((last, first_non_blank(text, source_line(text, text.len()))))
    }

    /// `gj` and `gk`: the character on the screen line below or above, as
    /// near the column the run of them started from as the line allows.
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
    pub(super) fn goal_x(&mut self, at: usize, offset: usize, window: &Window) -> Pixels {
        self.column_goal(at, offset, window).0
    }

    fn column_goal(
        &mut self,
        at: usize,
        offset: usize,
        window: &Window,
    ) -> (Pixels, Option<SourceGoal>) {
        self.refresh_goal(window);
        match self.visual.and_then(|visual| visual.goal_x) {
            Some(goal) => (goal, None),
            None => {
                let saved = self
                    .current
                    .as_ref()
                    .and_then(|selection| selection.block_edges[1]);
                let leaf = &self.leaves[at];
                let layout = GoalLayout::of(leaf);
                let edges = CornerEdges::at(leaf, offset, saved, window);
                let x = if leaf.is_object() && saved.is_none() {
                    edges.left
                } else {
                    edges.center()
                };
                if let Some(visual) = self.visual.as_mut() {
                    visual.goal_x = Some(x);
                    visual.goal_edges = saved.map(|_| edges);
                    visual.goal_from = Some(layout);
                }
                (
                    x,
                    Some(SourceGoal {
                        layout,
                        offset,
                        edges: saved,
                    }),
                )
            }
        }
    }

    /// The head's element as `j` and `k` leave it, with the goal they keep:
    /// the next one checks it is still laid out the same.
    fn keep_goal_from(&mut self, at: usize) {
        if let Some(visual) = self.visual.as_mut() {
            visual.goal_from = Some(GoalLayout::of(&self.leaves[at]));
        }
    }

    /// Refresh both coordinates from the saved character after a rewrap.
    /// A screen-line motion, or an origin no longer drawn, retakes the
    /// column from the head when its old geometry changes.
    fn refresh_goal(&mut self, window: &Window) {
        let Some(visual) = self
            .visual
            .as_mut()
            .filter(|visual| visual.goal_x.is_some())
        else {
            return;
        };
        let leaf_of = |layout: GoalLayout| self.index.get(&layout.leaf).map(|&at| &self.leaves[at]);
        let head_changed = visual.goal_from.is_some_and(|layout| {
            leaf_of(layout).is_some_and(|leaf| GoalLayout::of(leaf) != layout)
        });
        if let Some(origin) = visual
            .source_origin
            .as_mut()
            .filter(|_| visual.goal_row.is_some())
            && let Some(leaf) = leaf_of(origin.layout)
        {
            let layout = GoalLayout::of(leaf);
            if head_changed || origin.layout != layout {
                let offset = floor_char(&leaf.text, origin.offset.min(leaf.text.len()));
                let edges = CornerEdges::at(leaf, offset, origin.edges, window);
                visual.goal_x = Some(if leaf.is_object() && origin.edges.is_none() {
                    edges.left
                } else {
                    edges.center()
                });
                visual.goal_edges = origin.edges.map(|_| edges);
                visual.goal_row = Some(source_screen_row(leaf, offset));
                origin.layout = layout;
            }
        } else if head_changed {
            visual.goal_x = None;
            visual.goal_row = None;
        }
    }

    /// Paging: the line about `distance` below (or above, if negative) the
    /// head's line on screen, by position rather than line by line, so a
    /// tall image between paragraphs counts as its height.
    fn page(
        &mut self,
        distance: Pixels,
        viewport: Bounds<Pixels>,
        window: &Window,
    ) -> Option<(usize, usize)> {
        let (at, offset) = self
            .current
            .as_ref()
            .and_then(|current| self.resolve(&current.head))?;
        let goal = self.goal_x(at, offset, window);
        let (line, _) = self.leaves[at].line_of(offset);
        let from = &self.leaves[at];
        let top = from.bounds.top() + from.line_height * line as f32;
        let down = distance > px(0.);
        let from_y = if !from.is_object() {
            top
        } else if down && from.bounds.bottom() <= viewport.bottom() {
            // The end of the image is already visible. Another half page
            // should reach the following text even at the scroll limit.
            from.bounds.bottom()
        } else {
            viewport.top().clamp(top, from.bounds.bottom())
        };
        let target = from_y + distance;
        let siblings = self.siblings(at);
        let siblings = || {
            siblings
                .iter()
                .copied()
                .filter(|&at| !self.leaves[at].pinned())
        };
        let covers_target =
            |leaf: &Leaf| target >= leaf.bounds.top() && target < leaf.bounds.bottom();
        let aside = |leaf: &Leaf| {
            f32::from(
                (leaf.bounds.left() - goal)
                    .max(goal - leaf.bounds.right())
                    .max(px(0.)),
            )
        };
        if from.is_object() && covers_target(from) {
            return Some((at, 0));
        }
        if let Some(image) = siblings()
            .filter(|&other| {
                let leaf = &self.leaves[other];
                leaf.is_object()
                    && covers_target(leaf)
                    && (leaf.ctx.cell.is_none()
                        || (leaf.bounds.left()..=leaf.bounds.right()).contains(&goal))
            })
            .min_by(|&a, &b| aside(&self.leaves[a]).total_cmp(&aside(&self.leaves[b])))
        {
            let image_distance = aside(&self.leaves[image]);
            if let Some(text) = siblings()
                .filter(|&other| {
                    let leaf = &self.leaves[other];
                    !leaf.is_object()
                        && leaf.line_count() > 0
                        && leaf.line_height > px(0.)
                        && covers_target(leaf)
                        && aside(leaf) < image_distance
                })
                .min_by(|&a, &b| aside(&self.leaves[a]).total_cmp(&aside(&self.leaves[b])))
            {
                let leaf = &self.leaves[text];
                let line =
                    (f32::from(target - leaf.bounds.top()) / f32::from(leaf.line_height)) as usize;
                return Some(self.on_line(text, line.min(leaf.line_count() - 1), goal, window));
            }
            return Some((image, 0));
        }
        let along = |y: Pixels| if down { y } else { -y };
        let mut reached: Option<Pixels> = None;
        let mut edge: Option<Pixels> = None;
        for other in siblings() {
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
        let (leaf, index, _) = siblings()
            .filter_map(|at| {
                let leaf = &self.leaves[at];
                let index =
                    (f32::from(row - leaf.bounds.top()) / f32::from(leaf.line_height)).round();
                let y = leaf.bounds.top() + leaf.line_height * index;
                (index >= 0.
                    && (index as usize) < leaf.line_count()
                    && (y - row).abs() < leaf.line_height / 2.)
                    .then(|| (at, index as usize, aside(leaf)))
            })
            .min_by(|a, b| a.2.total_cmp(&b.2))?;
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
                    let row =
                        !leaf.is_object() && (line_top - best_top).abs() < leaf.line_height / 2.;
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
            if !leaf.is_object() {
                row_slack = row_slack.max(leaf.line_height / 2.);
            }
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
    title: Option<usize>,
    cells: HashMap<TableCell, LineBands>,
    columns: HashMap<(u32, u32), LineBands>,
}

impl VerticalLayout {
    fn new(state: &State, at: usize) -> Self {
        let mut siblings = state.siblings(at);
        let title = siblings
            .first()
            .copied()
            .filter(|&at| state.leaves[at].pinned());
        if title.is_some() {
            siblings.remove(0);
        }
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
            title,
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
        if from.pinned() {
            if down && line + 1 < from.line_count() {
                return Some((at, line + 1));
            }
            if !down {
                return line.checked_sub(1).map(|line| (at, line));
            }
            // The title stays above the message in reading order even if
            // scrolling has moved the sender above it on screen.
            let first = self.siblings.bands.first()?.first;
            return self
                .siblings
                .nearest(state, at, (first, first), true, goal, |_| true);
        }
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
        find(&self.siblings).or_else(|| {
            let title = self.title.filter(|_| !down)?;
            Some((title, state.leaves[title].line_count().saturating_sub(1)))
        })
    }
}
