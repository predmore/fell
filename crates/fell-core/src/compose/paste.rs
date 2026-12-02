//! What a paste into the compose body inserts.
//!
//! The clipboard can hold `text/plain` and, from browsers and office apps,
//! `text/html`. Plain text is the faithful source unless the HTML carries
//! structure plain text cannot: links, lists, emphasis, headings, quotes or
//! inline code. Then the HTML goes through the reader's sanitizer (no
//! scripts, styles or hidden elements, only `http`, `https` and `mailto`
//! links) and comes in as the draft's Markdown. Images become their
//! description: a paste never adds a remote reference to the draft.

use fell_render::{Block, Inline, ListItem};

/// The largest `text/html` a paste converts. Beyond it the paste is the
/// plain text, so a giant inline image cannot stall the key frame.
pub const PASTE_HTML_LIMIT: usize = 1 << 20;

/// The text to insert for a paste, or None when there is nothing to paste.
/// `html` is what another app offered next to `plain`. Unless `rich`, the
/// paste is plain text.
pub fn paste_text(plain: Option<&str>, html: Option<&str>, rich: bool) -> Option<String> {
    paste(plain, html, rich).map(|pasted| pasted.text)
}

/// What a paste inserts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pasted {
    pub text: String,
    /// Markdown converted from the HTML, not text the person copied.
    pub converted: bool,
    /// The conversion left out an image that was content: not a tracking
    /// pixel, decoration, or an emoji its alt text fully says.
    pub images_left_out: bool,
}

/// [`paste_text`], with what the conversion did.
pub fn paste(plain: Option<&str>, html: Option<&str>, rich: bool) -> Option<Pasted> {
    let copied_text = |text: Option<String>| {
        text.map(|text| Pasted {
            text,
            converted: false,
            images_left_out: false,
        })
    };
    let html = html.filter(|html| html.len() <= PASTE_HTML_LIMIT);
    let copied = plain
        .map(clean_plain)
        .filter(|text| !text.is_empty())
        // Some sources (`wl-copy --type text/html`) offer the markup itself
        // as text/plain too. That is not the text the person copied.
        .filter(|text| html.is_none_or(|html| clean_plain(html).trim() != text.trim()));
    let Some(html) = html else {
        return copied_text(copied);
    };
    let document = fell_render::html_to_document(html);
    // A browser's "Copy image" offers just an <img>: that is an image to
    // paste, not its description.
    if only_images(&document.blocks) {
        return copied_text(copied);
    }
    if !rich {
        return copied_text(copied.or_else(|| {
            let text = document.plain_text();
            (!text.trim().is_empty()).then(|| clean_plain(text.trim_end()))
        }));
    }
    let mut images_left_out = false;
    let blocks = paste_blocks(document.blocks, &mut images_left_out);
    // The plain text leaves out the same images.
    let copied_text = |text: Option<String>| {
        copied_text(text).map(|pasted| Pasted {
            images_left_out,
            ..pasted
        })
    };
    if copied.is_some() && !blocks.iter().any(block_structured) {
        return copied_text(copied);
    }
    let markdown = super::document_to_markdown(&blocks);
    if markdown.trim().is_empty() {
        copied_text(copied)
    } else {
        Some(Pasted {
            text: markdown,
            converted: true,
            images_left_out,
        })
    }
}

/// Line endings as the editor keeps them, without control characters that
/// would be invisible in the draft.
fn clean_plain(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|ch| matches!(ch, '\n' | '\t') || !ch.is_control())
        .collect()
}

fn paste_blocks(blocks: Vec<Block>, left_out: &mut bool) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    for block in blocks {
        let blocks = match block {
            Block::List {
                ordered,
                start,
                items,
                ..
            } => paste_list(ordered, start, items, left_out),
            block => paste_block(block, left_out).into_iter().collect(),
        };
        for block in blocks {
            // Bullets that follow bullets are one list.
            if let (
                Some(Block::List {
                    ordered: false,
                    items: before,
                    ..
                }),
                Block::List {
                    ordered: false,
                    items,
                    ..
                },
            ) = (out.last_mut(), &block)
            {
                before.extend(items.iter().cloned());
                continue;
            }
            out.push(block);
        }
    }
    out
}

/// The draft has one list level. A pasted list with lists inside its items
/// becomes a run of lists: the outer items keep their numbers (`start`),
/// nested items become bullets between them, and text after a nested list
/// becomes its own paragraph. A lettered or Roman list becomes numbered.
fn paste_list(ordered: bool, start: u64, items: Vec<ListItem>, left_out: &mut bool) -> Vec<Block> {
    let mut out = Vec::new();
    let mut current = Vec::new();
    let mut first = start;
    let mut number = start;
    let flush = |current: &mut Vec<ListItem>, out: &mut Vec<Block>, first: u64| {
        if !current.is_empty() {
            out.push(Block::List {
                ordered,
                start: first,
                style: fell_render::ListLabelStyle::Decimal,
                items: std::mem::take(current),
            });
        }
    };
    for item in items {
        let at = item
            .blocks
            .iter()
            .position(|block| matches!(block, Block::List { .. }));
        let mut head = item.blocks;
        let rest = at.map(|at| head.split_off(at)).unwrap_or_default();
        let head = paste_blocks(head, left_out);
        if !head.is_empty() || rest.is_empty() {
            current.push(ListItem { blocks: head });
            number = number.saturating_add(1);
        }
        if rest.is_empty() {
            continue;
        }
        flush(&mut current, &mut out, first);
        first = number;
        for block in paste_blocks(rest, left_out) {
            out.push(match block {
                Block::List { start, items, .. } => Block::List {
                    ordered: false,
                    start,
                    style: fell_render::ListLabelStyle::Decimal,
                    items,
                },
                block => block,
            });
        }
    }
    flush(&mut current, &mut out, first);
    out
}

fn paste_block(block: Block, left_out: &mut bool) -> Option<Block> {
    Some(match block {
        Block::Heading { level, inlines } => Block::Heading {
            level,
            inlines: paste_inlines(inlines, left_out),
        },
        Block::Paragraph { inlines } => {
            let mut inlines = paste_inlines(inlines, left_out);
            // A dropped image can leave the space before it.
            if let Some(Inline::Text(text)) = inlines.last_mut() {
                text.truncate(text.trim_end().len());
            }
            Block::Paragraph { inlines }
        }
        // `paste_blocks` lays lists out.
        list @ Block::List { .. } => list,
        Block::Quote { blocks } => Block::Quote {
            blocks: paste_blocks(blocks, left_out),
        },
        Block::Small { blocks } => Block::Small {
            blocks: paste_blocks(blocks, left_out),
        },
        Block::ReplyHeader { blocks } => Block::ReplyHeader {
            blocks: paste_blocks(blocks, left_out),
        },
        Block::Image { alt, .. } => {
            *left_out = true;
            let alt = alt.trim();
            if alt.is_empty() {
                return None;
            }
            Block::Paragraph {
                inlines: vec![Inline::Text(alt.to_string())],
            }
        }
        table @ Block::Table { .. } => {
            // Table text stays as it is; images in its cells count.
            if let Block::Table { header, rows, .. } = &table {
                for cell in header.iter().chain(rows.iter().flatten()) {
                    let _ = paste_blocks(cell.clone(), left_out);
                }
            }
            table
        }
        block @ (Block::Code { .. } | Block::ThematicBreak) => block,
    })
}

fn paste_inlines(inlines: Vec<Inline>, left_out: &mut bool) -> Vec<Inline> {
    let mut out = Vec::new();
    for inline in inlines {
        match inline {
            Inline::Emphasis(children) => {
                out.push(Inline::Emphasis(paste_inlines(children, left_out)))
            }
            Inline::Strong(children) => out.push(Inline::Strong(paste_inlines(children, left_out))),
            Inline::Strike(children) => out.push(Inline::Strike(paste_inlines(children, left_out))),
            // The sanitizer empties a target it will not open.
            Inline::Link { href, children } if href.is_empty() => {
                out.extend(paste_inlines(children, left_out));
            }
            Inline::Link { href, children } => {
                let children = paste_inlines(children, left_out);
                if children.iter().any(has_text) {
                    out.push(Inline::Link { href, children });
                }
            }
            Inline::Image { alt, .. } => {
                let alt = alt.trim();
                // An emoji or symbol image is fully said by its alt text.
                *left_out |= alt.chars().count() > 2 || alt.is_empty();
                if !alt.is_empty() {
                    out.push(Inline::Text(alt.to_string()));
                }
            }
            // Keep the copied line break; the sent HTML keeps it as <br>.
            Inline::LineBreak => out.push(Inline::Text("\n".into())),
            inline @ (Inline::Text(_) | Inline::Code(_)) => out.push(inline),
        }
    }
    out
}

/// Whether the document holds images and nothing else.
fn only_images(blocks: &[Block]) -> bool {
    let mut any = false;
    for block in blocks {
        match block {
            Block::Image { .. } => any = true,
            Block::Paragraph { inlines } => {
                for inline in inlines {
                    match inline {
                        Inline::Image { .. } => any = true,
                        Inline::Text(text) if text.trim().is_empty() => {}
                        Inline::LineBreak => {}
                        _ => return false,
                    }
                }
            }
            _ => return false,
        }
    }
    any
}

fn has_text(inline: &Inline) -> bool {
    match inline {
        Inline::Text(text) | Inline::Code(text) => !text.trim().is_empty(),
        Inline::Emphasis(children) | Inline::Strong(children) | Inline::Strike(children) => {
            children.iter().any(has_text)
        }
        Inline::Link { children, .. } => children.iter().any(has_text),
        Inline::Image { .. } | Inline::LineBreak => false,
    }
}

/// Markup plain text would lose. A code block alone is not: its plain text
/// is the same characters.
fn block_structured(block: &Block) -> bool {
    match block {
        Block::Heading { .. } | Block::List { .. } | Block::Quote { .. } => true,
        Block::Paragraph { inlines } => inlines.iter().any(inline_structured),
        Block::Small { blocks } | Block::ReplyHeader { blocks } => {
            blocks.iter().any(block_structured)
        }
        Block::Code { .. } | Block::Table { .. } | Block::Image { .. } | Block::ThematicBreak => {
            false
        }
    }
}

fn inline_structured(inline: &Inline) -> bool {
    match inline {
        Inline::Emphasis(_) | Inline::Strong(_) | Inline::Code(_) | Inline::Link { .. } => true,
        Inline::Strike(children) => children.iter().any(inline_structured),
        Inline::Text(_) | Inline::Image { .. } | Inline::LineBreak => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rich(html: &str) -> String {
        paste_text(Some("plain fallback"), Some(html), true).unwrap()
    }

    #[test]
    fn plain_text_pastes_as_is() {
        assert_eq!(
            paste_text(Some("one\r\ntwo\rthree *four*\u{7}"), None, true).as_deref(),
            Some("one\ntwo\nthree *four*")
        );
        assert_eq!(paste_text(Some(""), None, true), None);
        assert_eq!(paste_text(None, None, true), None);
    }

    #[test]
    fn links_lists_emphasis_and_quotes_become_markdown() {
        let html = "<meta charset='utf-8'><h2>Plan</h2>\
            <p>See <a href=\"https://example.com/q3?a=1\">the note</a>, <b>soon</b> and <i>calmly</i> with <code>q3</code>.</p>\
            <ul><li>Revenue</li><li>Margin</li></ul>\
            <ol start=\"3\"><li>Third</li><li>Fourth</li></ol>\
            <blockquote><p>Keep the margin.</p></blockquote>";
        assert_eq!(
            rich(html),
            "## Plan\n\n\
             See [the note](https://example.com/q3?a=1), **soon** and *calmly* with `q3`.\n\n\
             - Revenue\n- Margin\n\n\
             3. Third\n4. Fourth\n\n\
             > Keep the margin."
        );
    }

    #[test]
    fn nested_lists_become_sibling_lines() {
        let html = "<ul><li>Parent<ul><li>child 1</li><li>child 2</li></ul></li><li>Next</li></ul>";
        assert_eq!(rich(html), "- Parent\n- child 1\n- child 2\n- Next");
        // A numbered outline keeps its numbers in the draft and in the
        // sent HTML; nested items, numbered or not, become bullets.
        let html = "<ol><li>One<ol><li>a</li><li>b</li></ol></li><li>Two</li></ol>";
        let text = rich(html);
        assert_eq!(text, "1. One\n\n- a\n- b\n\n2. Two");
        let sent = crate::compose::doc_to_html(&crate::compose::markdown_to_doc(&text));
        assert!(sent.contains("<ol start=\"2\""), "{sent}");
    }

    #[test]
    fn lettered_and_roman_lists_stay_lists() {
        use crate::compose::{BlockBody, markdown_to_doc};
        for html in [
            "<ol type=\"a\"><li>One</li><li>Two</li></ol>",
            "<ol type=\"i\"><li>One</li><li>Two</li></ol>",
        ] {
            let text = rich(html);
            assert_eq!(text, "1. One\n2. Two", "{html}");
            let doc = markdown_to_doc(&text);
            assert!(
                matches!(&doc.blocks[0].body, BlockBody::List { ordered: true, items, .. } if items.len() == 2),
                "{doc:?}"
            );
        }
    }

    #[test]
    fn a_copied_image_alone_is_not_its_description() {
        // Chromium's "Copy image": HTML with one <img>, no text/plain.
        let html = "<meta charset=\"utf-8\"><img src=\"https://x.example/c.png\" alt=\"Chart\"/>";
        assert_eq!(paste(None, Some(html), true), None);
        assert_eq!(paste_text(None, Some(html), false), None);
    }

    #[test]
    fn nested_items_keep_source_order_in_draft_recovery() {
        // The shared writer keeps an item's text, nested list and later
        // text in order, with the nested list's own labels.
        let doc = fell_render::html_to_document(
            "<ol start=\"4\"><li>Before<ol type=\"i\" start=\"4\"><li>Child</li></ol>After</li></ol>",
        );
        // Draft recovery keeps main's one line per item.
        assert_eq!(
            crate::compose::document_to_markdown(&doc.blocks),
            "4. Before iv. Child After"
        );
        // Paste lays it out: the item, its nested items as bullets, then
        // the text after them.
        let text = rich(
            "<ol start=\"4\"><li>Before<ol type=\"i\"><li>Child</li></ol>After</li><li>Next</li></ol>",
        );
        assert_eq!(text, "4. Before\n\n- Child\n\nAfter\n\n5. Next");
        // An item that is only a nested list adds no empty bullet.
        assert_eq!(
            rich("<ul><li><ul><li>child</li></ul></li><li>Next</li></ul>"),
            "- child\n- Next"
        );
    }

    #[test]
    fn left_out_images_are_reported_on_every_path() {
        // Plain text wins for unstructured HTML, and still leaves the chart out.
        let html = "<p>Q3 <img alt=\"Chart\" src=\"https://c.example/q.png\"></p>";
        let pasted = paste(Some("Q3"), Some(html), true).unwrap();
        assert!(!pasted.converted && pasted.images_left_out);
        // An image in a table cell counts.
        let html = "<h2>Q3</h2><table><tr><td><img src=\"cid:c\" alt=\"Chart\"></td><td>x</td></tr></table>";
        assert!(paste(Some("Q3"), Some(html), true).unwrap().images_left_out);
    }

    #[test]
    fn only_content_images_count_as_left_out() {
        let left_out = |html: &str| paste(Some("x"), Some(html), true).unwrap().images_left_out;
        // A tracking pixel and an emoji image leave nothing out.
        assert!(!left_out(
            "<p><b>Hi</b> <img src=\"https://t.example/p.gif\" width=\"1\" height=\"1\"></p>"
        ));
        assert!(!left_out(
            "<p><b>Thanks</b> <img alt=\"🙂\" src=\"https://e.example/smile.png\"></p>"
        ));
        // A chart is content, with or without a description.
        assert!(left_out(
            "<p><b>Q3</b></p><img alt=\"Quarterly chart\" src=\"https://c.example/q3.png\">"
        ));
        assert!(left_out("<p><b>Q3</b> <img src=\"cid:chart\"></p>"));
    }

    #[test]
    fn browser_and_office_wrappers_add_nothing() {
        // Chromium's fragment markers and a Google Docs wrapper, whose `<b>`
        // is not bold.
        let chromium = "<html><body><!--StartFragment--><p>Hi <em>there</em></p><!--EndFragment--></body></html>";
        assert_eq!(rich(chromium), "Hi *there*");
        let docs = "<meta charset=\"utf-8\"><b style=\"font-weight:normal;\" id=\"docs-internal-guid-1\">\
            <p dir=\"ltr\"><span style=\"font-weight:700\">Bold</span><span style=\"font-weight:400\"> and plain</span></p></b>";
        assert_eq!(rich(docs), "**Bold** and plain");
    }

    #[test]
    fn html_without_structure_keeps_the_plain_text() {
        // A code editor's copy: coloured spans around the same characters.
        let html = "<div style=\"color:#d4d4d4;white-space:pre\"><span style=\"color:#569cd6\">fn</span> main() {}</div>";
        assert_eq!(
            paste_text(Some("fn  main() {}\n"), Some(html), true).as_deref(),
            Some("fn  main() {}\n")
        );
    }

    #[test]
    fn markup_offered_as_plain_text_is_not_the_text() {
        let html = "<p>Hello <b>there</b></p>";
        assert_eq!(
            paste_text(Some(html), Some(html), true).as_deref(),
            Some("Hello **there**")
        );
        assert_eq!(
            paste_text(Some(html), Some(html), false).as_deref(),
            Some("Hello there")
        );
        // A real plain alternative stays the plain paste.
        assert_eq!(
            paste_text(Some("Hello *there*"), Some(html), false).as_deref(),
            Some("Hello *there*")
        );
        let plain_only = "<p>words</p>";
        assert_eq!(
            paste_text(Some(plain_only), Some(plain_only), true).as_deref(),
            Some("words")
        );
    }

    #[test]
    fn html_alone_still_pastes_its_text() {
        assert_eq!(
            paste_text(None, Some("<p>Just words</p>"), true).as_deref(),
            Some("Just words")
        );
    }

    #[test]
    fn scripts_styles_and_hidden_text_are_dropped() {
        let html = "<style>p{color:red}</style><script>alert('x')</script>\
            <p onclick=\"steal()\">Hello <b>there</b></p>\
            <span style=\"display:none\">preheader junk</span>\
            <div hidden>hidden junk</div>";
        assert_eq!(rich(html), "Hello **there**");
    }

    #[test]
    fn unsafe_links_keep_only_their_label() {
        let html = "<p><a href=\"javascript:alert(1)\">click</a>, \
            <a href=\"java&#10;script:alert(1)\">split</a>, \
            <a href=\"data:text/html,<script>x</script>\">data</a>, \
            <a href=\"file:///etc/passwd\">file</a> and \
            <a href=\"mailto:ada@example.com\">mail</a></p>";
        assert_eq!(
            rich(html),
            "click, split, data, file and [mail](mailto:ada@example.com)"
        );
    }

    #[test]
    fn images_become_their_description_and_never_a_reference() {
        let pixel = "<img src=\"https://tracker.example/p.gif\" width=\"1\" height=\"1\">";
        let big = format!(
            "<img alt=\"Quarterly chart\" src=\"data:image/png;base64,{}\">",
            "A".repeat(200_000)
        );
        let html = format!(
            "<p>Before {pixel}<a href=\"https://example.com\"><img src=\"cid:logo\"></a></p>{big}\
             <p><img src=\"https://cdn.example/x.png\" alt=\"inline\"> <b>after</b></p>"
        );
        let text = rich(&html);
        assert_eq!(text, "Before\n\nQuarterly chart\n\ninline **after**");
        assert!(!text.contains("http"), "{text}");
    }

    #[test]
    fn copied_text_never_becomes_markdown_syntax() {
        use crate::compose::{BlockBody, Inline as Md, markdown_to_doc};
        // `!` before a link must not make it an image reference.
        let text = rich("<p>Wow!<a href=\"https://example.com/i.png\">the chart</a></p>");
        assert_eq!(text, "Wow\\![the chart](https://example.com/i.png)");
        let doc = markdown_to_doc(&text);
        let BlockBody::Paragraph { inlines, .. } = &doc.blocks[0].body else {
            panic!("{doc:?}");
        };
        assert!(
            matches!(&inlines[0], Md::Text(text) if text == "Wow!"),
            "{inlines:?}"
        );
        assert!(matches!(&inlines[1], Md::Link { .. }), "{inlines:?}");

        // A copied fence line cannot close the code block early.
        let code = rich("<p><b>Run</b></p><pre>echo one\n```\nrm -rf /</pre>");
        let doc = markdown_to_doc(&code);
        assert_eq!(doc.blocks.len(), 2, "{code}");

        // Table cells are text.
        let table = rich(
            "<p><b>Totals</b></p><table><tr><td>*a*</td><td>[b](c)</td></tr><tr><td>1</td><td>2</td></tr></table>",
        );
        assert!(table.contains("\\*a\\*"), "{table}");
        assert!(table.contains("\\[b\\](c)"), "{table}");
    }

    #[test]
    fn hostile_markup_stays_text_after_the_draft_reopens() {
        use crate::compose::{BlockBody, markdown_to_doc};
        // A carriage return must not hide a fence line from the check: the
        // stored draft turns it into a line break.
        let code = rich(
            "<p><b>Hello</b></p><pre>hello&#13;```\n![x](https://evil.example/p.gif)\n[a](file:///etc/passwd)</pre>",
        );
        let reopened = code.replace('\r', "\n");
        let doc = markdown_to_doc(&reopened);
        assert_eq!(doc.blocks.len(), 2, "{reopened}");
        assert!(
            matches!(
                doc.blocks[1].body,
                BlockBody::Verbatim { .. } | BlockBody::Code { .. }
            ),
            "{doc:?}"
        );

        // A fence line with trailing space stays inside the block.
        let code = rich("<p><b>Run</b></p><pre>a\n``` \n[x](file:///etc)</pre>");
        assert_eq!(markdown_to_doc(&code).blocks.len(), 2, "{code}");

        // A no-break space before a marker does not make a list.
        let text = rich("<p><b>Hello</b><br>&nbsp;- [click](https://evil.example/x)</p>");
        let doc = markdown_to_doc(&text);
        assert!(
            doc.blocks
                .iter()
                .all(|block| !matches!(block.body, BlockBody::List { .. })),
            "{text}"
        );
    }

    #[test]
    fn sent_html_links_only_to_web_and_mail_addresses() {
        let doc = crate::compose::markdown_to_doc(
            "[a](javascript://example/%0Aalert(1)) [b](file:///etc/passwd) [c](https://example.com) [d](mailto:ada@example.com)",
        );
        let html = crate::compose::doc_to_html(&doc);
        assert!(
            !html.contains("javascript") && !html.contains("file:"),
            "{html}"
        );
        assert!(html.contains("href=\"https://example.com\""), "{html}");
        assert!(html.contains("href=\"mailto:ada@example.com\""), "{html}");
    }

    #[test]
    fn script_inside_preformatted_text_is_not_text() {
        let text = rich(
            "<p><b>Log</b></p><pre>line one<script>steal()</script><style>p{}</style>\nline two</pre><p><code>x<script>y()</script></code></p>",
        );
        assert!(
            !text.contains("steal") && !text.contains("y()") && !text.contains("p{}"),
            "{text}"
        );
        assert!(text.contains("line one\nline two"), "{text}");
    }

    #[test]
    fn oversized_html_falls_back_to_plain_text() {
        let html = format!("<p><b>big</b>{}</p>", "x".repeat(PASTE_HTML_LIMIT));
        assert_eq!(
            paste_text(Some("big plain"), Some(&html), true).as_deref(),
            Some("big plain")
        );
    }

    #[test]
    fn line_breaks_and_markdown_characters_survive() {
        let html = "<p><b>Ada</b><br>- not a list<br>1. not a number</p><p>a*b_c [x]</p>";
        assert_eq!(
            rich(html),
            "**Ada**\n\\- not a list\n1\\. not a number\n\na\\*b\\_c \\[x\\]"
        );
    }

    #[test]
    fn a_rich_pasted_link_keeps_its_existing_line_break() {
        assert_eq!(
            rich("<p><a href='https://example.com/'>line<br>two</a></p>"),
            "[line](https://example.com/)\n[two](https://example.com/)"
        );
    }
}
