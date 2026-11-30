//! Structural HTML for an outgoing reply, with no author-supplied attributes.

use ego_tree::NodeRef;
use scraper::node::Node;

use crate::html::{MAX_HTML_DEPTH, parse_html, prune_hidden};

/// Marks a quoted data table, whose empty columns have meaning in the reader.
pub const QUOTE_TABLE: &str = "table data-fell-quote";
pub const QUOTE_PRE: &str = r#"pre style="white-space:pre-wrap;overflow-wrap:break-word""#;

/// Fixed source-quote tags that can be restored from an IMAP draft.
pub fn is_quote_source_tag(tag: &str) -> bool {
    match tag {
        "br" | "hr" | QUOTE_TABLE | "/table" | QUOTE_PRE => true,
        _ => structure_tag(tag.strip_prefix('/').unwrap_or(tag)),
    }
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
            data_table = !element.attr("role").is_some_and(|role| {
                role.eq_ignore_ascii_case("presentation") || role.eq_ignore_ascii_case("none")
            }) && !node.descendants().skip(1).any(|child| {
                child
                    .value()
                    .as_element()
                    .is_some_and(|el| el.name() == "table")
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
        "address" | "article" | "aside" | "dd" | "dt" | "footer" | "header" | "main"
        | "section" => Some(("div", "div")),
        _ => None,
    };
    if let Some((_, open)) = tag {
        html.push('<');
        html.push_str(open);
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
