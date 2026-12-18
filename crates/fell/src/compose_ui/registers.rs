//! Vim-style compose registers. Ranges are in source characters, so a
//! folded marker or a soft wrap has no effect on what gets yanked.

use super::{Editor, Mode, Put, byte_index};

type Position = (usize, usize);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Register {
    Characterwise(String),
    Linewise(Vec<String>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Selection {
    Characters { start: Position, end: Position },
    Lines { first: usize, last: usize },
}

impl Selection {
    pub(super) fn visual(editor: &Editor) -> Option<Self> {
        let anchor = editor.anchor.filter(|_| editor.mode == Mode::Visual)?;
        let head = (editor.row, editor.col);
        let (start, end) = (anchor.min(head), anchor.max(head));
        Some(if editor.visual_line {
            Self::Lines {
                first: start.0,
                last: end.0,
            }
        } else {
            Self::Characters {
                start,
                end: advance(&editor.lines, end),
            }
        })
    }

    pub(super) fn touches_rows(self, first: usize, count: usize) -> bool {
        let (start, end) = match self {
            Self::Lines { first, last } => (first, last + 1),
            Self::Characters { start, end } => (start.0, end.0 + usize::from(end.1 > 0)),
        };
        start < first + count && first < end
    }

    pub(super) fn selected_columns(self, row: usize, len: usize) -> Option<std::ops::Range<usize>> {
        match self {
            Self::Lines { first, last } if (first..=last).contains(&row) => Some(0..len + 1),
            Self::Characters { start, end } if (start.0..=end.0).contains(&row) => {
                let first = if row == start.0 { start.1 } else { 0 };
                let last = if row == end.0 { end.1 } else { len + 1 };
                (first < last).then_some(first..last)
            }
            _ => None,
        }
    }

    pub(super) fn start(self) -> Position {
        match self {
            Self::Characters { start, .. } => start,
            Self::Lines { first, .. } => (first, 0),
        }
    }

    pub(super) fn yank(self, lines: &[String]) -> Register {
        match self {
            Self::Lines { first, last } => Register::Linewise(lines[first..=last].to_vec()),
            Self::Characters { start, end } if start.0 == end.0 => {
                let line = &lines[start.0];
                Register::Characterwise(
                    line[byte_index(line, start.1)..byte_index(line, end.1)].to_owned(),
                )
            }
            Self::Characters { start, end } => {
                let head = &lines[start.0];
                let tail = &lines[end.0];
                let mut value = head[byte_index(head, start.1)..].to_owned();
                for line in &lines[start.0 + 1..end.0] {
                    value.push('\n');
                    value.push_str(line);
                }
                value.push('\n');
                value.push_str(&tail[..byte_index(tail, end.1)]);
                Register::Characterwise(value)
            }
        }
    }

    pub(super) fn delete(self, editor: &mut Editor) {
        editor.anchor = None;
        editor.mode = Mode::Normal;
        match self {
            Self::Lines { first, last } => {
                editor.lines.drain(first..=last);
                editor.row = first;
                editor.col = 0;
                editor.clamp();
                editor.col = first_nonblank(&editor.lines[editor.row]);
            }
            Self::Characters { start, end } => {
                let head = &editor.lines[start.0];
                let tail = &editor.lines[end.0];
                let mut joined = head[..byte_index(head, start.1)].to_owned();
                joined.push_str(&tail[byte_index(tail, end.1)..]);
                editor.lines.splice(start.0..=end.0, [joined]);
                (editor.row, editor.col) = start;
                clamp_normal(editor);
            }
        }
        editor.preferred = editor.col;
    }
}

pub(super) fn first_nonblank(line: &str) -> usize {
    line.chars()
        .position(|ch| !matches!(ch, ' ' | '\t'))
        .unwrap_or(0)
}

fn advance(lines: &[String], (row, col): Position) -> Position {
    let end = lines[row].chars().count();
    if col >= end && row + 1 < lines.len() {
        (row + 1, 0)
    } else {
        (row, col.saturating_add(1).min(end))
    }
}

pub(super) fn clamp_normal(editor: &mut Editor) {
    editor.clamp();
    editor.col = editor
        .col
        .min(editor.lines[editor.row].chars().count().saturating_sub(1));
}

pub(super) fn put(
    editor: &mut Editor,
    register: &Register,
    direction: Put,
    count: usize,
    selection: Option<Selection>,
) {
    editor.anchor = None;
    editor.mode = Mode::Normal;
    if let Some(Selection::Lines { first, last }) = selection {
        let lines = match register {
            Register::Linewise(lines) => lines.clone(),
            Register::Characterwise(text) => text.split('\n').map(str::to_owned).collect(),
        };
        editor
            .lines
            .splice(first..=last, (0..count).flat_map(|_| lines.iter().cloned()));
        editor.row = first;
        editor.col = first_nonblank(&editor.lines[first]);
    } else {
        let mut insert_at = editor.col;
        if let Some(selection) = selection {
            insert_at = selection.start().1;
            selection.delete(editor);
        }
        match register {
            Register::Linewise(lines) => {
                if selection.is_some() {
                    let line = &editor.lines[editor.row];
                    let (head, tail) = line.split_at(byte_index(line, insert_at));
                    let chunks = [head.to_owned()]
                        .into_iter()
                        .chain((0..count).flat_map(|_| lines.iter().cloned()))
                        .chain([tail.to_owned()]);
                    editor
                        .lines
                        .splice(editor.row..=editor.row, chunks.collect::<Vec<_>>());
                    editor.row += 1;
                } else {
                    let row = editor.row + usize::from(direction == Put::After);
                    editor
                        .lines
                        .splice(row..row, (0..count).flat_map(|_| lines.iter().cloned()));
                    editor.row = row;
                }
                editor.col = first_nonblank(&editor.lines[editor.row]);
            }
            Register::Characterwise(text) => {
                let line_length = editor.lines[editor.row].chars().count();
                let after = selection.is_none() && direction == Put::After && line_length > 0;
                editor.col = insert_at
                    .saturating_add(usize::from(after))
                    .min(line_length);
                let start = (editor.row, editor.col);
                editor.insert_text(&text.repeat(count));
                if editor.row != start.0 {
                    (editor.row, editor.col) = start;
                } else {
                    editor.col = editor.col.saturating_sub(1);
                }
            }
        }
    }
    editor.preferred = editor.col;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Source {
    Default,
    Unnamed,
    Clipboard,
    Primary,
    BlackHole,
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Operator {
    Yank,
    Delete,
}

#[derive(Clone, Copy)]
pub(super) struct Pending {
    pub operator: Operator,
    pub source: Source,
    pub count: usize,
    pub g: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Repeat {
    pub source: Source,
    pub put: Put,
    pub count: usize,
}

#[derive(Default)]
pub(super) struct Registers {
    pub unnamed: Option<Register>,
    pub clipboard_at_write: Option<crate::platform::ClipboardCheckpoint>,
    pub clipboard: Option<(crate::platform::ClipboardCheckpoint, Register)>,
    pub primary: Option<(gpui::ClipboardItem, Register)>,
    pub pending: Option<Pending>,
    pub naming: bool,
    pub goto: bool,
    pub source: Option<Source>,
    pub last_put: Option<Repeat>,
    pub last_visual_put: Option<VisualRepeat>,
}

impl Registers {
    pub fn cancel_keys(&mut self) {
        self.pending = None;
        self.naming = false;
        self.goto = false;
        self.source = None;
    }

    pub fn record_put(&mut self, repeat: Repeat, selected: Option<Selection>) {
        self.last_put = selected.is_none().then_some(repeat);
        self.last_visual_put = selected.map(|selection| VisualRepeat::new(selection, repeat.put));
    }

    pub fn break_repeat(&mut self) {
        self.last_put = None;
        self.last_visual_put = None;
    }

    pub fn internal(&self, source: Source, cx: &gpui::App) -> Option<&Register> {
        match source {
            Source::Default => self.unnamed.as_ref().filter(|_| {
                self.clipboard_at_write
                    .as_ref()
                    .is_none_or(|checkpoint| crate::platform::clipboard_matches(checkpoint, cx))
            }),
            Source::Unnamed => self.unnamed.as_ref(),
            Source::Clipboard => self
                .clipboard
                .as_ref()
                .filter(|(checkpoint, _)| crate::platform::clipboard_matches(checkpoint, cx))
                .map(|(_, value)| value),
            Source::Primary => self
                .primary
                .as_ref()
                .filter(|(item, _)| cx.read_from_primary().as_ref() == Some(item))
                .map(|(_, value)| value),
            Source::BlackHole | Source::Unsupported => None,
        }
    }
}

pub(super) fn go_to_row(count: usize, default: usize) -> usize {
    count.checked_sub(1).unwrap_or(default)
}

pub(super) fn operator_selection(
    editor: &Editor,
    operator: Operator,
    motion: &str,
    requested_count: usize,
) -> Option<Selection> {
    let count = requested_count.max(1);
    let start = (editor.row, editor.col);
    let len = editor.lines[editor.row].chars().count();
    let last = editor.lines.len() - 1;
    let row = match motion {
        "y" if operator == Operator::Yank => Some(editor.row.saturating_add(count - 1)),
        "d" if operator == Operator::Delete => Some(editor.row.saturating_add(count - 1)),
        "j" | "down" => Some(editor.row.saturating_add(count)),
        "k" | "up" => Some(editor.row.saturating_sub(count)),
        "G" => Some(go_to_row(requested_count, last)),
        "gg" => Some(go_to_row(requested_count, 0)),
        _ => None,
    };
    if let Some(row) = row {
        let row = row.min(last);
        if row == editor.row && matches!(motion, "j" | "down" | "k" | "up") {
            return None;
        }
        return Some(Selection::Lines {
            first: editor.row.min(row),
            last: editor.row.max(row),
        });
    }
    let end = match motion {
        "h" | "left" => (editor.row, editor.col.saturating_sub(count)),
        "l" | "right" | "x" => (editor.row, editor.col.saturating_add(count).min(len)),
        "0" => (editor.row, 0),
        "^" => (editor.row, first_nonblank(&editor.lines[editor.row])),
        "$" => {
            let row = editor.row.saturating_add(count - 1).min(last);
            (row, editor.lines[row].chars().count())
        }
        "w" | "b" => {
            let forward = motion == "w";
            let mut end = start;
            for step in 1..=count {
                let next = word(&editor.lines, end, forward);
                if next == end {
                    break;
                }
                // An operator's final w stops at the previous line's end
                // when the standalone motion would cross a line break.
                if forward && step == count && next.0 > end.0 {
                    let line_len = editor.lines[end.0].chars().count();
                    end = if line_len == 0 {
                        (end.0 + 1, 0)
                    } else {
                        (end.0, line_len)
                    };
                    break;
                }
                end = next;
            }
            end
        }
        _ => return None,
    };
    let (start, mut end) = (start.min(end), start.max(end));
    let starts_in_indent = editor.lines[start.0]
        .chars()
        .take(start.1)
        .all(|ch| matches!(ch, ' ' | '\t'));
    if motion != "$" && end.0 > start.0 && end.1 == 0 {
        end.0 -= 1;
        if starts_in_indent {
            return Some(Selection::Lines {
                first: start.0,
                last: end.0,
            });
        }
        end.1 = editor.lines[end.0].chars().count();
    }
    if operator == Operator::Delete && end.0 > start.0 && starts_in_indent {
        let tail = &editor.lines[end.0];
        if tail[byte_index(tail, end.1)..]
            .chars()
            .all(|ch| matches!(ch, ' ' | '\t'))
        {
            return Some(Selection::Lines {
                first: start.0,
                last: end.0,
            });
        }
    }
    (start != end).then_some(Selection::Characters { start, end })
}

/// Vim's small-word motions use runs of keyword characters or punctuation.
/// Empty lines are stops of their own.
pub(super) fn word(lines: &[String], (row, col): Position, forward: bool) -> Position {
    fn class(ch: char) -> u8 {
        if ch.is_whitespace() {
            0
        } else if ch.is_alphanumeric() || ch == '_' {
            1
        } else {
            2
        }
    }
    let line: Vec<_> = lines[row].chars().map(class).collect();
    if forward {
        let mut next = col.min(line.len());
        if let Some(&at) = line.get(next)
            && at > 0
        {
            while line.get(next) == Some(&at) {
                next += 1;
            }
        }
        while line.get(next) == Some(&0) {
            next += 1;
        }
        if next < line.len() {
            return (row, next);
        }
        for (row, line) in lines.iter().enumerate().skip(row + 1) {
            let col = first_nonblank(line);
            if col != 0
                || line.is_empty()
                || line.chars().next().is_some_and(|ch| !ch.is_whitespace())
            {
                return (row, col);
            }
        }
        (row, line.len())
    } else {
        let mut current = row;
        let mut next = col.min(line.len());
        let mut line = line;
        loop {
            if let Some(last) = line[..next].iter().rposition(|class| *class != 0) {
                let at = line[last];
                let start = line[..last]
                    .iter()
                    .rposition(|class| *class != at)
                    .map_or(0, |col| col + 1);
                return (current, start);
            }
            if current == 0 {
                return (0, 0);
            }
            current -= 1;
            line = lines[current].chars().map(class).collect();
            next = line.len();
            if next == 0 {
                return (current, 0);
            }
        }
    }
}

/// Vim 9.1's dot after a visual put repeats the deletion of its visual
/// range. With visual P it keeps the unnamed register, just like the put.
#[derive(Clone, Copy)]
pub(super) struct VisualRepeat {
    pub keep: bool,
    rows: usize,
    last_col: usize,
    linewise: bool,
}

impl VisualRepeat {
    fn new(selection: Selection, put: Put) -> Self {
        let (rows, last_col, linewise) = match selection {
            Selection::Lines { first, last } => (last - first, 0, true),
            Selection::Characters { start, end } if start.0 == end.0 => (0, end.1 - start.1, false),
            Selection::Characters { start, end } => (end.0 - start.0, end.1, false),
        };
        Self {
            keep: put == Put::Before,
            rows,
            last_col,
            linewise,
        }
    }

    pub fn selection(self, editor: &Editor) -> Selection {
        let last = editor.lines.len() - 1;
        let row = editor.row.saturating_add(self.rows).min(last);
        let start = (editor.row, editor.col);
        if self.linewise {
            Selection::Lines {
                first: editor.row,
                last: row,
            }
        } else {
            let len = editor.lines[row].chars().count();
            let col = if self.rows == 0 {
                editor.col.saturating_add(self.last_col)
            } else if row - editor.row < self.rows {
                len
            } else {
                self.last_col
            };
            let end = if col > len && row < last {
                (row + 1, 0)
            } else {
                (row, col.min(len))
            };
            Selection::Characters { start, end }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_counted_linewise_put_lands_on_the_first_nonblank_character() {
        let mut editor = Editor::from_body("  aaaa\n  bbbb\n  cccc\n");
        editor.col = 3;
        let selection = operator_selection(&editor, Operator::Yank, "y", 1).unwrap();
        let register = selection.yank(&editor.lines);
        editor.row = 1;

        put(&mut editor, &register, Put::After, 2, None);

        assert_eq!(editor.text(), "  aaaa\n  bbbb\n  aaaa\n  aaaa\n  cccc\n");
        assert_eq!((editor.row, editor.col), (2, 2));
    }

    #[test]
    fn a_multi_line_characterwise_put_lands_on_its_first_inserted_character() {
        let mut editor = Editor::from_body("abcd\n  efgh\nijkl\n");
        editor.anchor = Some((0, 1));
        editor.mode = Mode::Visual;
        editor.row = 1;
        editor.col = 1;
        let selected = Selection::visual(&editor).unwrap();
        let register = selected.yank(&editor.lines);
        assert_eq!(register, Register::Characterwise("bcd\n  ".into()));

        put(&mut editor, &register, Put::After, 1, None);

        assert_eq!(editor.text(), "abcd\n  bcd\n  efgh\nijkl\n");
        assert_eq!((editor.row, editor.col), (1, 2));
    }

    #[test]
    fn visual_linewise_delete_keeps_one_empty_line_and_a_linewise_register() {
        let mut editor = Editor::from_body("whole draft\n");
        let selected = Selection::Lines { first: 0, last: 0 };
        let register = selected.yank(&editor.lines);
        selected.delete(&mut editor);
        assert_eq!(editor.lines, [""]);
        assert_eq!(register, Register::Linewise(vec!["whole draft".into()]));
        put(&mut editor, &register, Put::After, 1, None);
        assert_eq!(editor.lines, ["", "whole draft"]);
    }

    #[test]
    fn word_operators_respect_line_ends_and_keep_yanks_characterwise() {
        let mut editor = Editor::from_body("foo bar\n  - item\n");
        editor.col = 4;
        let selection = operator_selection(&editor, Operator::Delete, "w", 0).unwrap();
        assert_eq!(
            selection.yank(&editor.lines),
            Register::Characterwise("bar".into())
        );
        selection.delete(&mut editor);
        assert_eq!(editor.lines, ["foo ", "  - item"]);

        let mut editor = Editor::from_body("abcd\n  efgh\n  ijkl\n");
        let yank = operator_selection(&editor, Operator::Yank, "w", 2).unwrap();
        assert_eq!(
            yank.yank(&editor.lines),
            Register::Characterwise("abcd\n  efgh".into())
        );
        let delete = operator_selection(&editor, Operator::Delete, "w", 2).unwrap();
        assert_eq!(delete, Selection::Lines { first: 0, last: 1 });
        let delete_to_row = operator_selection(&editor, Operator::Delete, "G", 2).unwrap();
        assert_eq!(delete_to_row, delete);
        editor.row = 1;
        editor.col = 2;
        assert_eq!(word(&editor.lines, (1, 2), false), (0, 0));
    }

    #[test]
    fn delete_only_becomes_linewise_when_it_covers_the_last_line() {
        let editor = Editor::from_body("foo bar\nbaz\n");
        let delete = operator_selection(&editor, Operator::Delete, "w", 2).unwrap();
        assert_eq!(
            delete.yank(&editor.lines),
            Register::Characterwise("foo bar".into())
        );

        let editor = Editor::from_body("abcd\n  efgh\n   \nx\n");
        for motion in ["w", "$"] {
            let delete = operator_selection(&editor, Operator::Delete, motion, 2).unwrap();
            assert_eq!(delete, Selection::Lines { first: 0, last: 1 });
        }
    }

    #[test]
    fn a_counted_word_motion_keeps_an_empty_line_in_its_range() {
        let editor = Editor::from_body("foo\n\nbar\n");
        for operator in [Operator::Delete, Operator::Yank] {
            let range = operator_selection(&editor, operator, "w", 2).unwrap();
            assert_eq!(range, Selection::Lines { first: 0, last: 1 });
        }

        let mut editor = Editor::from_body("x foo\n\nbar\n");
        editor.col = 2;
        let range = operator_selection(&editor, Operator::Delete, "w", 2).unwrap();
        assert_eq!(
            range.yank(&editor.lines),
            Register::Characterwise("foo\n".into())
        );
        range.delete(&mut editor);
        assert_eq!(editor.lines, ["x ", "bar"]);
    }

    #[test]
    fn a_backward_motion_to_column_zero_does_not_take_the_line_break() {
        let mut editor = Editor::from_body("foo bar\n   \nabcd\n");
        editor.row = 2;
        for operator in [Operator::Delete, Operator::Yank] {
            let selected = operator_selection(&editor, operator, "b", 0).unwrap();
            assert_eq!(
                selected.yank(&editor.lines),
                Register::Characterwise("bar\n   ".into())
            );
        }

        let mut editor = Editor::from_body("  foo\nbar\n");
        editor.row = 1;
        let selected = operator_selection(&editor, Operator::Delete, "b", 0).unwrap();
        assert_eq!(selected, Selection::Lines { first: 0, last: 0 });
    }

    #[test]
    fn a_visual_put_repeat_on_a_shorter_row_includes_its_line_break() {
        let mut editor = Editor::from_body("abcd\nd\nefgh\n");
        let repeat = VisualRepeat::new(
            Selection::Characters {
                start: (0, 1),
                end: (0, 3),
            },
            Put::After,
        );
        editor.row = 1;

        assert_eq!(
            repeat.selection(&editor).yank(&editor.lines),
            Register::Characterwise("d\n".into())
        );
    }

    #[test]
    fn visual_end_of_line_includes_the_break_and_dot_reuses_the_shape() {
        let mut editor = Editor::from_body("abc\ndef\nghi\n");
        editor.anchor = Some((0, 1));
        editor.mode = Mode::Visual;
        editor.col = 3;
        let selected = Selection::visual(&editor).unwrap();
        assert_eq!(
            selected.yank(&editor.lines),
            Register::Characterwise("bc\n".into())
        );
        let repeat = VisualRepeat::new(selected, Put::After);
        selected.delete(&mut editor);
        assert_eq!(editor.lines, ["adef", "ghi"]);
        assert_eq!(
            repeat.selection(&editor).yank(&editor.lines),
            Register::Characterwise("def\n".into())
        );
    }
}
