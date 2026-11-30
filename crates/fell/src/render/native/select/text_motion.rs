//! Vim's units of text, over one text element: words and WORDs, sentences,
//! the character `f` and `t` find, and the bracket `%` matches. Offsets are
//! bytes on grapheme boundaries, so no motion splits a grapheme.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use super::super::SOFT_HYPHEN;

/// What a character is for word motions, as Vim classes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Class {
    Blank,
    /// Punctuation and symbols: a run of them is a word.
    Punct,
    /// Letters, digits and `_`.
    Word,
    /// A run of emoji is a word.
    Emoji,
    /// A Chinese or Japanese character is a word on its own: that text has
    /// no spaces, and Vim's whole-run words would take a sentence at once.
    Single,
}

/// The class of `grapheme`. For WORDs (`big`), everything but blanks is one
/// class.
pub(super) fn class_of(grapheme: &str, big: bool) -> Class {
    let ch = grapheme.chars().next().unwrap_or(' ');
    if ch.is_whitespace() {
        Class::Blank
    } else if big {
        Class::Word
    } else if is_ideograph(ch) {
        Class::Single
    } else if is_emoji(ch) {
        Class::Emoji
    } else if ch.is_alphanumeric() || ch == '_' || ch == SOFT_HYPHEN {
        Class::Word
    } else {
        Class::Punct
    }
}

fn is_ideograph(ch: char) -> bool {
    matches!(ch as u32,
        0x3040..=0x30FF // Hiragana and Katakana
        | 0x31F0..=0x31FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xF900..=0xFAFF
        | 0x20000..=0x3FFFF)
}

fn is_emoji(ch: char) -> bool {
    matches!(ch as u32, 0x2600..=0x27BF | 0x2B00..=0x2BFF | 0x1F000..=0x1FAFF)
}

/// Whether two neighbouring graphemes are in one word.
fn joined(a: Class, b: Class) -> bool {
    a == b && a != Class::Single && a != Class::Blank
}

/// Word starts (`w`, `b`) or the starts of words' last graphemes (`e`,
/// `ge`), in order. With `blank_lines`, a blank line is a stop too, as in
/// Vim for `w`, `b` and `ge` (not `e`).
pub(super) fn word_stops(
    text: &str,
    ends: bool,
    big: bool,
    blank_lines: bool,
) -> impl Iterator<Item = usize> + '_ {
    let mut graphemes = text.grapheme_indices(true).peekable();
    let mut previous: Option<&str> = None;
    std::iter::from_fn(move || {
        loop {
            let (at, grapheme) = graphemes.next()?;
            let class = class_of(grapheme, big);
            let before = previous.replace(grapheme);
            if blank_lines && grapheme == "\n" && before.is_none_or(|before| before == "\n") {
                return Some(at);
            }
            if ends {
                let next = graphemes.peek().map(|(_, next)| class_of(next, big));
                if class != Class::Blank && !next.is_some_and(|next| joined(class, next)) {
                    return Some(at);
                }
                continue;
            }
            if class != Class::Blank
                && !before.is_some_and(|before| joined(class_of(before, big), class))
            {
                return Some(at);
            }
        }
    })
}

/// The word (or WORD) at `offset` for `iw`, or its run of blanks, as a
/// range of whole graphemes.
pub(super) fn word_run(text: &str, offset: usize, big: bool) -> Range<usize> {
    let class_at = |at: usize| {
        text[at..]
            .graphemes(true)
            .next()
            .map(|grapheme| class_of(grapheme, big))
    };
    let Some(class) = class_at(offset) else {
        return offset..offset;
    };
    let same = |grapheme: &str| {
        let other = class_of(grapheme, big);
        if class == Class::Blank {
            other == Class::Blank && grapheme != "\n"
        } else {
            joined(class, other)
        }
    };
    if text[offset..].starts_with('\n') {
        return offset..offset;
    }
    let mut start = offset;
    if class != Class::Single {
        for (at, grapheme) in text[..offset].grapheme_indices(true).rev() {
            if !same(grapheme) {
                break;
            }
            start = at;
        }
    }
    let mut end = offset;
    for (index, (at, grapheme)) in text[offset..].grapheme_indices(true).enumerate() {
        if index > 0 && (class == Class::Single || !same(grapheme)) {
            break;
        }
        end = offset + at + grapheme.len();
    }
    start..end
}

/// `iw`/`aw` (or `iW`/`aW`) from `offset`: `count` words or runs of blanks
/// each for `iw`; for `aw`, each word with the blanks after it, or the
/// blanks before the first when none follow, as Vim takes them. Stays on
/// the source line.
pub(super) fn word_object(
    text: &str,
    offset: usize,
    big: bool,
    around: bool,
    count: usize,
) -> Range<usize> {
    let first = word_run(text, offset, big);
    if first.is_empty() {
        return first;
    }
    let blank = |range: &Range<usize>| text[range.clone()].trim().is_empty();
    let next = |end: usize| (end < text.len()).then(|| word_run(text, end, big));
    let mut range = first.clone();
    let mut trailing = false;
    for step in 0..count.max(1) {
        if step > 0 {
            match next(range.end) {
                Some(run) if !run.is_empty() => range.end = run.end,
                _ => break,
            }
        }
        if !around {
            continue;
        }
        // A word takes the blanks after it; blanks take the word after.
        let current = word_run(text, prev_grapheme_start(text, range.end), big);
        match next(range.end) {
            Some(run) if !run.is_empty() && blank(&run) != blank(&current) => {
                trailing = blank(&run);
                range.end = run.end;
            }
            _ => trailing = blank(&current),
        }
    }
    if around && !trailing && !blank(&first) && first.start > 0 {
        let before = word_run(text, prev_grapheme_start(text, first.start), big);
        if !before.is_empty() && blank(&before) {
            range.start = before.start;
        }
    }
    range
}

fn prev_grapheme_start(text: &str, offset: usize) -> usize {
    text[..offset]
        .grapheme_indices(true)
        .next_back()
        .map_or(0, |(at, _)| at)
}

/// Characters that may close a sentence after its `.`, `!` or `?`.
const CLOSERS: &[char] = &[')', ']', '"', '\'', '’', '”', '»'];

/// Where sentences start, in order: the first character that is not blank
/// after a `.`, `!` or `?` (and any closing quotes or brackets) that a
/// blank follows, the text's first character, and the first of a run of
/// blank lines, which bound paragraphs, as in Vim.
pub(super) fn sentence_starts(text: &str) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut seeking = true;
    let mut chars = text.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        if ch == '\n' && (at == 0 || text[..at].ends_with('\n')) {
            // One stop for a run of blank lines: none when the line
            // before this one is blank too.
            let blank_before = at > 0 && (at == 1 || text[..at - 1].ends_with('\n'));
            if !blank_before {
                starts.push(at);
            }
            seeking = true;
            continue;
        }
        if seeking {
            if ch.is_whitespace() {
                continue;
            }
            starts.push(at);
            seeking = false;
        }
        if matches!(ch, '.' | '!' | '?') {
            while chars.next_if(|(_, next)| CLOSERS.contains(next)).is_some() {}
            if chars
                .peek()
                .is_none_or(|(_, next)| matches!(next, ' ' | '\t' | '\n'))
            {
                seeking = true;
            }
        }
    }
    starts
}

/// The sentence at `offset` for `is` and `as`: from its start to the start
/// of the next sentence, with or without the blanks before it.
pub(super) fn sentence_at(text: &str, offset: usize, around: bool) -> Range<usize> {
    let starts = sentence_starts(text);
    let index = starts.partition_point(|&start| start <= offset);
    let start = index.checked_sub(1).map_or(0, |index| starts[index]);
    let next = starts.get(index).copied().unwrap_or(text.len());
    let body = text[start..next].trim_end().len();
    if around {
        start..next.max(start + body)
    } else {
        start..start + body
    }
}

/// The quotes `i"` and friends match: the straight quote and, for `"` and
/// `'`, the curly pair mail often uses.
fn quote_pairs(quote: char) -> &'static [(char, char)] {
    match quote {
        '"' => &[('"', '"'), ('“', '”')],
        '\'' => &[('\'', '\''), ('‘', '’')],
        '`' => &[('`', '`')],
        _ => &[],
    }
}

/// `i"`, `a"` and the other quotes on `line`: the pair around `offset`, or
/// the first pair after it, as Vim finds it. Straight quotes pair up from
/// the line's start. Inside is the text between; around adds the quotes and
/// the blanks after them (or before, when none follow).
pub(super) fn quote_object(
    text: &str,
    line: Range<usize>,
    offset: usize,
    quote: char,
    around: bool,
) -> Option<Range<usize>> {
    let source = &text[line.clone()];
    let mut pairs = Vec::new();
    for &(open, close) in quote_pairs(quote) {
        let mut start = None;
        for (at, ch) in source.char_indices() {
            let at = line.start + at;
            match start {
                None if ch == open => start = Some(at),
                Some(from) if ch == close => {
                    pairs.push((from, at));
                    start = None;
                }
                _ => {}
            }
        }
    }
    // The innermost pair around the offset, or else the first after it.
    let around_offset = pairs
        .iter()
        .copied()
        .filter(|&(from, to)| from <= offset && offset <= to)
        .max_by_key(|&(from, _)| from);
    let best = around_offset.or_else(|| {
        pairs
            .iter()
            .copied()
            .filter(|&(from, _)| from > offset)
            .min_by_key(|&(from, _)| from)
    });
    let (open, close) = best?;
    let close_end = close + text[close..].chars().next()?.len_utf8();
    let open_end = open + text[open..].chars().next()?.len_utf8();
    if !around {
        return Some(open_end..close);
    }
    let after = text[close_end..line.end].len() - text[close_end..line.end].trim_start().len();
    if after > 0 {
        return Some(open..close_end + after);
    }
    let before = text[line.start..open].len() - text[line.start..open].trim_end().len();
    Some(open - before..close_end)
}

/// `f`, `F`, `t` and `T` on `line`: the `count`th grapheme starting with
/// `target` after (or before) `offset`; for `t` and `T`, the grapheme next
/// to it on the near side. A repeat of `t` (`;`) looks past a match right
/// beside the head, as Vim does.
pub(super) fn find_in_line(
    text: &str,
    line: Range<usize>,
    offset: usize,
    (target, forward, till): (char, bool, bool),
    count: usize,
    repeat: bool,
) -> Option<usize> {
    let is_target = |grapheme: &str| grapheme.starts_with(target);
    let count = count.max(1);
    if forward {
        let mut graphemes = text[offset..line.end].grapheme_indices(true).skip(1);
        let mut previous = offset;
        if till && repeat && count == 1 {
            // Past a match right beside the head.
            let mut ahead = graphemes.clone();
            if let Some((at, grapheme)) = ahead.next()
                && is_target(grapheme)
            {
                graphemes = ahead;
                previous = offset + at;
            }
        }
        let mut seen = 0;
        for (at, grapheme) in graphemes {
            let at = offset + at;
            if is_target(grapheme) {
                seen += 1;
                if seen == count {
                    return Some(if till { previous } else { at });
                }
            }
            previous = at;
        }
        None
    } else {
        let mut graphemes = text[line.start..offset]
            .grapheme_indices(true)
            .rev()
            .peekable();
        let mut after = offset;
        if till
            && repeat
            && count == 1
            && let Some(&(at, grapheme)) = graphemes.peek()
            && is_target(grapheme)
        {
            graphemes.next();
            after = line.start + at;
        }
        let mut seen = 0;
        for (at, grapheme) in graphemes {
            let at = line.start + at;
            if is_target(grapheme) {
                seen += 1;
                if seen == count {
                    return Some(if till { after } else { at });
                }
            }
            after = at;
        }
        None
    }
}

/// The pairs `%` matches.
const PAIRS: [(char, char); 3] = [('(', ')'), ('[', ']'), ('{', '}')];

/// A bracket `%` starts from, and the way its match lies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Bracket {
    open: char,
    close: char,
    pub forward: bool,
}

/// The first bracket at or after `offset` on `line`, as `%` takes it.
pub(super) fn first_bracket(
    text: &str,
    line: Range<usize>,
    offset: usize,
) -> Option<(usize, Bracket)> {
    let end = line.end.max(offset).min(text.len());
    text[offset..end].char_indices().find_map(|(at, ch)| {
        PAIRS.iter().find_map(|&(open, close)| {
            (ch == open || ch == close).then_some((
                offset + at,
                Bracket {
                    open,
                    close,
                    forward: ch == open,
                },
            ))
        })
    })
}

/// Scan `text` from `from` for the bracket that brings `depth` back to 0:
/// forward from it, or backward from it (taking the starting bracket
/// itself when `depth` is still 0). `depth` carries across elements.
pub(super) fn scan_bracket(
    text: &str,
    from: usize,
    bracket: Bracket,
    depth: &mut usize,
) -> Option<usize> {
    let (deeper, shallower) = if bracket.forward {
        (bracket.open, bracket.close)
    } else {
        (bracket.close, bracket.open)
    };
    // Backward, the starting bracket itself counts the first time.
    let end = if *depth == 0 {
        (from + 1).min(text.len())
    } else {
        from
    };
    let mut step = |index: usize, ch: char| {
        if ch == deeper {
            *depth += 1;
        } else if ch == shallower && *depth > 0 {
            *depth -= 1;
            if *depth == 0 {
                return Some(index);
            }
        }
        None
    };
    if bracket.forward {
        text[from..]
            .char_indices()
            .find_map(|(index, ch)| step(from + index, ch))
    } else {
        text[..end]
            .char_indices()
            .rev()
            .find_map(|(index, ch)| step(index, ch))
    }
}

/// `%` within one text: the bracket matching the first one at or after
/// `offset` on `line`.
#[cfg(test)]
pub(super) fn match_bracket(text: &str, line: Range<usize>, offset: usize) -> Option<usize> {
    let (start, bracket) = first_bracket(text, line, offset)?;
    scan_bracket(text, start, bracket, &mut 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stops(text: &str, ends: bool, big: bool) -> Vec<&str> {
        word_stops(text, ends, big, !ends)
            .map(|at| text[at..].graphemes(true).next().unwrap_or(""))
            .collect()
    }

    #[test]
    fn words_split_at_punctuation_and_words_do_not() {
        let text = "Don't stop... e.g. foo_bar(3)";
        let starts: Vec<usize> = word_stops(text, false, false, true).collect();
        let words: Vec<&str> = starts
            .iter()
            .map(|&at| &text[at..at + text[at..].len().min(1)])
            .collect();
        assert_eq!(
            words,
            [
                "D", "'", "t", "s", ".", "e", ".", "g", ".", "f", "(", "3", ")"
            ]
        );
        assert_eq!(
            starts[4],
            text.find("...").unwrap(),
            "a run of dots is one word"
        );
        let big: Vec<usize> = word_stops(text, false, true, true).collect();
        assert_eq!(big, [0, 6, 14, 19]);
        let ends: Vec<usize> = word_stops(text, true, true, false).collect();
        assert_eq!(ends, [4, 12, 17, text.len() - 1]);
    }

    #[test]
    fn graphemes_stay_whole_and_emoji_and_ideographs_have_their_own_words() {
        let text = "café 👍🏽👍🏽 🇳🇿! 港口 to\u{ad}morrow";
        assert_eq!(
            stops(text, false, false),
            ["c", "👍🏽", "🇳🇿", "!", "港", "口", "t"]
        );
        assert_eq!(
            stops(text, true, false),
            ["é", "👍🏽", "🇳🇿", "!", "港", "口", "w"]
        );
    }

    #[test]
    fn word_objects_take_words_blanks_and_whole_graphemes() {
        let text = "café 👍🏽👍🏽 🇳🇿! 港口 end";
        assert_eq!(&text[word_run(text, 2, false)], "café");
        assert_eq!(&text[word_run(text, text.find('口').unwrap(), false)], "口");
        let flag = text.find('🇳').unwrap();
        assert_eq!(&text[word_run(text, flag, false)], "🇳🇿");
        assert_eq!(&text[word_run(text, flag, true)], "🇳🇿!");
        assert_eq!(&text[word_run(text, text.find(' ').unwrap(), false)], " ");
        let object =
            |offset, big, around, count| &text[word_object(text, offset, big, around, count)];
        assert_eq!(object(1, false, false, 1), "café");
        assert_eq!(object(1, false, true, 1), "café ");
        // `3iw`: word, blank, word.
        assert_eq!(object(1, false, false, 3), "café 👍🏽👍🏽");
        assert_eq!(object(1, false, true, 2), "café 👍🏽👍🏽 ");
        // On blanks, `aw` takes the blanks and the word after.
        assert_eq!(object(text.find(' ').unwrap(), false, true, 1), " 👍🏽👍🏽");
        // The last word has no blanks after: `aw` takes those before.
        let end = text.find("end").unwrap();
        assert_eq!(object(end, false, true, 1), " end");
        assert_eq!(object(flag, true, true, 1), "🇳🇿! ");
        // A word object stays on its line.
        assert_eq!(
            &"one\ntwo"[word_object("one\ntwo", 0, false, false, 3)],
            "one"
        );
    }

    #[test]
    fn sentence_and_quote_objects() {
        let text = "Hi there. Is it 3.5 now?\" she said.  Yes!";
        let is = text.find("Is").unwrap();
        assert_eq!(&text[sentence_at(text, is + 3, false)], "Is it 3.5 now?\"");
        assert_eq!(&text[sentence_at(text, is + 3, true)], "Is it 3.5 now?\" ");
        let yes = text.find("Yes").unwrap();
        assert_eq!(&text[sentence_at(text, yes, false)], "Yes!");
        let line = "say \"hi there\" and “curly one” or 'it's'";
        let whole = 0..line.len();
        let quote = |offset, quote, around| {
            quote_object(line, whole.clone(), offset, quote, around).map(|range| &line[range])
        };
        let hi = line.find("hi").unwrap();
        assert_eq!(quote(hi, '"', false), Some("hi there"));
        assert_eq!(quote(hi, '"', true), Some("\"hi there\" "));
        // Before any quote: the first pair after the head.
        assert_eq!(quote(0, '"', false), Some("hi there"));
        let curly = line.find("curly").unwrap();
        assert_eq!(quote(curly, '"', false), Some("curly one"));
        assert_eq!(quote(curly, '"', true), Some("“curly one” "));
        // Straight quotes pair from the line's start, as in Vim.
        let it = line.find("it's").unwrap();
        assert_eq!(quote(it, '\'', false), Some("it"));
        assert_eq!(quote(0, '`', false), None);
    }

    #[test]
    fn a_blank_line_is_a_word_for_w_and_b_but_not_e() {
        let text = "one\n\ntwo";
        let stops = |ends, blank| word_stops(text, ends, false, blank).collect::<Vec<_>>();
        assert_eq!(stops(false, true), [0, 4, 5]);
        assert_eq!(stops(true, false), [2, 7]);
        // `ge` stops on the blank line.
        assert_eq!(stops(true, true), [2, 4, 7]);
        assert_eq!(
            word_stops("\nx", false, false, true).collect::<Vec<_>>(),
            [0, 1]
        );
        // A run of blank lines is one sentence stop.
        assert_eq!(sentence_starts("one\n\n\ntwo"), [0, 4, 6]);
        // A message that starts with blank lines: one stop for them.
        assert_eq!(sentence_starts("\n\nHello"), [0, 2]);
    }

    #[test]
    fn sentences_end_at_marks_that_blanks_follow() {
        let text = "Hi there. Is it 3.5 now?\" she said.  Yes!\n\nNext one";
        let starts: Vec<&str> = sentence_starts(text)
            .into_iter()
            .map(|at| &text[at..at + 1])
            .collect();
        assert_eq!(starts, ["H", "I", "s", "Y", "\n", "N"]);
    }

    #[test]
    fn find_and_till_count_and_repeat_within_the_line() {
        let text = "a,b,c,d\nx,y";
        let line = 0..7;
        let find = |offset, spec, count, repeat| {
            find_in_line(text, line.clone(), offset, spec, count, repeat)
        };
        assert_eq!(find(0, (',', true, false), 1, false), Some(1));
        assert_eq!(find(0, (',', true, false), 3, false), Some(5));
        assert_eq!(find(0, (',', true, true), 2, false), Some(2));
        // `t,` right before a comma stays; `;` goes on to the next.
        assert_eq!(find(0, (',', true, true), 1, false), Some(0));
        assert_eq!(find(0, (',', true, true), 1, true), Some(2));
        assert_eq!(find(6, (',', false, false), 1, false), Some(5));
        assert_eq!(find(6, (',', false, true), 1, false), Some(6));
        assert_eq!(find(6, (',', false, true), 1, true), Some(4));
        // A counted repeat counts from the head; a skipped comma is the
        // neighbour of the next one.
        assert_eq!(find(0, (',', true, true), 2, true), Some(2));
        let runs = "a,,,b";
        assert_eq!(
            find_in_line(runs, 0..5, 0, (',', true, true), 1, true),
            Some(1)
        );
        // The line ends at its break: the next line's comma is not found.
        assert_eq!(find(6, (',', true, false), 1, false), None);
        assert_eq!(find(0, ('z', true, false), 1, false), None);
        let emoji = "a👍🏽b👍🏽";
        assert_eq!(
            find_in_line(emoji, 0..emoji.len(), 0, ('👍', true, false), 2, false),
            Some(emoji.rfind('👍').unwrap())
        );
    }

    #[test]
    fn percent_matches_nested_brackets_across_lines() {
        let text = "call(a, [b], {\n  c(d)\n}) end";
        let line = 0..text.find('\n').unwrap();
        assert_eq!(
            match_bracket(text, line.clone(), 0),
            Some(text.rfind(')').unwrap())
        );
        let brace = text.find('{').unwrap();
        assert_eq!(
            match_bracket(text, line.clone(), brace),
            Some(text.find('}').unwrap())
        );
        let close = text.find(']').unwrap();
        assert_eq!(
            match_bracket(text, line, close),
            Some(text.find('[').unwrap())
        );
        assert_eq!(match_bracket("no brackets", 0..11, 0), None);
        assert_eq!(match_bracket("(open", 0..5, 0), None);
    }
}
