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
            state.visual_request = Some(group.to_owned().into());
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
        if !matches!(motion, Move::Down | Move::Up)
            && let Some(visual) = state.visual.as_mut()
        {
            visual.goal_x = None;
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
        let (at, offset) = state
            .current
            .as_ref()
            .and_then(|current| state.resolve(&current.head))?;
        let leaf = &state.leaves[at];
        let line = leaf.line_of(offset).0;
        Some(Bounds {
            origin: point(
                leaf.bounds.left(),
                leaf.bounds.top() + leaf.line_height * line as f32,
            ),
            size: size(leaf.bounds.size.width, leaf.line_height),
        })
    }
}

impl State {
    pub(super) fn start_visual(&mut self, group: &str, viewport: Bounds<Pixels>) -> bool {
        // A selection there already, from the mouse: keep it and move it,
        // with the head on its last character as a keyboard cursor sits.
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
            });
            return true;
        }
        let in_view = |leaf: &Leaf| {
            leaf.group
                .as_ref()
                .is_some_and(|known| known.as_ref() == group)
                && leaf.bounds.bottom() > viewport.top()
                && leaf.bounds.top() < viewport.bottom()
        };
        let Some(at) = self.leaves.iter().position(in_view) else {
            return false;
        };
        let leaf = &self.leaves[at];
        let first_visible = (f32::from(viewport.top() - leaf.bounds.top())
            / f32::from(leaf.line_height).max(1.))
        .ceil()
        .max(0.) as usize;
        let line = first_visible.min(leaf.line_count().saturating_sub(1));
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
        });
        true
    }

    /// The leaves of `at`'s message, in order.
    fn siblings(&self, at: usize) -> Vec<usize> {
        let group = &self.leaves[at].group;
        (0..self.leaves.len())
            .filter(|&other| &self.leaves[other].group == group)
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
                    let after = offset + gap + 2;
                    let start =
                        after + text[after..].len() - text[after..].trim_start_matches('\n').len();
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
                if start < offset {
                    (at, start)
                } else if start >= 2 {
                    (at, paragraph_at(&text, start - 2).start)
                } else {
                    self.prev_leaf(at).map_or((at, 0), |prev| {
                        let text = &self.leaves[prev].text;
                        (prev, paragraph_at(text, text.len()).start)
                    })
                }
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
        let (line, range) = self.leaves[at].line_of(offset);
        let count = self.leaves[at].line_count();
        let goal = match self.visual.and_then(|visual| visual.goal_x) {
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
        };
        let (target, target_line) = if down {
            if line + 1 < count {
                (at, line + 1)
            } else {
                (self.next_leaf(at)?, 0)
            }
        } else if line > 0 {
            (at, line - 1)
        } else {
            let prev = self.prev_leaf(at)?;
            (prev, self.leaves[prev].line_count().saturating_sub(1))
        };
        let leaf = &self.leaves[target];
        let y = leaf.bounds.top() + leaf.line_height * (target_line as f32 + 0.5);
        Some((target, leaf.hit(point(goal, y), window).under))
    }
}
