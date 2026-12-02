//! The panel's prompt: a small multi-line editor with Vim's insert and
//! normal modes, matching the compose body's set. No GPUI.

use std::ops::Range;

use crate::text_field::{delete_word_before, from_utf16};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Insert,
    Normal,
}

/// What a normal-mode key did beyond editing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    Handled,
    /// `k` on the first line: the cursor leaves for the transcript.
    Up,
    /// Not a prompt key.
    Ignored,
}

#[derive(Clone, Debug, Default)]
pub struct Prompt {
    text: String,
    /// Byte offset of the caret, always on a char boundary.
    caret: usize,
    composition: Option<Composition>,
    pub mode: Mode,
    /// The column `j`/`k` keep, in chars.
    preferred: Option<usize>,
    count: usize,
    pending_operator: Option<char>,
    register: String,
    undo: Vec<(String, usize)>,
    /// The first line shown when the prompt holds more lines than it has
    /// room for; it follows the caret, as a Vim window scrolls.
    top: std::cell::Cell<usize>,
}

#[derive(Clone, Debug)]
struct Composition {
    /// The IME's uncommitted text, measured in bytes.
    range: Range<usize>,
    before: (String, usize),
}

impl Prompt {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn caret(&self) -> usize {
        self.caret
    }

    pub fn marked(&self) -> Option<Range<usize>> {
        self.composition
            .as_ref()
            .map(|composition| composition.range.clone())
    }

    pub fn unmark(&mut self) {
        if let Some(composition) = self.composition.take() {
            self.remember_composition_edit(composition.before);
        }
    }

    pub fn cancel_composition(&mut self) {
        if let Some(composition) = self.composition.take() {
            (self.text, self.caret) = composition.before;
            self.preferred = None;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn lines(&self) -> usize {
        self.text.split('\n').count()
    }

    /// The lines to draw in a prompt `max` lines tall: the window keeps
    /// still while the caret moves inside it and scrolls only as far as it
    /// takes to keep the caret's line in view.
    pub fn visible_lines(&self, max: usize) -> std::ops::Range<usize> {
        let max = max.max(1);
        let total = self.lines();
        let caret_line = self.text[..self.caret].matches('\n').count();
        let mut top = self.top.get().min(total.saturating_sub(max));
        if caret_line < top {
            top = caret_line;
        } else if caret_line >= top + max {
            top = caret_line + 1 - max;
        }
        self.top.set(top);
        top..(top + max).min(total)
    }

    /// The text without the prompt keeping it, for sending.
    pub fn take(&mut self) -> String {
        self.snapshot();
        self.caret = 0;
        self.preferred = None;
        std::mem::take(&mut self.text)
    }

    /// Put queued text back to edit.
    pub fn restore(&mut self, text: &str) {
        self.snapshot();
        self.text = text.to_owned();
        self.caret = self.text.len();
    }

    pub fn set_caret(&mut self, caret: usize) {
        self.caret = self.text.floor_char_boundary(caret.min(self.text.len()));
        self.preferred = None;
    }

    pub fn insert_mode(&mut self) {
        self.mode = Mode::Insert;
        self.pending_operator = None;
        self.count = 0;
    }

    /// `Esc` or `Ctrl-c` in insert mode: normal mode, caret one left, as Vim.
    pub fn normal_mode(&mut self) {
        self.cancel_composition();
        if self.mode == Mode::Insert && self.caret > self.line_start() {
            self.caret = self.prev_char(self.caret);
        }
        self.mode = Mode::Normal;
        self.pending_operator = None;
        self.count = 0;
    }

    /// Typed text, or a paste.
    pub fn insert(&mut self, text: &str) {
        if !text.is_empty() {
            self.replace_input(None, text);
        }
    }

    fn input_range(&self, range: Option<Range<usize>>) -> Range<usize> {
        range
            .map(|range| from_utf16(&self.text, range))
            .or_else(|| self.marked())
            .unwrap_or(self.caret..self.caret)
    }

    fn replace_text(&mut self, range: Range<usize>, text: &str) -> Range<usize> {
        let inserted = range.start..range.start + text.len();
        self.text.replace_range(range, text);
        self.caret = inserted.end;
        self.preferred = None;
        inserted
    }

    pub fn replace_input(&mut self, range: Option<Range<usize>>, text: &str) {
        let range = self.input_range(range);
        if text.is_empty()
            && self
                .composition
                .as_ref()
                .is_some_and(|composition| composition.range == range)
        {
            self.cancel_composition();
            return;
        }
        let composition = self.composition.take();
        if composition.is_none() && (!range.is_empty() || !text.is_empty()) {
            self.snapshot();
        }
        self.replace_text(range, text);
        if let Some(composition) = composition {
            self.remember_composition_edit(composition.before);
        }
    }

    pub fn mark_input(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
    ) {
        if text.is_empty() {
            self.replace_input(range, text);
            return;
        }
        let range = self.input_range(range);
        let before = self
            .composition
            .take()
            .map(|composition| composition.before)
            .unwrap_or_else(|| (self.text.clone(), self.caret));
        let inserted = self.replace_text(range, text);
        if let Some(selection) = selection {
            self.caret = inserted.start + from_utf16(text, selection).end;
        }
        self.composition = Some(Composition {
            range: inserted,
            before,
        });
    }

    pub fn newline(&mut self) {
        self.insert("\n");
    }

    pub fn backspace(&mut self) -> bool {
        if self.caret == 0 {
            return false;
        }
        self.snapshot();
        let start = self.prev_char(self.caret);
        self.text.replace_range(start..self.caret, "");
        self.caret = start;
        true
    }

    /// `Ctrl-w`: the word before the caret.
    pub fn delete_word(&mut self) {
        if self.caret == 0 {
            return;
        }
        self.snapshot();
        self.caret = delete_word_before(&mut self.text, self.caret);
    }

    /// `Ctrl-u`: to the start of the line.
    pub fn delete_to_line_start(&mut self) {
        let start = self.line_start();
        if start == self.caret {
            return;
        }
        self.snapshot();
        self.text.replace_range(start..self.caret, "");
        self.caret = start;
    }

    pub fn left(&mut self) {
        if self.caret > self.line_start() {
            self.caret = self.prev_char(self.caret);
        }
        self.preferred = None;
    }

    pub fn right(&mut self) {
        let end = self.line_end_after(self.caret);
        if self.caret < end {
            self.caret = self.next_char(self.caret);
        }
        self.preferred = None;
    }

    /// Up or down a line. False at the first or last line.
    pub fn vertical(&mut self, down: bool) -> bool {
        let row = self.row();
        let rows = self.lines();
        if (!down && row == 0) || (down && row + 1 >= rows) {
            return false;
        }
        let column = *self.preferred.get_or_insert(self.column());
        let target = if down { row + 1 } else { row - 1 };
        let start = self.row_start(target);
        let end = self.line_end_after(start);
        let mut caret = start;
        for _ in 0..column {
            if caret >= end {
                break;
            }
            caret = self.next_char(caret);
        }
        self.caret = caret;
        true
    }

    /// A key in normal mode, as its text (`"w"`, `"$"`, `"left"`).
    pub fn normal_key(&mut self, key: &str) -> Edit {
        if (key != "0" || self.count > 0)
            && key.len() == 1
            && let Some(digit) = key.chars().next().and_then(|ch| ch.to_digit(10))
        {
            self.count = self.count.saturating_mul(10).saturating_add(digit as usize);
            return Edit::Handled;
        }
        let count = std::mem::take(&mut self.count).max(1);
        if let Some(operator) = self.pending_operator.take() {
            return self.operate(operator, key, count);
        }
        match key {
            "i" => self.insert_mode(),
            "a" => {
                self.right_insert();
                self.insert_mode();
            }
            "I" => {
                self.caret = self.first_non_blank();
                self.insert_mode();
            }
            "A" => {
                self.caret = self.line_end_after(self.caret);
                self.insert_mode();
            }
            "o" | "O" => {
                self.snapshot();
                let at = if key == "o" {
                    self.line_end_after(self.caret)
                } else {
                    self.line_start()
                };
                self.text.insert(at, '\n');
                self.caret = if key == "o" { at + 1 } else { at };
                self.insert_mode();
            }
            "h" | "left" => (0..count).for_each(|_| self.left()),
            "l" | "right" => (0..count).for_each(|_| self.normal_right()),
            "j" | "down" => {
                for _ in 0..count {
                    if !self.vertical(true) {
                        break;
                    }
                }
            }
            "k" | "up" => {
                if self.row() == 0 {
                    return Edit::Up;
                }
                for _ in 0..count {
                    if !self.vertical(false) {
                        break;
                    }
                }
            }
            "0" => self.caret = self.line_start(),
            "^" => self.caret = self.first_non_blank(),
            "$" => self.caret = self.last_char_of_line(),
            "w" => (0..count).for_each(|_| self.caret = self.word_forward(self.caret)),
            "b" => (0..count).for_each(|_| self.caret = self.word_back(self.caret)),
            "e" => (0..count).for_each(|_| self.caret = self.word_end(self.caret)),
            "x" => {
                let end = (0..count).fold(self.caret, |at, _| {
                    if at < self.line_end_after(self.caret) {
                        self.next_char(at)
                    } else {
                        at
                    }
                });
                self.cut(self.caret, end);
                self.clamp_normal();
            }
            "D" | "C" => {
                let end = self.line_end_after(self.caret);
                self.cut(self.caret, end);
                if key == "C" {
                    self.insert_mode();
                } else {
                    self.clamp_normal();
                }
            }
            "d" | "c" | "y" => {
                self.count = if count > 1 { count } else { 0 };
                self.pending_operator = key.chars().next();
            }
            "p" | "P" => self.put(key == "p"),
            "u" => self.undo_once(),
            "G" => self.caret = self.row_start(self.lines() - 1),
            _ => return Edit::Ignored,
        }
        if !matches!(key, "j" | "k" | "down" | "up") {
            self.preferred = None;
        }
        Edit::Handled
    }

    fn operate(&mut self, operator: char, key: &str, count: usize) -> Edit {
        let (start, end, linewise) = match key {
            k if k.len() == 1 && k.starts_with(operator) => {
                // `dd`, `cc`, `yy`: whole lines.
                let start = self.line_start();
                let mut end = self.caret;
                for _ in 0..count {
                    end = self.line_end_after(end);
                    if end < self.text.len() {
                        end += 1;
                    }
                }
                (start, end, true)
            }
            "w" => (
                self.caret,
                (0..count).fold(self.caret, |at, _| self.word_forward(at)),
                false,
            ),
            "e" => (
                self.caret,
                (0..count).fold(self.caret, |at, _| self.next_char(self.word_end(at))),
                false,
            ),
            "b" => (
                (0..count).fold(self.caret, |at, _| self.word_back(at)),
                self.caret,
                false,
            ),
            "$" => (self.caret, self.line_end_after(self.caret), false),
            "0" => (self.line_start(), self.caret, false),
            _ => return Edit::Ignored,
        };
        let end = end.min(self.text.len());
        match operator {
            'y' => self.register = self.text[start..end].to_owned(),
            'c' if linewise => {
                // `cc` keeps the line and empties it.
                let end = if end > start && self.text[..end].ends_with('\n') {
                    end - 1
                } else {
                    end
                };
                self.cut(start, end);
                self.insert_mode();
            }
            'c' => {
                self.cut(start, end);
                self.insert_mode();
            }
            _ => {
                if linewise && end == self.text.len() && start > 0 {
                    // The last line takes the newline before it.
                    self.cut(start - 1, end);
                    self.caret = self.line_start();
                } else {
                    self.cut(start, end);
                }
                self.clamp_normal();
            }
        }
        Edit::Handled
    }

    fn cut(&mut self, start: usize, end: usize) {
        if start >= end {
            return;
        }
        self.snapshot();
        self.register = self.text[start..end].to_owned();
        self.text.replace_range(start..end, "");
        self.caret = start;
    }

    fn put(&mut self, after: bool) {
        if self.register.is_empty() {
            return;
        }
        self.snapshot();
        let text = self.register.clone();
        let at = if text.ends_with('\n') {
            if after {
                let end = self.line_end_after(self.caret);
                if end == self.text.len() {
                    self.text.push('\n');
                    let at = self.text.len();
                    self.text.push_str(text.trim_end_matches('\n'));
                    self.caret = at;
                    return;
                }
                end + 1
            } else {
                self.line_start()
            }
        } else if after && self.caret < self.text.len() {
            self.next_char(self.caret)
        } else {
            self.caret
        };
        self.text.insert_str(at, &text);
        self.caret = at;
    }

    fn undo_once(&mut self) {
        if let Some((text, caret)) = self.undo.pop() {
            self.text = text;
            self.caret = self.text.floor_char_boundary(caret.min(self.text.len()));
            self.clamp_normal();
        }
    }

    fn snapshot(&mut self) {
        if self.undo.last().is_none_or(|(text, _)| *text != self.text) {
            self.push_undo((self.text.clone(), self.caret));
        }
    }

    fn remember_composition_edit(&mut self, before: (String, usize)) {
        if self.text != before.0 && self.undo.last().is_none_or(|(text, _)| *text != before.0) {
            self.push_undo(before);
        }
    }

    fn push_undo(&mut self, state: (String, usize)) {
        self.undo.push(state);
        if self.undo.len() > 200 {
            self.undo.remove(0);
        }
    }

    fn right_insert(&mut self) {
        if self.caret < self.line_end_after(self.caret) {
            self.caret = self.next_char(self.caret);
        }
    }

    fn normal_right(&mut self) {
        let last = self.last_char_of_line();
        if self.caret < last {
            self.caret = self.next_char(self.caret);
        }
    }

    /// Normal mode rests on a character, not past the end of the line.
    fn clamp_normal(&mut self) {
        self.caret = self.caret.min(self.text.len());
        let last = self.last_char_of_line();
        if self.caret > last {
            self.caret = last;
        }
    }

    fn row(&self) -> usize {
        self.text[..self.caret].matches('\n').count()
    }

    fn column(&self) -> usize {
        self.text[self.line_start()..self.caret].chars().count()
    }

    fn row_start(&self, row: usize) -> usize {
        if row == 0 {
            return 0;
        }
        self.text
            .match_indices('\n')
            .nth(row - 1)
            .map_or(self.text.len(), |(at, _)| at + 1)
    }

    fn line_start(&self) -> usize {
        self.text[..self.caret].rfind('\n').map_or(0, |at| at + 1)
    }

    fn line_end_after(&self, at: usize) -> usize {
        self.text[at..]
            .find('\n')
            .map_or(self.text.len(), |end| at + end)
    }

    fn last_char_of_line(&self) -> usize {
        let start = self.line_start();
        let end = self.line_end_after(self.caret);
        if end > start {
            self.prev_char(end)
        } else {
            start
        }
    }

    fn first_non_blank(&self) -> usize {
        let start = self.line_start();
        let end = self.line_end_after(start);
        self.text[start..end]
            .char_indices()
            .find(|(_, ch)| !ch.is_whitespace())
            .map_or(end, |(at, _)| start + at)
    }

    fn prev_char(&self, at: usize) -> usize {
        self.text[..at]
            .char_indices()
            .last()
            .map_or(0, |(at, _)| at)
    }

    fn next_char(&self, at: usize) -> usize {
        self.text[at..]
            .chars()
            .next()
            .map_or(self.text.len(), |ch| at + ch.len_utf8())
    }

    fn word_forward(&self, at: usize) -> usize {
        let mut chars = self.text[at..].char_indices().peekable();
        let start = chars.peek().map(|(_, ch)| class(*ch));
        let mut offset = self.text.len() - at;
        let mut left_word = false;
        for (index, ch) in chars {
            let current = class(ch);
            if Some(current) != start || left_word {
                if current != Class::Blank {
                    offset = index;
                    break;
                }
                left_word = true;
            }
        }
        at + offset
    }

    fn word_back(&self, at: usize) -> usize {
        let before: Vec<(usize, char)> = self.text[..at].char_indices().collect();
        let mut index = before.len();
        while index > 0 && class(before[index - 1].1) == Class::Blank {
            index -= 1;
        }
        if index == 0 {
            return 0;
        }
        let word = class(before[index - 1].1);
        while index > 0 && class(before[index - 1].1) == word {
            index -= 1;
        }
        before.get(index).map_or(0, |(at, _)| *at)
    }

    fn word_end(&self, at: usize) -> usize {
        let chars: Vec<(usize, char)> = self.text[at..]
            .char_indices()
            .map(|(index, ch)| (at + index, ch))
            .collect();
        let mut index = 1.min(chars.len());
        while index < chars.len() && class(chars[index].1) == Class::Blank {
            index += 1;
        }
        let Some(&(_, first)) = chars.get(index) else {
            return self.prev_char(self.text.len()).max(at);
        };
        let word = class(first);
        while index + 1 < chars.len() && class(chars[index + 1].1) == word {
            index += 1;
        }
        chars[index].0
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Blank,
    Word,
    Punct,
}

fn class(ch: char) -> Class {
    if ch.is_whitespace() {
        Class::Blank
    } else if ch.is_alphanumeric() || ch == '_' {
        Class::Word
    } else {
        Class::Punct
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(text: &str) -> Prompt {
        let mut prompt = Prompt::default();
        prompt.insert(text);
        prompt
    }

    #[test]
    fn a_long_prompt_keeps_the_caret_line_in_view() {
        let mut prompt = typed("1\n2\n3\n4\n5\n6\n7\n8");
        // At the end: the last five lines.
        assert_eq!(prompt.visible_lines(5), 3..8);
        // Up within the window: it keeps still.
        prompt.vertical(false);
        prompt.vertical(false);
        assert_eq!(prompt.visible_lines(5), 3..8);
        // Up past its top: it scrolls just enough.
        for _ in 0..3 {
            prompt.vertical(false);
        }
        assert_eq!(prompt.visible_lines(5), 2..7);
        // To the first line, then back down: shown each time.
        while prompt.vertical(false) {}
        assert_eq!(prompt.visible_lines(5), 0..5);
        while prompt.vertical(true) {}
        assert_eq!(prompt.visible_lines(5), 3..8);
        // Short prompts show every line.
        assert_eq!(typed("one\ntwo").visible_lines(5), 0..2);
    }

    fn keys(prompt: &mut Prompt, keys: &[&str]) {
        for key in keys {
            prompt.normal_key(key);
        }
    }

    #[test]
    fn escape_steps_back_onto_the_last_character() {
        let mut prompt = typed("archive these");
        prompt.normal_mode();
        assert_eq!(prompt.caret(), "archive these".len() - 1);
    }

    #[test]
    fn words_and_line_motions() {
        let mut prompt = typed("archive the Q3 thread");
        prompt.normal_mode();
        keys(&mut prompt, &["0", "w"]);
        assert_eq!(prompt.caret(), 8);
        keys(&mut prompt, &["2", "w"]);
        assert_eq!(prompt.caret(), 15);
        keys(&mut prompt, &["b"]);
        assert_eq!(prompt.caret(), 12);
        keys(&mut prompt, &["e"]);
        assert_eq!(prompt.caret(), 13);
        keys(&mut prompt, &["$"]);
        assert_eq!(prompt.caret(), 20);
    }

    #[test]
    fn operators_cut_and_put() {
        let mut prompt = typed("one two three");
        prompt.normal_mode();
        keys(&mut prompt, &["0", "d", "w"]);
        assert_eq!(prompt.text(), "two three");
        keys(&mut prompt, &["$", "p"]);
        assert_eq!(prompt.text(), "two threeone ");
        keys(&mut prompt, &["u", "u"]);
        assert_eq!(prompt.text(), "one two three");
        keys(&mut prompt, &["0", "c", "w"]);
        assert_eq!(prompt.mode, Mode::Insert);
        prompt.insert("1 ");
        assert_eq!(prompt.text(), "1 two three");
    }

    #[test]
    fn dd_on_lines() {
        let mut prompt = typed("first\nsecond\nthird");
        prompt.normal_mode();
        keys(&mut prompt, &["k", "d", "d"]);
        assert_eq!(prompt.text(), "first\nthird");
        keys(&mut prompt, &["G", "d", "d"]);
        assert_eq!(prompt.text(), "first");
    }

    #[test]
    fn k_on_the_first_line_leaves_for_the_transcript() {
        let mut prompt = typed("a\nb");
        prompt.normal_mode();
        assert_eq!(prompt.normal_key("k"), Edit::Handled);
        assert_eq!(prompt.normal_key("k"), Edit::Up);
    }

    #[test]
    fn insert_editing_keys() {
        let mut prompt = typed("draft a reply");
        prompt.delete_word();
        assert_eq!(prompt.text(), "draft a ");
        prompt.delete_to_line_start();
        assert_eq!(prompt.text(), "");
        prompt.insert("é");
        assert!(prompt.backspace());
        assert!(prompt.is_empty());
    }

    #[test]
    fn vertical_moves_keep_the_column() {
        let mut prompt = typed("abcdef\nab\nabcdef");
        prompt.set_caret(5);
        assert!(prompt.vertical(true));
        assert_eq!(prompt.caret(), 9);
        assert!(prompt.vertical(true));
        assert_eq!(prompt.caret(), 15);
        assert!(!prompt.vertical(true));
    }
}
