//! Editing helpers shared by Fell's text fields.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

/// Delete the preceding Vim word and the Unicode blanks before the caret.
/// A word is a run of keyword characters or a run of punctuation and symbols.
pub(crate) fn delete_word_before(text: &mut String, caret: usize) -> usize {
    let keyword = |ch: char| ch.is_alphanumeric() || ch == '_';
    let before = text[..caret].trim_end();
    let mut graphemes = before.grapheme_indices(true).rev();
    let start = graphemes.next().map_or(0, |(last, grapheme)| {
        let class = keyword(grapheme.chars().next().unwrap());
        graphemes
            .take_while(|(_, grapheme)| {
                let ch = grapheme.chars().next().unwrap();
                !ch.is_whitespace() && keyword(ch) == class
            })
            .last()
            .map_or(last, |(at, _)| at)
    });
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
        assert_eq!(delete("from:rose  ", 11), ("from:".into(), 5));
        assert_eq!(delete("one", 3), ("".into(), 0));
        assert_eq!(delete("", 0), ("".into(), 0));
        // Mid-text, the part after the caret stays.
        assert_eq!(delete("one two three", 7), ("one  three".into(), 4));
    }

    #[test]
    fn search_operators_and_paths_stop_at_word_classes() {
        assert_eq!(delete("from:alice", 10), ("from:".into(), 5));
        assert_eq!(delete("Archive/2024", 12), ("Archive/".into(), 8));
        assert_eq!(delete("foo::/  ", 8), ("foo".into(), 3));
        assert_eq!(delete("one foo_bar", 11), ("one ".into(), 4));
        assert_eq!(delete("in:Archive/2024", 10), ("in:/2024".into(), 3));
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
        // Emoji, including a ZWJ sequence, stay whole in their own run.
        let text = "tag 👩‍💻work";
        assert_eq!(delete(text, text.len()), ("tag 👩‍💻".into(), "tag 👩‍💻".len()));
        assert_eq!(delete(text, "tag 👩‍💻".len()), ("tag work".into(), 4));
        assert_eq!(delete("🎉 🎉", "🎉 🎉".len()), ("🎉 ".into(), 5));
    }
}
