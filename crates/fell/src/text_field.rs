//! Editing helpers shared by Fell's text fields.

use std::ops::Range;

/// `Ctrl-w`, as readline and Vim's insert mode have it: delete the word
/// before `caret`, with the blanks between it and the caret. A blank is
/// any Unicode white space, so a no-break space or an ideographic space
/// ends a word as an ASCII one does. Returns the new caret.
pub(crate) fn delete_word_before(text: &mut String, caret: usize) -> usize {
    let before = text[..caret].trim_end();
    let start = before
        .char_indices()
        .rev()
        .find(|(_, ch)| ch.is_whitespace())
        .map_or(0, |(at, ch)| at + ch.len_utf8());
    text.replace_range(start..caret, "");
    start
}

pub(crate) fn from_utf16(text: &str, range: Range<usize>) -> Range<usize> {
    let offset = |target: usize| {
        let mut units = 0;
        for (index, ch) in text.char_indices() {
            if units >= target {
                return index;
            }
            units += ch.len_utf16();
        }
        text.len()
    };
    let start = offset(range.start);
    start..offset(range.end).max(start)
}

pub(crate) fn to_utf16(text: &str, range: Range<usize>) -> Range<usize> {
    text[..range.start].encode_utf16().count()..text[..range.end].encode_utf16().count()
}

#[cfg(test)]
mod tests {
    use super::delete_word_before;

    fn delete(text: &str, caret: usize) -> (String, usize) {
        let mut text = text.to_owned();
        let caret = delete_word_before(&mut text, caret);
        (text, caret)
    }

    #[test]
    fn deletes_the_word_and_the_blanks_after_it() {
        assert_eq!(delete("from:rose  hello", 16), ("from:rose  ".into(), 11));
        assert_eq!(delete("from:rose  ", 11), ("".into(), 0));
        assert_eq!(delete("one", 3), ("".into(), 0));
        assert_eq!(delete("", 0), ("".into(), 0));
        // Mid-text, the part after the caret stays.
        assert_eq!(delete("one two three", 7), ("one  three".into(), 4));
    }

    #[test]
    fn unicode_blanks_end_a_word_and_offsets_stay_on_char_boundaries() {
        // No-break space.
        assert_eq!(delete("move\u{a0}to", 8), ("move\u{a0}".into(), 6));
        assert_eq!(delete("move\u{a0}", 6), ("".into(), 0));
        // Ideographic space between CJK words.
        let text = "受信\u{3000}箱";
        assert_eq!(delete(text, text.len()), ("受信\u{3000}".into(), 9));
        assert_eq!(delete("受信\u{3000}", 9), ("".into(), 0));
        // Emoji, including a ZWJ sequence, are part of the word.
        let text = "tag 👩‍💻work";
        assert_eq!(delete(text, text.len()), ("tag ".into(), 4));
        assert_eq!(delete("🎉 🎉", "🎉 🎉".len()), ("🎉 ".into(), 5));
    }
}
