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
        state.visual?;
        if state.press.is_some() {
            return None;
        }
        let current = state.current.clone()?;
        let anchor = state.resolve(&current.anchor.0)?;
        let head = state.resolve(&current.head)?;
        let count = count.clamp(1, 10_000);
        let (start, last) = state.object_span(object, around, count, anchor, head)?;
        let lines = object == Object::Paragraph;
        let (start_point, last_point) =
            (state.point(start.0, start.1), state.point(last.0, last.1));
        if let Some(current) = state.current.as_mut() {
            current.anchor = (start_point.clone(), start_point);
            current.head = last_point;
            current.unit = if lines { Unit::Line } else { Unit::Char };
            current.inclusive = !lines;
        }
        if let Some(visual) = state.visual.as_mut() {
            // `ip` and `ap` select whole lines, as in Vim.
            if lines {
                visual.kind = VisualKind::Line;
            }
            visual.goal_x = None;
            visual.goal_row = None;
            visual.line_end = false;
        }
        state.head_line()
    }
}

impl State {
    /// Where the object's selection starts and its last character, from a
    /// selection with `anchor` and `head`.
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
        match object {
            Object::Word | Object::Big => {
                let big = object == Object::Big;
                // On one character, the object there; otherwise the next
                // one the way the head points.
                let from = if single {
                    head
                } else {
                    self.step(head, forward)?
                };
                let text = &self.leaves[from.0].text;
                let range = text_motion::word_object(text, from.1, big, around, count);
                let (start, last) = self.range_span(from.0, range)?;
                Some(match (single, forward) {
                    (true, _) => (start, last),
                    (false, true) => (anchor, last),
                    (false, false) => (anchor, start),
                })
            }
            Object::Sentence => {
                let from = if single {
                    head
                } else {
                    self.step(head, forward)?
                };
                let text = &self.leaves[from.0].text;
                let mut range = text_motion::sentence_at(text, from.1, around);
                for _ in 1..count {
                    if range.end >= text.len() {
                        break;
                    }
                    range.end = text_motion::sentence_at(text, range.end, around).end;
                }
                let (start, last) = self.range_span(from.0, range)?;
                Some(match (single, forward) {
                    (true, _) => (start, last),
                    (false, true) => (anchor, last),
                    (false, false) => (anchor, start),
                })
            }
            Object::Paragraph => {
                let from = if single { head } else { self.step(high, true)? };
                let start = (from.0, self.leaves[from.0].paragraph_at(from.1).start);
                // Through `count` paragraphs, the next one in the element or
                // the next element's first.
                let mut end = self.paragraph_end(from, around);
                for _ in 1..count {
                    let Some(next) = self.step_past(end) else {
                        break;
                    };
                    end = self.paragraph_end(next, around);
                }
                let last = self.last_before(end)?;
                Some((if single { start } else { low }, last))
            }
            Object::Quote(quote) => {
                let leaf = &self.leaves[head.0];
                let line = leaf.source_line(head.1);
                let range =
                    text_motion::quote_object(&leaf.text, line.clone(), head.1, quote, around)?;
                let span = self.range_span(head.0, range)?;
                // Again on the same quote: take the quotes too.
                if !single && !around && span == (low, high) {
                    let range = text_motion::quote_object(&leaf.text, line, head.1, quote, true)?;
                    return self.range_span(head.0, range);
                }
                Some(span)
            }
            Object::Bracket(open, close) => {
                self.bracket_span((open, close), around, count, (low, high), single)
            }
        }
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

    /// The first character at or after the caret `spot`, in the message.
    fn step_past(&self, (at, offset): Spot) -> Option<Spot> {
        let text = &self.leaves[at].text;
        let skipped = offset + text[offset..].len() - text[offset..].trim_start_matches('\n').len();
        if skipped < text.len() {
            Some((at, skipped))
        } else {
            self.next_leaf(at).map(|next| (next, 0))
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

    /// The caret after the paragraph at `spot`: with `around`, past the
    /// blank lines after it in its element.
    fn paragraph_end(&self, (at, offset): Spot, around: bool) -> Spot {
        let text = &self.leaves[at].text;
        let end = self.leaves[at].paragraph_at(offset).end;
        if !around {
            return (at, end);
        }
        let blanks = text[end..].len() - text[end..].trim_start_matches('\n').len();
        (at, end + blanks)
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
        loop {
            let open_at = self.enclosing_open(from, open, close)?;
            let close_at = self.matching_close(open_at, open, close)?;
            from = open_at;
            if close_at < high {
                continue;
            }
            let span = if around {
                (open_at, close_at)
            } else {
                let start = self.step(open_at, true)?;
                let last = self.last_before(close_at)?;
                if start > last {
                    // An empty pair has nothing inside.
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
