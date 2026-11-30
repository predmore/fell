//! Structural HTML for an outgoing reply, with no author-supplied attributes.

use std::fmt::Write as _;

use ego_tree::NodeRef;
use scraper::node::Node;

use crate::html::{
    MAX_HTML_DEPTH, parse_html, prune_hidden, row_cell_nodes, source_table_is_data, style_value,
    table_row_nodes,
};
use crate::quote_table::ColumnEvidence;
use crate::{QuoteCellPosition, QuoteTable, QuoteTableSlot};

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
                    "td" | "th" => {
                        let mut attrs = attr.split(' ');
                        match (attrs.next(), attrs.next(), attrs.next()) {
                            (Some(span), None, None) => {
                                valid_span(span, "colspan=", 1_000)
                                    || valid_span(span, "rowspan=", 65_534)
                            }
                            (Some(colspan), Some(rowspan), None) => {
                                valid_span(colspan, "colspan=", 1_000)
                                    && valid_span(rowspan, "rowspan=", 65_534)
                            }
                            _ => false,
                        }
                    }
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

fn valid_span(attr: &str, name: &str, limit: usize) -> bool {
    number_attribute(attr, name)
        .filter(|digits| !digits.starts_with('0'))
        .and_then(|digits| digits.parse().ok())
        .is_some_and(|span| (2..=limit).contains(&span))
}

/// Write only normalized numeric spans into a quote cell's opening tag.
pub fn write_quote_cell_span(out: &mut String, position: QuoteCellPosition) {
    let (colspan, rowspan) = (position.colspan(), position.rowspan());
    if colspan > 1 {
        write!(out, " colspan=\"{colspan}\"").unwrap();
    }
    if rowspan > 1 {
        write!(out, " rowspan=\"{rowspan}\"").unwrap();
    }
}

pub(crate) fn source_grid<'a>(
    rows: &[NodeRef<'a, Node>],
    drop_spacers: bool,
) -> Option<QuoteTable<NodeRef<'a, Node>>> {
    let mut source = Vec::new();
    for group in rows.chunk_by(|left, right| left.parent() == right.parent()) {
        let live: Vec<_> = group
            .iter()
            .enumerate()
            .filter(|(_, row)| !drop_spacers || row_cell_nodes(**row).next().is_some())
            .map(|(index, _)| index)
            .collect();
        for (row, &source_row) in live.iter().enumerate() {
            source.push(
                row_cell_nodes(group[source_row])
                    .map(|cell| {
                        let el = cell.value().as_element().expect("table cell");
                        let span = |name| {
                            el.attr(name)
                                .and_then(|value| value.trim().parse::<usize>().ok())
                        };
                        let colspan = span("colspan").unwrap_or(1).clamp(1, 1_000);
                        let remaining = group.len() - source_row;
                        let raw_rowspan = match span("rowspan").unwrap_or(1) {
                            0 => remaining.min(65_534),
                            span => span.min(65_534).min(remaining),
                        };
                        let rowspan =
                            live.partition_point(|&index| index < source_row + raw_rowspan) - row;
                        (colspan, rowspan, cell)
                    })
                    .collect(),
            );
        }
    }
    let mut grid = QuoteTable::from_source(source, drop_spacers)?;
    if drop_spacers {
        grid.drop_spacers(|cell| column_evidence(*cell));
    }
    Some(grid)
}

fn column_evidence(cell: NodeRef<'_, Node>) -> ColumnEvidence {
    let el = cell.value().as_element().expect("table cell");
    let mut image = false;
    for node in cell.descendants() {
        match node.value() {
            Node::Text(text) if !text.text.trim().is_empty() => return ColumnEvidence::Data,
            Node::Element(element) if element.name() == "hr" => return ColumnEvidence::Data,
            Node::Element(element) if element.name() == "img" => {
                if element
                    .attr("alt")
                    .is_some_and(|alt| !alt.trim().is_empty())
                {
                    return ColumnEvidence::Data;
                }
                image = true;
            }
            _ => {}
        }
    }
    let width = style_value(el, "width").or_else(|| el.attr("width").map(str::to_owned));
    let narrow = width
        .as_deref()
        .and_then(|width| width.trim().trim_end_matches("px").parse::<f32>().ok())
        .is_some_and(|width| (0.0..=16.0).contains(&width));
    if el.name() == "td" && (narrow || image) {
        ColumnEvidence::Spacer
    } else if width.is_some() {
        ColumnEvidence::Data
    } else {
        ColumnEvidence::Empty
    }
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
    let styles = crate::webview_html::LayoutStyles::from_document(&document);
    prune_hidden(&mut document, &styles);
    let mut html = String::new();
    let mut has_text = false;
    let body = document.root_element().children().find(|node| {
        node.value()
            .as_element()
            .is_some_and(|el| el.name() == "body")
    })?;
    append(body, 0, &mut html, &mut has_text);
    has_text.then_some(html)
}

fn append(node: NodeRef<'_, Node>, depth: u32, html: &mut String, has_text: &mut bool) {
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
            let rows = table_row_nodes(node, depth);
            if source_table_is_data(node, &rows, depth)
                && let Some(grid) = source_grid(&rows, true)
            {
                append_table(node, grid, depth, html, has_text);
                return;
            }
            None
        }
        "thead" | "tbody" | "tfoot" => None,
        "tr" | "th" | "td" | "caption" => Some(("div", "div")),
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
        append(child, depth + 1, html, has_text);
    }
    if let Some((close, _)) = tag {
        html.push_str("</");
        html.push_str(close);
        html.push('>');
    }
}

fn append_table(
    table: NodeRef<'_, Node>,
    grid: QuoteTable<NodeRef<'_, Node>>,
    depth: u32,
    html: &mut String,
    has_text: &mut bool,
) {
    write!(html, "<{QUOTE_TABLE}>").unwrap();
    for caption in table.children().filter(|node| {
        node.value()
            .as_element()
            .is_some_and(|el| el.name() == "caption")
    }) {
        html.push_str("<caption>");
        for child in caption.children() {
            append(child, depth + 2, html, has_text);
        }
        html.push_str("</caption>");
    }
    html.push_str("<tbody>");
    for row in grid.slots() {
        html.push_str("<tr>");
        let empty = if row.iter().all(|slot| match slot {
            QuoteTableSlot::Cell(cell) => cell.value.value().as_element().unwrap().name() == "th",
            _ => true,
        }) {
            "<th></th>"
        } else {
            "<td></td>"
        };
        for slot in row {
            match slot {
                QuoteTableSlot::Cell(cell) => {
                    let tag = cell.value.value().as_element().expect("table cell").name();
                    write!(html, "<{tag}").unwrap();
                    write_quote_cell_span(html, cell.position);
                    html.push('>');
                    for child in cell.value.children() {
                        append(child, depth + 3, html, has_text);
                    }
                    write!(html, "</{tag}>").unwrap();
                }
                QuoteTableSlot::Empty => html.push_str(empty),
                QuoteTableSlot::Covered(_) => {}
            }
        }
        html.push_str("</tr>");
    }
    html.push_str("</tbody></table>");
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
    fn row_spans_respect_row_groups_and_keep_the_following_cells_in_column() {
        let source = concat!(
            "<table><thead><tr><th>Area</th><th>Item</th><th>Price</th></tr></thead>",
            "<tbody><tr><td rowspan='0' colspan='02' onclick='bad()'>Workshop</td><td>$15</td></tr>",
            "<tr><td>$8</td></tr></tbody>",
            "<tbody><tr><td>Office</td><td>Paper</td><td>$20</td></tr></tbody></table>",
        );
        let quote = quote_source_html(source).unwrap();
        assert!(quote.contains(r#"<td colspan="2" rowspan="2">Workshop</td><td>$15</td>"#));
        assert!(quote.contains("<tr><td>$8</td></tr>"));
        assert!(!quote.contains("onclick"));
        let document = html_to_quote_document(&quote);
        let [Block::Table { rows, .. }] = document.blocks.as_slice() else {
            panic!("expected a table, got {document:?}");
        };
        assert!(rows[1][0].is_empty() && rows[1][1].is_empty());
        assert_eq!(StyledDocument::blocks_text(&rows[1][2]), "$8");
        assert_eq!(StyledDocument::blocks_text(&rows[2][0]), "Office");
    }

    #[test]
    fn quotation_drops_only_the_narrow_decorative_column() {
        let source = concat!(
            "<table><tr><td>Item</td><td style='width:8px'>&nbsp;</td><td></td><td>Price</td><td></td></tr>",
            "<tr><td>Rope</td><td width='8'><img alt='' src='https://example.test/thumb'></td>",
            "<td></td><td>$15</td><td></td></tr>",
            "<tr><td colspan='3'>Total</td><td>$15</td><td></td></tr></table>",
        );
        let quote = quote_source_html(source).unwrap();
        assert!(quote.contains("<td>Item</td><td></td><td>Price</td><td></td>"));
        assert!(quote.contains("<td>Rope</td><td></td><td>$15</td><td></td>"));
        assert!(quote.contains(r#"<td colspan="2">Total</td><td>$15</td><td></td>"#));
        assert!(!quote.contains("example.test"));
        let document = html_to_quote_document(&quote);
        let [Block::Table { rows, .. }] = document.blocks.as_slice() else {
            panic!("expected a table, got {document:?}");
        };
        assert_eq!(rows[0].len(), 4);
        assert!(rows[0][1].is_empty() && rows[0][3].is_empty());
    }

    #[test]
    fn the_title_spans_columns_made_by_a_rowspan() {
        let quote = quote_source_html(concat!(
            "<table><tr><td colspan='8'>October expenses</td></tr>",
            "<tr><td rowspan='2' colspan='3'>East workshop</td></tr>",
            "<tr><td>Paper</td><td>$8</td></tr></table>",
        ))
        .unwrap();
        assert!(quote.contains(r#"<tr><td colspan="5">October expenses</td></tr>"#));
        assert!(quote.contains(r#"<td colspan="3" rowspan="2">East workshop</td>"#));
    }

    #[test]
    fn blank_source_rows_do_not_add_rows_or_displace_the_header() {
        let quote = quote_source_html(concat!(
            "<table><tr></tr><tr><th>Area</th><th>Price</th></tr>",
            "<tr><td rowspan='3'>Workshop</td><td>$15</td></tr>",
            "<tr></tr><tr><td>$8</td></tr></table>",
        ))
        .unwrap();
        assert_eq!(quote.matches("<tr>").count(), 3);
        assert!(quote.contains(r#"<td rowspan="2">Workshop</td>"#));
        let document = html_to_quote_document(&quote);
        let [
            Block::Table {
                header,
                rows,
                quote: Some(layout),
                ..
            },
        ] = document.blocks.as_slice()
        else {
            panic!("expected a table with spanning cells");
        };
        assert_eq!(StyledDocument::blocks_text(&header[0]), "Area");
        assert_eq!(StyledDocument::blocks_text(&rows[1][1]), "$8");
        assert!(layout.preview);
        assert_eq!(layout.rows[1][0], layout.rows[2][0]);
    }

    #[test]
    fn empty_alt_thumbnails_and_a_width_set_once_identify_spacer_columns() {
        let quote = quote_source_html(concat!(
            "<table><tr><td>Item</td><td width='8'>&nbsp;</td><td></td><td>Price</td><td></td></tr>",
            "<tr><td>Rope</td><td></td><td width='64'><img alt='' src='https://example.test/photo'></td>",
            "<td>$15</td><td></td></tr>",
            "<tr><td>Paper</td><td></td><td><img src='https://example.test/thumb'></td>",
            "<td>$8</td><td></td></tr></table>",
        )).unwrap();
        assert!(quote.contains("<tr><td>Item</td><td>Price</td><td></td></tr>"));
        assert!(quote.contains("<tr><td>Rope</td><td>$15</td><td></td></tr>"));
        assert!(!quote.contains("example.test"));
    }

    #[test]
    fn a_sparse_grid_beyond_the_slot_budget_falls_back_to_reading_order() {
        let mut source = "<table><tr><td colspan='1000'>Item</td><td>Price</td></tr>".to_owned();
        for _ in 0..110 {
            source.push_str("<tr><td>Rope</td><td>$15</td></tr>");
        }
        source.push_str("</table>");
        let quote = quote_source_html(&source).unwrap();
        assert!(!quote.contains("<table"));
        assert_eq!(quote.matches("$15").count(), 110);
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
        assert!(is_quote_source_tag(r#"th colspan="2" rowspan="3""#));
        assert!(is_quote_source_tag(r#"td rowspan="2""#));
        assert!(!is_quote_source_tag(r#"td rowspan="0""#));
        assert!(!is_quote_source_tag(r#"td rowspan="02""#));
        assert!(!is_quote_source_tag(r#"td rowspan="2" rowspan="3""#));
        assert!(!is_quote_source_tag(
            r#"td colspan="2" rowspan="2" width="10""#
        ));
        assert!(!is_quote_source_tag(
            r#"td colspan="2" background="https://example.test/pixel""#
        ));
        assert!(!is_quote_source_tag(r#"ol start="4" onclick="alert(1)""#));
    }
}
