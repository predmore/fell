//! Stored-body render seam.
//!
//! The conversation view paints [`RenderedBody`] for stored plain text and
//! for the plain alternative when native HTML has no visible content.

use std::{
    ops::{Deref, Range},
    sync::Arc,
};

use fell_render::{Block, Fold, fold_plain_history, plain_list_runs};
use gpui::SharedString;

/// A message body the conversation view can paint.
///
/// Block text is shared. Redraws clone the handle, not the body bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderedBody {
    pub blocks: Vec<BodyBlock>,
    /// The first block of a forwarded message, its header included. It
    /// and every block after it are the forward, which the reader sets
    /// apart from the sender's own words.
    pub forward: Option<usize>,
}

/// One piece of stored plain text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BodyBlock {
    Text(PlainText),
    List(Arc<[Block]>),
    /// Quoted history. Collapsed until the reader expands it.
    Quote(PlainText),
    /// A quoted question kept beside the sender's answer.
    Quoted(PlainText),
    /// A short signature shown in place.
    Quiet(PlainText),
    /// A forwarded message's compact header.
    Forward {
        summary: SharedString,
        header: PlainText,
    },
    /// A signature block. Collapsed until the reader expands it.
    Signature(PlainText),
    /// A compose draft's markdown, painted with the compose window's
    /// renderer, so the draft reads as the recipient will see it. `agent`:
    /// an agent wrote it, so each link shows where it goes.
    Markdown {
        doc: std::sync::Arc<fell_core::compose::StyledDoc>,
        agent: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlainText {
    pub(crate) text: SharedString,
    pub(crate) links: Arc<[PlainLink]>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PlainLink {
    pub range: Range<usize>,
    pub target: Arc<str>,
}

impl From<&str> for PlainText {
    fn from(text: &str) -> Self {
        Self {
            text: text.to_owned().into(),
            links: fell_render::plain_link_targets(text)
                .into_iter()
                .map(|(range, target)| PlainLink {
                    target: Arc::from(target),
                    range,
                })
                .collect(),
        }
    }
}

impl PlainText {
    pub(crate) fn as_str(&self) -> &str {
        self.text.as_str()
    }
}

impl Deref for PlainText {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for PlainText {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

fn shared(text: &str) -> PlainText {
    text.into()
}

/// Turn stored plain text into blocks. Markup is not interpreted.
pub fn render_stored_body(body_text: Option<&str>, snippet: &str, subject: &str) -> RenderedBody {
    let raw = body_text.unwrap_or(snippet).replace("\r\n", "\n");
    if raw.trim().is_empty() {
        return RenderedBody {
            blocks: vec![BodyBlock::Text(shared(snippet.trim()))],
            forward: None,
        };
    }
    let folded = fold_plain_history(&raw, subject);
    let mut blocks = Vec::new();
    let mut forward = None;
    if matches!(&folded.sections[..], [section]
        if section.fold.is_none() && !section.quiet && !section.quoted)
    {
        push_text(&raw, &mut blocks);
    } else {
        for section in &folded.sections {
            let text = folded.plain_section_text(section);
            let text = text.trim();
            if section.forwarded && forward.is_none() {
                forward = Some(blocks.len());
            }
            if let Some(summary) = &section.forwarded_from {
                blocks.push(BodyBlock::Forward {
                    summary: crate::present::display_safe(summary).into(),
                    header: shared(text),
                });
                continue;
            }
            if text.is_empty() {
                continue;
            }
            match section.fold {
                Some(Fold::Quote) => blocks.push(BodyBlock::Quote(shared(text))),
                Some(_) => blocks.push(BodyBlock::Signature(shared(text))),
                None if section.quoted => blocks.push(BodyBlock::Quoted(shared(text))),
                None if section.quiet => blocks.push(BodyBlock::Quiet(shared(text))),
                None => push_text(text, &mut blocks),
            }
        }
    }
    RenderedBody { blocks, forward }
}

fn push_text(text: &str, blocks: &mut Vec<BodyBlock>) {
    let push_prose = |text: &str, blocks: &mut Vec<BodyBlock>| {
        let text = text.trim();
        if !text.is_empty() {
            blocks.push(BodyBlock::Text(shared(text)));
        }
    };
    let mut at = 0;
    for (range, list) in plain_list_runs(text) {
        push_prose(&text[at..range.start], blocks);
        blocks.push(BodyBlock::List(list.into()));
        at = range.end;
    }
    push_prose(&text[at..], blocks);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_is_not_parsed_as_html() {
        let rendered = render_stored_body(Some("Hello <b>there</b>"), "snippet", "");
        match &rendered.blocks[..] {
            [BodyBlock::Text(text)] => {
                assert!(text.contains("<b>there</b>"));
                assert!(!text.contains("**"));
            }
            other => panic!("expected one text block, got {other:?}"),
        }
    }

    #[test]
    fn quotes_and_signature_are_separate_blocks() {
        let body = "Thanks.\n\n-- \nCaleb\nFell\nfell.test\n\n> older line\n> second";
        let rendered = render_stored_body(Some(body), "", "");
        assert!(matches!(rendered.blocks[0], BodyBlock::Text(_)));
        assert!(
            rendered
                .blocks
                .iter()
                .any(|block| matches!(block, BodyBlock::Signature(text) if text.contains("Caleb")))
        );
        assert!(
            rendered.blocks.iter().any(
                |block| matches!(block, BodyBlock::Quote(text) if text.contains("older line"))
            )
        );
    }

    #[test]
    fn a_short_signature_shows_in_place() {
        let rendered = render_stored_body(Some("Thanks.\n\n-- \nCaleb\nFell"), "", "");
        assert!(
            matches!(&rendered.blocks[..], [BodyBlock::Text(_), BodyBlock::Quiet(text)]
                if text.as_str() == "Caleb\nFell")
        );
    }

    #[test]
    fn nested_quotes_keep_one_level() {
        let body = "Thanks.\n\n>> earlier reply\n> > still nested\n> top level\n>  two spaces";
        let rendered = render_stored_body(Some(body), "", "");
        let quote = rendered
            .blocks
            .iter()
            .find_map(|block| match block {
                BodyBlock::Quote(text) => Some(text.as_str()),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            quote,
            "> earlier reply\n> still nested\ntop level\n two spaces"
        );
    }

    #[test]
    fn plain_dashes_do_not_hide_the_rest() {
        let rendered = render_stored_body(Some("diff\n--\nstill visible"), "", "");
        assert!(
            rendered
                .blocks
                .iter()
                .all(|block| !matches!(block, BodyBlock::Signature(_)))
        );
        let text = rendered
            .blocks
            .iter()
            .find_map(|block| match block {
                BodyBlock::Text(text) => Some(text.as_ref()),
                _ => None,
            })
            .unwrap();
        assert!(text.contains("still visible"));
        let signed = render_stored_body(Some("Thanks.\n-- \nCaleb\nFell\nfell.test"), "", "");
        assert!(
            signed
                .blocks
                .iter()
                .any(|block| matches!(block, BodyBlock::Signature(text) if text.contains("Caleb")))
        );
    }

    #[test]
    fn an_outlook_header_folds_the_rest() {
        let body = "Amen\n\nGet Outlook for Android\n\nFrom: Ada <ada@example.test>\nSent: Monday, January 5, 2026 9:00 AM\nTo: Jon\nSubject: Re: Plans\n\nEarlier text\n\nFrom: Jon\nSent: Sunday\nSubject: Plans\n\nEven earlier";
        let rendered = render_stored_body(Some(body), "", "");
        assert_eq!(rendered.blocks.len(), 3, "{:?}", rendered.blocks);
        assert!(matches!(&rendered.blocks[0], BodyBlock::Text(text) if text.starts_with("Amen")));
        assert!(matches!(&rendered.blocks[1], BodyBlock::Quiet(text)
            if text.as_str() == "Get Outlook for Android"));
        assert!(matches!(&rendered.blocks[2], BodyBlock::Quote(text)
            if text.starts_with("From: Ada") && text.ends_with("Even earlier")));
        // A From: line that is not a header stays.
        let note = render_stored_body(Some("From: the team, thanks.\nSee you."), "", "");
        assert!(matches!(&note.blocks[..], [BodyBlock::Text(_)]));
        // Header lines a sender typed, with no address, stay.
        let template = render_stored_body(
            Some(
                "Use this:\n\nFrom: Support\nSent: daily\nSubject: Your ticket\n\nThen attach the log.",
            ),
            "",
            "",
        );
        assert!(
            matches!(&template.blocks[..], [BodyBlock::Text(_)]),
            "{:?}",
            template.blocks
        );
        // A header over nothing quotes nothing.
        let empty = render_stored_body(
            Some("Notes.\n\nFrom: Ada <ada@example.test>\nSent: Mon\nSubject: x\n"),
            "",
            "",
        );
        assert!(
            matches!(&empty.blocks[..], [BodyBlock::Text(_)]),
            "{:?}",
            empty.blocks
        );
        // A forward stays open.
        let forward = render_stored_body(
            Some(
                "See below.\n\nFrom: Ada <ada@example.test>\nSent: Mon\nSubject: FW: Plans\n\nThe plan.",
            ),
            "",
            "",
        );
        assert!(
            matches!(&forward.blocks[..], [BodyBlock::Text(_), BodyBlock::Forward { .. }, BodyBlock::Text(text)]
                if text.as_str() == "The plan."),
            "{:?}",
            forward.blocks
        );
        // The forward starts at its header and runs to the end.
        assert_eq!(forward.forward, Some(1));
        // Nothing above the header: nothing is folded.
        let bare = render_stored_body(Some("From: Ada\nSent: Mon\nSubject: x\n\nHi"), "", "");
        assert!(matches!(&bare.blocks[..], [BodyBlock::Text(_)]));
        assert_eq!(bare.forward, None);
    }

    #[test]
    fn plain_forwards_keep_the_forwarded_text_open() {
        let body = "FYI\n\nFrom: Ada <ada@example.test>\nSent: Mon\nSubject: Plans\n\n> The plan.";
        for prefix in ["FW", "Fwd", "WG", "TR", "RV"] {
            let subject = format!("[Harbor] {prefix}: Plans");
            let outer = render_stored_body(Some(body), "", &subject);

            let inner = body.replace("Subject: Plans", &format!("Subject: {subject}"));
            let inner = inner.replace("\nFrom:", "\n-----Original Message-----\nFrom:");
            let rendered = render_stored_body(Some(&inner), "", "Re: Plans");
            for forward in [outer, rendered] {
                assert!(
                    matches!(&forward.blocks[..],
                        [BodyBlock::Text(intro), BodyBlock::Forward { summary, header }, BodyBlock::Text(body)]
                        if intro.as_str() == "FYI" && summary.as_str() == "Forwarded from Ada · Mon"
                            && header.contains("ada@example.test") && body.as_str() == "The plan."
                    ),
                    "{subject}: {:?}",
                    forward.blocks
                );
            }
        }
    }

    #[test]
    fn missing_body_uses_the_snippet() {
        let rendered = render_stored_body(None, "just the snippet", "");
        assert_eq!(
            rendered.blocks,
            vec![BodyBlock::Text("just the snippet".into())]
        );
    }
}
