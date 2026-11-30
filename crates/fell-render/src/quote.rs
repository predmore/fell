//! Structural HTML for an outgoing reply, with no author-supplied attributes.

use std::fmt::Write as _;

use ego_tree::NodeRef;
use scraper::node::Node;

use crate::html::{MAX_HTML_DEPTH, parse_html, prune_hidden, source_table_is_data};

/// Marks a quoted data table, whose empty columns have meaning in the reader.
pub const QUOTE_TABLE: &str = "table data-fell-quote";
pub const QUOTE_PRE: &str = r#"pre style="white-space:pre-wrap;overflow-wrap:break-word""#;

/// Fixed source-quote tags that can be restored from an IMAP draft.
pub fn is_quote_source_tag(tag: &str) -> bool {
    match tag {
        "br" | "hr" | QUOTE_TABLE | "/table" | QUOTE_PRE => true,
        _ => {
            if let Some((name, attr)) = tag.split_once(' ') {
                return match name {
                    "td" | "th" => number_attribute(attr, "colspan=")
                        .and_then(column_span)
                        .is_some(),
                    "ol" => number_attribute(attr, "start=").and_then(ordinal).is_some(),
                    _ => false,
                };
            }
            structure_tag(tag.strip_prefix('/').unwrap_or(tag))
        }
    }
}

fn number_attribute<'a>(attr: &'a str, name: &str) -> Option<&'a str> {
    let digits = attr
        .strip_prefix(name)?
        .strip_prefix('"')?
        .strip_suffix('"')?;
    digits
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then_some(digits)
}

pub(crate) fn column_span(value: &str) -> Option<usize> {
    let span = value.trim().parse().ok()?;
    (2..=1000).contains(&span).then_some(span)
}

fn ordinal(value: &str) -> Option<u64> {
    value.trim().parse().ok()
}

fn structure_tag(name: &str) -> bool {
    matches!(
        name,
        "div"
            | "p"
            | "blockquote"
            | "pre"
            | "code"
            | "em"
            | "strong"
            | "s"
            | "ul"
            | "ol"
            | "li"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "thead"
            | "tbody"
            | "tfoot"
            | "tr"
            | "th"
            | "td"
            | "caption"
    )
}

/// Copy the useful structure of the visible HTML body into an inert fragment.
/// An image contributes its alternate text, and a link contributes its label.
pub fn quote_source_html(source: &str) -> Option<String> {
    let mut document = parse_html(source);
    prune_hidden(&mut document);
    let mut html = String::new();
    let mut has_text = false;
    let body = document.root_element().children().find(|node| {
        node.value()
            .as_element()
            .is_some_and(|el| el.name() == "body")
    })?;
    append(body, 0, false, &mut html, &mut has_text);
    has_text.then_some(html)
}

fn append(
    node: NodeRef<'_, Node>,
    depth: u32,
    data_table: bool,
    html: &mut String,
    has_text: &mut bool,
) {
    if depth >= MAX_HTML_DEPTH {
        return;
    }
    let element = match node.value() {
        Node::Text(text) => {
            append_text(&text.text, html, has_text);
            return;
        }
        Node::Element(element) => element,
        _ => return,
    };
    let name = element.name();
    let mut data_table = data_table;
    let tag = match name {
        "script" | "style" | "head" | "title" | "template" | "svg" | "math" | "iframe"
        | "object" | "embed" | "audio" | "video" | "textarea" | "select" | "button" => return,
        "img" => {
            if let Some(alt) = element.attr("alt") {
                append_text(alt, html, has_text);
            }
            return;
        }
        "br" | "hr" => {
            html.push('<');
            html.push_str(name);
            html.push('>');
            return;
        }
        "table" => {
            data_table = source_table_is_data(node, depth)
                && !node.descendants().skip(1).any(|child| {
                    child.value().as_element().is_some_and(|el| {
                        matches!(el.name(), "th" | "td")
                            && el
                                .attr("rowspan")
                                .and_then(|span| span.trim().parse::<u64>().ok())
                                .is_some_and(|span| span != 1)
                    })
                });
            if data_table {
                Some(("table", QUOTE_TABLE))
            } else {
                None
            }
        }
        "thead" | "tbody" | "tfoot" if !data_table => None,
        "tr" | "th" | "td" | "caption" if !data_table => Some(("div", "div")),
        "pre" => Some(("pre", QUOTE_PRE)),
        name if structure_tag(name) => Some((name, name)),
        "b" => Some(("strong", "strong")),
        "i" => Some(("em", "em")),
        "del" | "strike" => Some(("s", "s")),
        "address" | "article" | "aside" | "dd" | "dt" | "footer" | "header" | "main"
        | "section" | "center" | "figure" | "figcaption" | "nav" | "form" | "fieldset" | "dl" => {
            Some(("div", "div"))
        }
        _ => None,
    };
    if let Some((_, open)) = tag {
        html.push('<');
        html.push_str(open);
        if matches!(open, "td" | "th")
            && let Some(span) = element.attr("colspan").and_then(column_span)
        {
            write!(html, " colspan=\"{span}\"").unwrap();
        }
        if open == "ol"
            && let Some(start) = element.attr("start").and_then(ordinal)
        {
            write!(html, " start=\"{start}\"").unwrap();
        }
        html.push('>');
        if name == "pre" {
            // HTML5 ignores the first newline directly inside a <pre>.
            // Its source parse has already done that, so protect the content.
            html.push('\n');
        }
    }
    for child in node.children() {
        append(child, depth + 1, data_table, html, has_text);
    }
    if let Some((close, _)) = tag {
        html.push_str("</");
        html.push_str(close);
        html.push('>');
    }
}

fn append_text(text: &str, html: &mut String, has_text: &mut bool) {
    *has_text |= !text.trim().is_empty();
    for ch in text.chars() {
        match ch {
            '&' => html.push_str("&amp;"),
            '<' => html.push_str("&lt;"),
            '>' => html.push_str("&gt;"),
            '"' => html.push_str("&quot;"),
            '\r' => html.push_str("&#13;"),
            _ => html.push(ch),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Block, StyledDocument, html_to_quote_document};

    #[test]
    fn source_layout_tables_and_block_wrappers_keep_their_text_separate() {
        let quote = quote_source_html(concat!(
            "<table><tr><td>Hi</td></tr><tr><td>Your order shipped</td></tr></table>",
            "<center>Line one</center><center>Line two</center>",
            "<figure><img alt='Chart'><figcaption>Fig 1</figcaption></figure>",
        ))
        .unwrap();
        assert!(!quote.contains("table"));
        assert!(quote.contains("<div>Line one</div><div>Line two</div>"));
        assert!(quote.contains("<div>Chart<div>Fig 1</div></div>"));
    }

    #[test]
    fn a_spanning_total_keeps_its_price_in_the_right_column() {
        let quote = quote_source_html(concat!(
            "<table><tr><th>Item</th><th>Qty</th><th>Price</th></tr>",
            "<tr><td>Rope</td><td>2</td><td>$15</td></tr>",
            "<tr><td colspan='2'>Total</td><td>$30</td></tr></table>",
        ))
        .unwrap();
        assert!(quote.contains(r#"<td colspan="2">Total</td><td>$30</td>"#));
        let document = html_to_quote_document(&quote);
        let [Block::Table { rows, .. }] = document.blocks.as_slice() else {
            panic!("expected a table, got {document:?}");
        };
        assert_eq!(StyledDocument::blocks_text(&rows[1][0]), "Total");
        assert!(rows[1][1].is_empty());
        assert_eq!(StyledDocument::blocks_text(&rows[1][2]), "$30");
    }

    #[test]
    fn only_fixed_or_numeric_quote_attributes_survive() {
        let quote = quote_source_html(
            "<ol start='4' style='background:url(https://example.test/pixel)'><li>Was <del>$100</del> now $80</li></ol>"
        ).unwrap();
        assert_eq!(
            quote,
            r#"<ol start="4"><li>Was <s>$100</s> now $80</li></ol>"#
        );
        assert!(is_quote_source_tag(r#"ol start="4""#));
        assert!(is_quote_source_tag(r#"td colspan="2""#));
        assert!(!is_quote_source_tag(
            r#"td colspan="2" background="https://example.test/pixel""#
        ));
        assert!(!is_quote_source_tag(r#"ol start="4" onclick="alert(1)""#));
    }
}
