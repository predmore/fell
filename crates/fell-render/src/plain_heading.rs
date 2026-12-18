//! Short heading lines in plain-text mail.
//!
//! Plain mail has no markup, but people still break a long update into
//! sections with a short line of its own: "Budget and timing". The reader
//! gives such a line a heading weight so the message does not read as one
//! wall of paragraphs.
//!
//! The test is structural and conservative. A candidate is a short
//! sentence-case line with no closing punctuation that sits between
//! finished prose (or a list) and a substantial paragraph (or a list). A
//! message is only sectioned when it has at least two candidates, so one
//! short line between paragraphs ("Sam agreed") always stays a paragraph.

use std::ops::Range;

const MAX_CHARS: usize = 48;
const MAX_WORDS: usize = 8;
/// A paragraph under a heading is prose, not another short line.
const MIN_FOLLOWING_WORDS: usize = 8;
/// One short line is a remark. Sections come at least in pairs.
const MIN_HEADINGS: usize = 2;

/// Byte ranges of the paragraphs in `text` that read as section headings.
///
/// `text` is authored plain prose: history, quotes and signatures have
/// already been split off. Paragraphs are separated by blank lines.
pub fn plain_heading_ranges(text: &str) -> Vec<Range<usize>> {
    let lists = crate::typed_list::plain_list_runs(text);
    let in_list = |range: &Range<usize>| {
        lists
            .iter()
            .any(|(list, _)| list.start <= range.start && range.start < list.end)
    };
    let blocks = paragraphs(text);
    let headings: Vec<Range<usize>> = blocks
        .iter()
        .enumerate()
        .filter(|&(index, range)| {
            // The opening line is usually the greeting or the reply itself.
            let (Some(above), Some(below)) = (index.checked_sub(1), blocks.get(index + 1)) else {
                return false;
            };
            let above = &blocks[above];
            !in_list(range)
                && heading_line(&text[range.clone()])
                && (in_list(above) || finished_prose(&text[above.clone()]))
                && (in_list(below) || substantial(&text[below.clone()]))
        })
        .map(|(_, range)| range.clone())
        .collect();
    if headings.len() < MIN_HEADINGS {
        return Vec::new();
    }
    headings
}

/// Prose that ends a sentence, not a greeting or sign-off ending in a comma.
fn finished_prose(text: &str) -> bool {
    let end = text.trim_end_matches(|c: char| "\"'’”)".contains(c));
    end.ends_with(['.', '!', '?', '…', ':']) && !closing_line(text)
}

/// A paragraph long enough to be the section a heading introduces.
fn substantial(text: &str) -> bool {
    text.split_whitespace().count() >= MIN_FOLLOWING_WORDS
}

/// Trimmed, blank-line separated paragraphs as byte ranges into `text`.
fn paragraphs(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = None;
    let mut end = 0;
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        if body.trim().is_empty() {
            if let Some(from) = start.take() {
                ranges.push(from..end);
            }
        } else {
            let lead = body.len() - body.trim_start().len();
            if start.is_none() {
                start = Some(at + lead);
            }
            end = at + body.trim_end().len();
        }
        at += line.len();
    }
    if let Some(from) = start {
        ranges.push(from..end);
    }
    ranges
}

/// Lowercase words with surrounding punctuation removed, so "Thanks," and
/// "thanks" compare equal.
fn plain_words(line: &str) -> Vec<String> {
    line.split_whitespace()
        .map(|word| {
            word.trim_matches(|c: char| !c.is_alphanumeric())
                .replace('’', "'")
                .to_lowercase()
        })
        .filter(|word| !word.is_empty())
        .collect()
}

fn heading_line(line: &str) -> bool {
    if line.contains('\n') || line.chars().count() > MAX_CHARS {
        return false;
    }
    let words: Vec<&str> = line.split_whitespace().collect();
    if words.is_empty() || words.len() > MAX_WORDS {
        return false;
    }
    if !line.chars().next().is_some_and(char::is_uppercase) {
        return false;
    }
    // Sentences, lead-ins, quotes, links and headers stay prose.
    if line.ends_with(|c: char| ".,;:!?…-–—)\"'’”*".contains(c))
        || line.contains([':', '@', '>', '|', '=', '#', '*', '_', '/', '[', '<'])
        || line.contains("://")
    {
        return false;
    }
    let letters: Vec<char> = line.chars().filter(|c| c.is_alphabetic()).collect();
    // Too short to be a title, or shouting.
    if letters.len() < 3 || letters.iter().all(|c| c.is_uppercase()) {
        return false;
    }
    // A sentence-case section line has a lowercase word: "Budget and
    // timing". A line of capitalised words is a name, a place or a date.
    let lowercase_word = words.iter().any(|word| {
        word.chars().any(char::is_alphabetic)
            && word.chars().all(|c| !c.is_alphabetic() || c.is_lowercase())
    });
    lowercase_word
        && !when(line)
        && !closing_line(line)
        && !thanks_line(line)
        && !clause(&line.to_lowercase())
}

/// Thanks or a closing word running on into prose: "Thanks for the
/// update", "Cheers to the volunteers". Finished prose like this doesn't hide
/// a heading below it, but it isn't a heading itself. "Best practices for
/// the team" still is.
fn thanks_line(line: &str) -> bool {
    const LEADS: &[&str] = &[
        "thanks",
        "thank you",
        "many thanks",
        "cheers",
        "love",
        "best of",
        "best wishes",
        "take care",
    ];
    const PROSE: &[&str] = &["for", "to", "the", "of", "your", "you", "so", "again", "a"];
    let words = plain_words(line);
    LEADS.iter().any(|lead| {
        let lead: Vec<&str> = lead.split(' ').collect();
        words.len() > lead.len()
            && words.iter().zip(&lead).all(|(word, lead)| word == lead)
            && (lead.len() > 1 || PROSE.contains(&words[1].as_str()))
    })
}

/// A time, a phone number or a line made only of day words: "Tuesday 3pm",
/// "Call 555-0142", "Monday morning".
fn when(line: &str) -> bool {
    const DAYS: &[&str] = &[
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
        "sunday",
        "today",
        "tomorrow",
        "tonight",
        "yesterday",
        "morning",
        "afternoon",
        "evening",
        "night",
        "noon",
        "midday",
        "midnight",
        "next",
        "this",
        "last",
        "at",
        "on",
        "in",
        "the",
    ];
    let words = plain_words(line);
    let clock = |word: &str| {
        let digits = word.trim_end_matches(|c: char| c.is_alphabetic());
        !digits.is_empty()
            && digits
                .chars()
                .all(|c| c.is_ascii_digit() || c == ':' || c == '.')
            && digits.chars().any(|c| c.is_ascii_digit())
            && (digits.contains(':') || matches!(&word[digits.len()..], "am" | "pm" | "h"))
    };
    let small_number =
        |word: &str| (1..=2).contains(&word.len()) && word.chars().all(|c| c.is_ascii_digit());
    // "2 pm", "at 10" or "at noon".
    let spaced_clock = words.windows(2).any(|pair| {
        small_number(&pair[0]) && matches!(pair[1].as_str(), "am" | "pm")
            || pair[0] == "at"
                && (small_number(&pair[1])
                    || matches!(pair[1].as_str(), "noon" | "midday" | "midnight"))
    });
    // A phone or reference number, but not a year: "Budget for 2026".
    let year = |run: &str| run.len() == 4 && (run.starts_with("19") || run.starts_with("20"));
    words.iter().any(|word| clock(word))
        || spaced_clock
        || line
            .split(|c: char| !c.is_ascii_digit())
            .any(|run| run.len() >= 3 && !year(run))
        || words
            .iter()
            .all(|word| DAYS.contains(&word.as_str()) || word.chars().all(|c| c.is_ascii_digit()))
}

/// A subject pronoun, modal or "please" makes the line a sentence written
/// without its full stop: "I can do Tuesday", "Let me know".
fn clause(lower: &str) -> bool {
    const WORDS: &[&str] = &[
        "i", "i'm", "i've", "i'll", "i'd", "we", "we're", "we've", "we'll", "we'd", "you",
        "you're", "you've", "you'll", "you'd", "he", "he's", "he'll", "he'd", "she", "she's",
        "she'll", "she'd", "they", "they're", "they've", "they'll", "they'd", "it", "it's",
        "it'll", "that's", "who's", "how's", "where's", "me", "him", "her", "us", "them",
        "there's", "let's", "let", "can", "can't", "could", "would", "should", "will", "won't",
        "shall", "might", "must", "please", "is", "are", "was", "were", "am",
    ];
    lower
        .split_whitespace()
        .map(|word| {
            word.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'')
                .replace('’', "'")
        })
        .any(|word| WORDS.contains(&word.as_str()))
}

/// A sign-off: the closing phrase itself, or that phrase with a comma
/// and up to two more words, or followed by a name or a group: "Thanks",
/// "Best,", "Love, Ivo", "Cheers Sam", "Thanks all". "Love the new layout"
/// is a sentence.
fn closing_line(line: &str) -> bool {
    const CLOSINGS: &[&str] = &[
        "thanks",
        "thank you",
        "many thanks",
        "thanks again",
        "thanks so much",
        "cheers",
        "best",
        "all the best",
        "best wishes",
        "best regards",
        "kind regards",
        "warm regards",
        "regards",
        "warmly",
        "sincerely",
        "yours",
        "yours sincerely",
        "yours truly",
        "love",
        "lots of love",
        "take care",
        "talk soon",
        "speak soon",
        "see you",
        "see you soon",
        "with thanks",
        "with gratitude",
    ];
    // A phone's own sign-off, whatever follows it.
    const DEVICE: &[&str] = &["sent from ", "get outlook "];
    let raw: Vec<&str> = line.split_whitespace().collect();
    let words = plain_words(line);
    if line.trim().contains('\n') || words.len() != raw.len() {
        return false;
    }
    let lower = words.join(" ");
    if DEVICE.iter().any(|device| lower.starts_with(device)) {
        return true;
    }
    CLOSINGS.iter().any(|closing| {
        let phrase = closing.split(' ').count();
        if words.len() < phrase || words[..phrase].join(" ") != *closing {
            return false;
        }
        let mut rest = &raw[phrase..];
        // "Thanks to everyone", "Best to you all".
        if rest.len() > 1 && rest[0].eq_ignore_ascii_case("to") {
            rest = &rest[1..];
        }
        let comma = raw[phrase - 1].ends_with(',');
        // A name, or the group it's addressed to: "Cheers Sam", "Thanks all".
        const GROUP: &[&str] = &[
            "all",
            "everyone",
            "everybody",
            "both",
            "team",
            "folks",
            "you",
        ];
        let named = rest.iter().all(|word| {
            word.chars().next().is_some_and(char::is_uppercase)
                || GROUP.contains(&word.trim_end_matches([',', '!']).to_lowercase().as_str())
        });
        rest.is_empty() || rest.len() <= 2 && (comma || named)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headings(text: &str) -> Vec<&str> {
        plain_heading_ranges(text)
            .into_iter()
            .map(|range| &text[range])
            .collect()
    }

    const PROSE: &str = "The trial ran for three hours and the room stayed quiet enough to work.";

    /// A message with one real section, "Budget and timing", that `line`
    /// may join as a second heading.
    fn sectioned(line: &str) -> String {
        format!("{PROSE}\n\n{line}\n\n{PROSE}\n\nBudget and timing\n\n{PROSE}")
    }

    #[test]
    fn section_lines_in_a_long_update_are_headings() {
        let text = format!(
            "Hi Tessa,\n\n{PROSE}\n\nWhat worked\n\n{PROSE}\n\n\
             What to change before the next opening\n\n1. Move the stools.\n2. Hang the tools.\n\n\
             Budget and timing\n\n{PROSE}\n\nDecisions for Tuesday\n\n{PROSE}\n\nThanks,\n\nLiora"
        );
        assert_eq!(
            headings(&text),
            [
                "What worked",
                "What to change before the next opening",
                "Budget and timing",
                "Decisions for Tuesday",
            ]
        );
    }

    #[test]
    fn an_eight_word_line_can_be_the_section_below() {
        let text = format!(
            "{PROSE}\n\nWhat worked\n\nSam agreed to move the stools on Friday\n\n{PROSE}\n\n\
             Budget and timing\n\n{PROSE}"
        );
        assert_eq!(headings(&text), ["What worked", "Budget and timing"]);
    }

    #[test]
    fn ranges_point_into_the_original_text() {
        let text =
            format!("{PROSE}\r\n\r\n  Next steps  \r\n\r\n{PROSE}\n\nBudget for 2026\n\n{PROSE}");
        assert_eq!(headings(&text), ["Next steps", "Budget for 2026"]);
    }

    #[test]
    fn one_short_line_between_paragraphs_stays_a_paragraph() {
        // Statements, labels and replies alike: one short line is a remark.
        for line in [
            "Sam agreed",
            "The room stayed quiet",
            "Budget and timing",
            "Sounds good",
            "Hello all",
            "Works for me",
        ] {
            assert!(
                headings(&format!("{PROSE}\n\n{line}\n\n{PROSE}")).is_empty(),
                "{line}"
            );
        }
    }

    #[test]
    fn short_lines_in_a_run_stay_paragraphs() {
        // Two short statements together are notes, not two sections.
        let text = format!("{PROSE}\n\nSam agreed\n\nThe room stayed quiet\n\n{PROSE}");
        assert!(headings(&text).is_empty());
        let text = format!(
            "{PROSE}\n\nBudget and timing\n\nNext Tuesday\n\n{PROSE}\n\nWhat worked\n\n{PROSE}"
        );
        assert!(headings(&text).is_empty());
    }

    #[test]
    fn lines_that_are_not_titles_stay_paragraphs_in_a_sectioned_message() {
        for line in [
            "See attached.",
            "Thanks,",
            "Best,",
            "Hi Tessa,",
            "Any news?",
            "Great!",
            "Two things:",
            "URGENT PLEASE READ",
            "AGENDA",
            "Ferry times (updated)",
            "Re: the lease",
            "https://harbor.test/plan",
            "ada@harbor.test",
            "> quoted line",
            "the route, the tides and what everyone should bring",
            "A line that runs well past the forty eight character limit",
            "One two three four five six seven eight nine",
            "Thanks, Tessa",
            "Kind regards",
            "Sent from my iPhone",
            "Get Outlook for Android",
            "Thanks everyone",
            "Cheers all",
            "Thanks team",
            "Thanks again everyone",
            "Thanks to everyone",
            "Thanks to all",
            "Best to all",
            "All the best to you",
            "It worked",
            "He's bringing the van",
            "Thanks for coming",
            "Thanks for the update",
            "Many thanks for your help",
            "Love the new layout",
            "Best of the three drafts",
            "Cheers to the volunteers who stayed late",
            "Works for me",
            "Who's bringing the chairs",
            "I can do Tuesday",
            "Let me know",
            "Please confirm the date",
            "Mara Ellison",
            "Harbor Town",
            "Next Tuesday",
            "Tuesday 3pm",
            "Monday morning",
            "Tuesday at 2 pm",
            "Meet at 10",
            "Lunch at noon",
            "Saturday at 9:30",
            "Call 555-0142",
        ] {
            assert_eq!(headings(&sectioned(line)), Vec::<&str>::new(), "{line}");
        }
        // Labels that only look like they start a sign-off are still headings.
        assert_eq!(
            headings(&sectioned("Best practices for the room")),
            ["Best practices for the room", "Budget and timing"]
        );
        // The real section is found once a second one joins it.
        assert_eq!(
            headings(&sectioned("What worked")),
            ["What worked", "Budget and timing"]
        );
    }

    #[test]
    fn a_heading_needs_finished_prose_above_and_a_section_below() {
        // The opening line, the last line and a single-line message.
        assert!(
            headings(&format!(
                "Venue update\n\n{PROSE}\n\nBudget and timing\n\n{PROSE}"
            ))
            .is_empty()
        );
        assert!(headings("Budget and timing").is_empty());
        // Above must end a sentence: not a greeting or a sign-off with a comma.
        let text = format!("Hi Tessa,\n\nWhat worked\n\n{PROSE}\n\nBudget and timing\n\n{PROSE}");
        assert!(headings(&text).is_empty());
        let text =
            format!("{PROSE}\n\nThanks,\n\nLiora Wren\n\n{PROSE}\n\nBudget and timing\n\n{PROSE}");
        assert!(headings(&text).is_empty());
        // A line run into the paragraph below it is part of that paragraph.
        assert!(
            headings(&format!(
                "{PROSE}\n\nBudget and timing\n{PROSE}\n\nWhat worked\n\n{PROSE}"
            ))
            .is_empty()
        );
        // Below must be a section, not a short sentence.
        assert!(
            headings(&format!(
                "{PROSE}\n\nWhat worked\n\nSee you then.\n\nBudget and timing\n\n{PROSE}"
            ))
            .is_empty()
        );
        // A short list below is enough, and a list above counts as finished.
        assert!(!crate::plain_list_runs("1. Book the hall\n2. Pay").is_empty());
        assert_eq!(
            headings(&format!(
                "{PROSE}\n\nNext steps\n\n1. Book the hall\n2. Pay\n\nBudget and timing\n\n{PROSE}"
            )),
            ["Next steps", "Budget and timing"]
        );
    }

    #[test]
    fn a_sentence_that_starts_like_a_sign_off_does_not_hide_a_heading() {
        for above in [
            "Love the new layout.",
            "Best of the three drafts.",
            "Thanks for coming on Friday.",
            "See you at the hall at nine, as we agreed.",
        ] {
            let text = format!(
                "{PROSE}\n\n{above}\n\nBudget and timing\n\n{PROSE}\n\nWhat worked\n\n{PROSE}"
            );
            assert_eq!(
                headings(&text),
                ["Budget and timing", "What worked"],
                "{above}"
            );
        }
    }

    #[test]
    fn sign_offs_are_the_closing_phrase_with_at_most_a_name() {
        for line in [
            "Thanks",
            "Thanks,",
            "Thanks, Tessa",
            "Best,",
            "Love, Ivo",
            "Cheers Sam",
            "Kind regards,",
            "Many thanks!",
        ] {
            assert!(closing_line(line), "{line}");
        }
        for line in [
            "Love the new layout",
            "Best of the three drafts",
            "Thanks for coming",
            "Cheers to the volunteers who stayed late",
            "See you at the hall",
        ] {
            assert!(!closing_line(line), "{line}");
        }
    }

    #[test]
    fn list_items_are_never_headings() {
        let text =
            format!("{PROSE}\n\n1. Budget and timing\n\n2. Decisions for Tuesday\n\n{PROSE}");
        assert!(headings(&text).is_empty());
    }
}
