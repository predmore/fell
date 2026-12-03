//! Text objects in visual mode, after `i` (inner) or `a` (around): words
//! and WORDs, sentences, paragraphs, quotes and brackets. On a selection of
//! one character the object around the head replaces it. On a longer one,
//! words, sentences and paragraphs extend it from the head, and quotes and
//! brackets grow it to the pair around it, as in Vim.

use super::super::text_motion;
use super::*;

/// What `i` or `a` selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Object {
    Word,
    Big,
    Sentence,
    Paragraph,
    Quote(char),
    Bracket(char, char),
}

impl Object {
    /// The object a key names after `i` or `a`, as Vim names them.
    pub(crate) fn from_key(key: char) -> Option<Self> {
        Some(match key {
            'w' => Self::Word,
            'W' => Self::Big,
            's' => Self::Sentence,
            'p' => Self::Paragraph,
            '"' | '\'' | '`' => Self::Quote(key),
            '(' | ')' | 'b' => Self::Bracket('(', ')'),
            '[' | ']' => Self::Bracket('[', ']'),
            '{' | '}' | 'B' => Self::Bracket('{', '}'),
            '<' | '>' => Self::Bracket('<', '>'),
            _ => return None,
        })
    }
}

/// A leaf and a byte offset in it.
type Spot = (usize, usize);

impl ReaderSelection {
    /// `i` or `a`, then an object, `count` times. Returns the head's line,
    /// or nothing when there is no such object here (the selection stays).
    pub(crate) fn visual_object(
        &self,
        object: Object,
        around: bool,
        count: usize,
    ) -> Option<Bounds<Pixels>> {
        let mut state = self.0.borrow_mut();
        let block = state.visual?.kind == VisualKind::Block;
        if state.press.is_some() {
            return None;
        }
        let current = state.current.clone()?;
        let anchor = state.resolve(&current.anchor.0)?;
        let head = state.resolve(&current.head)?;
        let spans_source_lines = block
            && matches!(object, Object::Quote(_) | Object::Paragraph)
            && (anchor.0 != head.0
                || state.leaves[head.0].source_line(anchor.1)
                    != state.leaves[head.0].source_line(head.1));
        // Vim leaves a block spanning source lines alone for quote objects.
        if block && spans_source_lines && matches!(object, Object::Quote(_)) {
            return state.head_line();
        }
        let keep_block = block
            && match object {
                Object::Word | Object::Big | Object::Quote(_) => true,
                Object::Sentence => anchor != head,
                Object::Paragraph => spans_source_lines,
                Object::Bracket(_, _) => false,
            };
        let (kind, unit) = if keep_block {
            (VisualKind::Block, Unit::Block)
        } else if object == Object::Paragraph {
            (VisualKind::Line, Unit::Line)
        } else {
            (VisualKind::Char, Unit::Char)
        };
        let count = count.clamp(1, 10_000);
        let (start, mut last) = state.object_span(object, around, count, anchor, head)?;
        if keep_block && object == Object::Paragraph {
            last.1 = state.leaves[last.0].source_line(last.1).start;
        }
        let block_edges = [
            (keep_block && start == anchor)
                .then_some(current.block_edges[0])
                .flatten(),
            (keep_block && last == head)
                .then_some(current.block_edges[1])
                .flatten(),
        ];
        let (start_point, last_point) =
            (state.point(start.0, start.1), state.point(last.0, last.1));
        if let Some(current) = state.current.as_mut() {
            current.anchor = (start_point.clone(), start_point);
            current.head = last_point;
            current.unit = unit;
            current.inclusive = unit != Unit::Line;
            current.block_to_end = false;
            current.block_edges = block_edges;
        }
        if let Some(visual) = state.visual.as_mut() {
            visual.kind = kind;
            visual.goal_x = None;
            visual.goal_row = None;
            visual.line_end = false;
        }
        state.head_line()
    }
}

impl State {
    /// Where the object's selection starts and its last character, from a
    /// selection with `anchor` and `head`, in the order the selection runs.
    fn object_span(
        &self,
        object: Object,
        around: bool,
        count: usize,
        anchor: Spot,
        head: Spot,
    ) -> Option<(Spot, Spot)> {
        let single = anchor == head;
        let (low, high) = (anchor.min(head), anchor.max(head));
        let forward = head >= anchor;
        // On one character, the object there; otherwise the next one the
        // way the head points, added to the selection.
        let extend = |(start, last): (Spot, Spot)| {
            Some(match (single, forward) {
                (true, _) => (start, last),
                (false, true) => (anchor, last),
                (false, false) => (anchor, start),
            })
        };
        match object {
            Object::Word | Object::Big | Object::Sentence => {
                let from = if single {
                    head
                } else {
                    self.step(head, forward)?
                };
                let text = &self.leaves[from.0].text;
                let runs = match object {
                    Object::Sentence => text_motion::sentence_runs(text),
                    _ => text_motion::word_runs(text, object == Object::Big),
                };
                let range = text_motion::run_object(&runs, from.1, around, count, forward)?;
                extend(self.range_span(from.0, range)?)
            }
            Object::Paragraph => {
                let from = if single {
                    head
                } else {
                    self.next_line(head, forward)?
                };
                extend(self.paragraph_span(from, around, count, forward)?)
            }
            Object::Quote(quote) => {
                let leaf = &self.leaves[head.0];
                let line = leaf.source_line(head.1);
                // Counted: the quotes too, even around nothing.
                let bare = !around && count > 1;
                let range = text_motion::quote_object(
                    &leaf.text,
                    line.clone(),
                    head.1,
                    quote,
                    (around, bare),
                )?;
                let mut span = self.range_span(head.0, range)?;
                // Again on the same quotes: the quotes too.
                if !around && !bare && !single && span == (low, high) {
                    let range =
                        text_motion::quote_object(&leaf.text, line, head.1, quote, (false, true))?;
                    span = self.range_span(head.0, range)?;
                }
                Some(self.keep_anchor(span, single, (low, high), forward))
            }
            Object::Bracket(open, close) => {
                // A pair's span replaces the selection, as in Vim.
                let span = self.bracket_span((open, close), around, count, (low, high), single)?;
                Some(if forward { span } else { (span.1, span.0) })
            }
        }
    }

    /// A pair's span on a longer selection: the selection stays inside it
    /// (a quote outside it keeps its anchor, as in Vim), and the head keeps
    /// its end.
    fn keep_anchor(
        &self,
        (start, last): (Spot, Spot),
        single: bool,
        (low, high): (Spot, Spot),
        forward: bool,
    ) -> (Spot, Spot) {
        let (start, last) = if single {
            (start, last)
        } else {
            (start.min(low), last.max(high))
        };
        if forward {
            (start, last)
        } else {
            (last, start)
        }
    }

    /// The start of the source line after (or the end of the one before)
    /// the one `spot` is on, in the message.
    fn next_line(&self, (at, offset): Spot, forward: bool) -> Option<Spot> {
        let leaf = &self.leaves[at];
        let line = leaf.source_line(offset);
        if forward {
            if line.end < source_end(&leaf.text) {
                Some((at, line.end + 1))
            } else {
                self.next_leaf(at).map(|next| (next, 0))
            }
        } else if line.start > 0 {
            Some((at, line.start - 1))
        } else {
            self.prev_leaf(at)
                .map(|prev| (prev, self.leaves[prev].text.len()))
        }
    }

    /// `ip` and `ap`, `count` times from `spot`, forward or backward, on
    /// through the message's elements: each element's end bounds its last
    /// paragraph.
    fn paragraph_span(
        &self,
        (mut at, offset): Spot,
        around: bool,
        count: usize,
        forward: bool,
    ) -> Option<(Spot, Spot)> {
        let mut runs = text_motion::paragraph_runs(&self.leaves[at].text);
        // Nothing here (past an element's last line, or an element with no
        // text): the next element's, past any others with none (#595).
        let first = match text_motion::run_object(&runs, offset, around, 1, forward) {
            Some(first) => first,
            None => loop {
                at = if forward {
                    self.next_leaf(at)?
                } else {
                    self.prev_leaf(at)?
                };
                runs = text_motion::paragraph_runs(&self.leaves[at].text);
                let edge = if forward {
                    0
                } else {
                    self.leaves[at].text.len()
                };
                if let Some(first) = text_motion::run_object(&runs, edge, around, 1, forward) {
                    break first;
                }
            },
        };
        let (mut start, mut end) = ((at, first.start), (at, first.end));
        // Where the walk is: the run at the far end.
        let mut index = runs
            .iter()
            .position(|run| {
                if forward {
                    run.range.end == first.end
                } else {
                    run.range.start == first.start
                }
            })
            .unwrap_or(0);
        // The next run, in this element or the next one.
        let step = |at: &mut usize, runs: &mut Vec<text_motion::Run>, index: &mut usize| {
            let next = if forward {
                Some(*index + 1)
            } else {
                index.checked_sub(1)
            };
            if let Some(next) = next.filter(|&next| next < runs.len()) {
                *index = next;
                return true;
            }
            // On to the next element with a paragraph, past empty ones.
            let mut leaf = *at;
            loop {
                let Some(next) = (if forward {
                    self.next_leaf(leaf)
                } else {
                    self.prev_leaf(leaf)
                }) else {
                    return false;
                };
                leaf = next;
                let next_runs = text_motion::paragraph_runs(&self.leaves[leaf].text);
                if let Some(last) = next_runs.len().checked_sub(1) {
                    *at = leaf;
                    *index = if forward { 0 } else { last };
                    *runs = next_runs;
                    return true;
                }
            }
        };
        for _ in 1..count.max(1) {
            if !step(&mut at, &mut runs, &mut index) {
                break;
            }
            let mut range = runs[index].range.clone();
            // `ap` takes a paragraph and its blank lines, or blank lines
            // and the paragraph after them, the way the count goes.
            if around {
                let partner = if forward {
                    Some(index + 1)
                } else {
                    index.checked_sub(1)
                };
                if let Some(other) = partner
                    .filter(|&other| other < runs.len() && runs[other].blank != runs[index].blank)
                {
                    let other_range = runs[other].range.clone();
                    index = other;
                    range = range.start.min(other_range.start)..range.end.max(other_range.end);
                }
            }
            if forward {
                end = (at, range.end);
            } else {
                start = (at, range.start);
            }
        }
        Some((start, self.last_before(end)?))
    }

    /// `range` of leaf `at` as a start and a last character.
    fn range_span(&self, at: usize, range: Range<usize>) -> Option<(Spot, Spot)> {
        if range.is_empty() {
            return None;
        }
        let text = &self.leaves[at].text;
        Some(((at, range.start), (at, prev_grapheme(text, range.end))))
    }

    /// The character after (or before) `spot` in the message.
    fn step(&self, (at, offset): Spot, forward: bool) -> Option<Spot> {
        let text = &self.leaves[at].text;
        if forward {
            let next = next_grapheme(text, offset);
            if next < text.len() {
                Some((at, next))
            } else {
                self.next_leaf(at).map(|next| (next, 0))
            }
        } else if offset > 0 {
            Some((at, prev_grapheme(text, offset)))
        } else {
            self.prev_leaf(at)
                .map(|prev| (prev, last_char(&self.leaves[prev].text)))
        }
    }

    /// The last character before the caret `spot`, in the message.
    fn last_before(&self, (at, offset): Spot) -> Option<Spot> {
        if offset > 0 {
            Some((at, prev_grapheme(&self.leaves[at].text, offset)))
        } else {
            self.step((at, 0), false)
        }
    }

    /// `i(` and the other brackets: the `count`th pair out that holds
    /// `low..=high`, inside or with its brackets, across the message's
    /// elements. A pair the selection already is grows to the next.
    fn bracket_span(
        &self,
        (open, close): (char, char),
        around: bool,
        count: usize,
        (low, high): (Spot, Spot),
        single: bool,
    ) -> Option<(Spot, Spot)> {
        // On an opening bracket, its own pair.
        let on_open = single && self.leaves[low.0].text[low.1..].starts_with(open);
        let mut from = if on_open {
            (low.0, low.1 + open.len_utf8())
        } else {
            low
        };
        let mut levels = 0;
        // Each pass moves out by a pair; text has fewer pairs than bytes.
        let mut known: Option<Spot> = None;
        let mut looked_ahead = false;
        loop {
            let open_at = match self.enclosing_open(from, open, close) {
                Some(open_at) => open_at,
                // In no pair: the first one after the head on its line, as
                // Vim 9.1 does (`vi(` before `(a)` takes `a`).
                None if known.is_none() && !looked_ahead => {
                    looked_ahead = true;
                    let leaf = &self.leaves[high.0];
                    let line = leaf.source_line(high.1);
                    let start = high.1.min(line.end);
                    let found = leaf.text[start..line.end].find(open)?;
                    from = (high.0, start + found + open.len_utf8());
                    continue;
                }
                None => return None,
            };
            // Out from a pair already matched, its close is the first
            // unmatched one after the last: no rescanning inside.
            let close_at = match known {
                Some(inner) => self.unmatched_close(self.step(inner, true)?, open, close)?,
                None => self.matching_close(open_at, open, close)?,
            };
            known = Some(close_at);
            from = open_at;
            if close_at < high {
                continue;
            }
            let span = if around {
                (open_at, close_at)
            } else {
                let start = self.step(open_at, true)?;
                let last = self.last_before(close_at)?;
                // An empty pair has nothing inside: no object, as in Vim,
                // unless a count asks for a pair further out.
                if start > last {
                    levels += 1;
                    if levels >= count {
                        return None;
                    }
                    continue;
                }
                (start, last)
            };
            if !single && span == (low, high) {
                continue;
            }
            levels += 1;
            if levels == count {
                return Some(span);
            }
        }
    }

    /// The unmatched `open` before `spot`, through earlier elements.
    fn enclosing_open(&self, (at, offset): Spot, open: char, close: char) -> Option<Spot> {
        let mut depth = 0usize;
        let mut leaf = Some(at);
        let mut end = offset;
        while let Some(index) = leaf {
            let text = &self.leaves[index].text;
            for (position, ch) in text[..floor_char(text, end)].char_indices().rev() {
                if ch == close {
                    depth += 1;
                } else if ch == open {
                    if depth == 0 {
                        return Some((index, position));
                    }
                    depth -= 1;
                }
            }
            leaf = self.prev_leaf(index);
            end = leaf.map_or(0, |previous| self.leaves[previous].text.len());
        }
        None
    }

    /// The first `close` at or after `spot` that no `open` after it takes,
    /// through later elements.
    fn unmatched_close(&self, (at, offset): Spot, open: char, close: char) -> Option<Spot> {
        let mut depth = 0usize;
        let mut leaf = Some(at);
        let mut start = offset;
        while let Some(index) = leaf {
            let text = &self.leaves[index].text;
            for (position, ch) in text[start..].char_indices() {
                if ch == open {
                    depth += 1;
                } else if ch == close {
                    if depth == 0 {
                        return Some((index, start + position));
                    }
                    depth -= 1;
                }
            }
            leaf = self.next_leaf(index);
            start = 0;
        }
        None
    }

    /// The `close` matching the `open` at `spot`, through later elements.
    fn matching_close(&self, (at, offset): Spot, open: char, close: char) -> Option<Spot> {
        let mut depth = 0usize;
        let mut leaf = Some(at);
        let mut start = offset;
        while let Some(index) = leaf {
            let text = &self.leaves[index].text;
            for (position, ch) in text[start..].char_indices() {
                if ch == open {
                    depth += 1;
                } else if ch == close {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Some((index, start + position));
                    }
                }
            }
            leaf = self.next_leaf(index);
            start = 0;
        }
        None
    }
}
