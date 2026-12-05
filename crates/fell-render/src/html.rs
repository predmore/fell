use std::ops::Deref;

use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, ParseError, Parser, ParserInput,
    QualifiedRuleParser, RuleBodyItemParser, RuleBodyParser, Token,
};
use scraper::Html;
use scraper::node::Node;

use crate::document::{
    Align, Block, ImageSource, Inline, ListItem, ListLabelStyle, StyledDocument,
};
use crate::typed_list::{self, Indent, ListRun};

/// How deep the native walk and the web serializer will recurse.
///
/// Past this, the rest of the subtree is kept as text. A few thousand nested
/// elements must not overflow the stack.
pub(crate) const MAX_HTML_DEPTH: u32 = 256;

/// HTML only with a real signal: a doctype, a comment, or a known tag that
/// actually closes or carries an attribute.
///
/// `<ada@example.com>` is an address. `<p Hello there>` is a sentence. The
/// store does not keep a content type yet; when it does, `text/html` is the
/// other signal.
pub fn looks_like_html(body: &str) -> bool {
    let rest = skip_html_preamble(body);
    if rest.starts_with("<!--") || rest.to_ascii_lowercase().starts_with("<!doctype") {
        return true;
    }
    leading_tag_is_markup(rest)
}

/// Drop a leading BOM and finished comments. An unclosed `<!--`, including
/// `<!--[if mso]>`, stays in place so the caller can treat it as markup.
fn skip_html_preamble(body: &str) -> &str {
    let mut rest = body;
    loop {
        rest = rest.trim_start();
        if let Some(stripped) = rest.strip_prefix('\u{feff}') {
            rest = stripped;
            continue;
        }
        let Some(after) = rest.strip_prefix("<!--") else {
            return rest;
        };
        // `<!--[if mso]>` is markup. The matching `-->` sits on `<![endif]-->`,
        // so skipping it would hide the HTML that follows the condition.
        if after.starts_with("[if") {
            return rest;
        }
        let Some(end) = after.find("-->") else {
            return rest;
        };
        rest = &after[end + 3..];
    }
}

fn leading_tag_is_markup(body: &str) -> bool {
    let Some(after_lt) = body.strip_prefix('<') else {
        return false;
    };
    let name_len = after_lt
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric())
        .count();
    if name_len == 0 {
        return false;
    }
    let name = &after_lt[..name_len];
    if !known_html_tag(&name.to_ascii_lowercase()) {
        return false;
    }
    tag_closes_or_has_attribute(&after_lt[name_len..])
}

/// `<p>` and `<br />` close. `<p class="x">` assigns an attribute.
/// `<p Hello there>` does neither: the `>` is not the next token.
fn tag_closes_or_has_attribute(after_name: &str) -> bool {
    let mut bytes = after_name.bytes();
    let mut skipped = 0;
    for byte in bytes.by_ref() {
        if !byte.is_ascii_whitespace() {
            break;
        }
        skipped += 1;
    }
    let rest = &after_name[skipped..];
    if rest.starts_with('>') || rest.starts_with("/>") {
        return true;
    }
    match rest.find('>') {
        Some(end) => rest[..end].contains('='),
        None => rest.contains('='),
    }
}

fn known_html_tag(name: &str) -> bool {
    matches!(
        name,
        "a" | "abbr"
            | "address"
            | "article"
            | "aside"
            | "b"
            | "blockquote"
            | "body"
            | "br"
            | "caption"
            | "center"
            | "code"
            | "col"
            | "colgroup"
            | "dd"
            | "div"
            | "dl"
            | "dt"
            | "em"
            | "figcaption"
            | "figure"
            | "font"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "head"
            | "header"
            | "hr"
            | "html"
            | "i"
            | "img"
            | "li"
            | "main"
            | "nav"
            | "noscript"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "span"
            | "strong"
            | "style"
            | "svg"
            | "table"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "tr"
            | "u"
            | "ul"
    )
}

/// Mail is parsed with scripting off, so `<noscript>` children are elements.
/// The default parser treats that subtree as one text node of escaped markup.
pub(crate) fn parse_html(html: &str) -> Html {
    use html5ever::ParseOpts;
    use html5ever::parse_document;
    use tendril::TendrilSink;

    let mut opts = ParseOpts::default();
    opts.tree_builder.scripting_enabled = false;
    parse_document(scraper::HtmlTreeSink::new(Html::new_document()), opts).one(html)
}

/// Whether importing this HTML into the draft editor would silently lose
/// formatting the editor cannot round-trip.
pub fn html_has_uneditable_draft_formatting(html: &str) -> bool {
    parse_html(html)
        .tree
        .nodes()
        .any(|node| uneditable_draft_markup(node.value()))
}

/// Check a reply draft's editable markup before opening its plain part.
/// The quote marker identifies a subtree for this check only.
pub fn html_has_uneditable_draft_formatting_outside_quote(html: &str) -> bool {
    let mut dom = parse_html(html);
    let marker = scraper::Selector::parse("body > blockquote[data-fell-structured-quote]")
        .expect("valid structured quote selector");
    let quote = dom.select(&marker).next().map(|quote| quote.id());
    if let Some(quote) = quote {
        dom.tree
            .get_mut(quote)
            .expect("selected quote exists")
            .detach();
    }
    dom.tree
        .root()
        .descendants()
        .any(|node| uneditable_draft_markup(node.value()))
}

fn uneditable_draft_markup(node: &Node) -> bool {
    let Some(element) = node.as_element() else {
        return false;
    };
    matches!(element.name(), "s" | "del" | "strike" | "table")
        || is_strike(element)
        || (element.name() == "img"
            && element.attr("src").is_some_and(|src| {
                src.trim()
                    .get(..5)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
            }))
}

pub fn html_to_document(html: &str) -> StyledDocument {
    html_document(html, false)
}

pub(crate) fn html_document(html: &str, mark_single_line: bool) -> StyledDocument {
    let blocks = split_blank_lines(native_blocks(parse_html(html), 0));
    let mut blocks = quote_lines(blocks, false, mark_single_line);
    remove_nested_reply_boundaries(&mut blocks);
    blocks.retain(|block| !block_is_empty(block));
    // A message set entirely in a small face is the sender's normal text,
    // not fine print.
    if !blocks.is_empty()
        && blocks.iter().all(|block| {
            matches!(block, Block::Small { .. }) || crate::history::is_reply_boundary(block)
        })
    {
        blocks = blocks
            .into_iter()
            .flat_map(|block| match block {
                Block::Small { blocks } => blocks,
                other => vec![other],
            })
            .collect();
    }
    StyledDocument { blocks }
}

/// A Fell quote supplies its nesting explicitly. In particular, a literal
/// greater-than at the start of a line does not mark another quote.
pub fn html_to_quote_document(html: &str) -> StyledDocument {
    let mut blocks = split_blank_lines(native_blocks(Html::parse_fragment(html), 0));
    blocks.retain(|block| !block_is_empty(block));
    StyledDocument { blocks }
}

/// A divider can mark where top-level history begins. Inside a quote, table
/// or other container it has no layout or folding role.
fn remove_nested_reply_boundaries(blocks: &mut [Block]) {
    fn remove_from(blocks: &mut Vec<Block>) {
        blocks.retain(|block| !crate::history::is_reply_boundary(block));
        remove_nested_reply_boundaries(blocks);
    }

    for block in blocks {
        match block {
            Block::Quote { blocks } | Block::Small { blocks } | Block::ReplyHeader { blocks } => {
                remove_from(blocks);
            }
            Block::List { items, .. } => {
                for item in items {
                    remove_from(&mut item.blocks);
                }
            }
            Block::Table { header, rows, .. } => {
                for cell in header.iter_mut().chain(rows.iter_mut().flatten()) {
                    remove_from(cell);
                }
            }
            _ => {}
        }
    }
}

/// Plain text stored in `body_text` becomes paragraphs. HTML is parsed.
pub fn document_from_body(body: &str) -> StyledDocument {
    if looks_like_html(body) {
        html_to_document(body)
    } else {
        plain_to_document(body)
    }
}

pub fn plain_to_document(body: &str) -> StyledDocument {
    let mut blocks = Vec::new();
    let mut at = 0;
    for (range, list) in typed_list::plain_list_runs(body) {
        plain_paragraphs(&body[at..range.start], &mut blocks);
        blocks.extend(list);
        at = range.end;
    }
    plain_paragraphs(&body[at..], &mut blocks);
    StyledDocument { blocks }
}

fn plain_paragraphs(body: &str, blocks: &mut Vec<Block>) {
    for para in body.split("\n\n") {
        let text = para.trim();
        if text.is_empty() {
            continue;
        }
        let mut inlines = Vec::new();
        for (index, line) in text.lines().enumerate() {
            if index > 0 {
                inlines.push(Inline::LineBreak);
            }
            inlines.extend(crate::plain_links::plain_link_inlines(line));
        }
        blocks.push(Block::Paragraph { inlines });
    }
}

/// Keep the space in the signature delimiter, including when it ends a
/// paragraph. Plain mail uses `>` even for a single quoted line.
pub(crate) fn plain_context_document(body: &str) -> StyledDocument {
    let body = body.replace("\r\n", "\n");
    let blocks = body
        .split("\n\n")
        .filter(|paragraph| !paragraph.trim().is_empty())
        .map(|paragraph| {
            let mut inlines = Vec::new();
            for (index, line) in paragraph.lines().enumerate() {
                if index > 0 {
                    inlines.push(Inline::LineBreak);
                }
                inlines.push(Inline::Text(line.to_owned()));
            }
            Block::Paragraph { inlines }
        })
        .collect();
    StyledDocument {
        blocks: quote_lines(blocks, false, true),
    }
}

fn native_blocks(mut dom: Html, depth: u32) -> Vec<Block> {
    let styles = crate::webview_html::LayoutStyles::from_document(&dom);
    prune_hidden(&mut dom, &styles);
    separate_flex_items(&mut dom, &styles);
    dom.tree
        .root()
        .children()
        .find(|node| node.value().is_element())
        .map_or_else(Vec::new, |root| children_of(root, depth))
}

fn separate_flex_items(dom: &mut Html, styles: &crate::webview_html::LayoutStyles) {
    let separators: Vec<_> = dom
        .root_element()
        .descendants()
        .filter(|node| {
            let Some(element) = scraper::ElementRef::wrap(*node) else {
                return false;
            };
            matches!(
                declared_value(&styles.declarations(element), "display"),
                Some("flex" | "inline-flex" | "block flex" | "inline flex")
            )
        })
        .flat_map(|node| {
            node.children()
                .filter(|child| {
                    child.value().is_element()
                        || child
                            .value()
                            .as_text()
                            .is_some_and(|text| !text.trim().is_empty())
                })
                .skip(1)
                .map(|child| child.id())
        })
        .collect();
    for id in separators {
        dom.tree
            .get_mut(id)
            .unwrap()
            .insert_before(Node::Text(scraper::node::Text { text: " ".into() }));
    }
}

fn node_blocks(node: ego_tree::NodeRef<'_, Node>, depth: u32) -> Vec<Block> {
    if depth >= MAX_HTML_DEPTH {
        return text_blocks(node);
    }
    match node.value() {
        Node::Text(text) => {
            let text = normalize_ws(text.deref());
            let text = text.trim_matches(is_ascii_html_ws);
            if text.is_empty() {
                Vec::new()
            } else {
                vec![Block::Paragraph {
                    inlines: vec![Inline::Text(text.to_string())],
                }]
            }
        }
        Node::Element(element) => element_blocks(node, element.name(), depth),
        _ => Vec::new(),
    }
}

fn text_blocks(node: ego_tree::NodeRef<'_, Node>) -> Vec<Block> {
    let text = normalize_ws(&raw_text(node));
    let text = text.trim_matches(is_ascii_html_ws);
    if text.is_empty() {
        Vec::new()
    } else {
        vec![Block::Paragraph {
            inlines: vec![Inline::Text(text.to_string())],
        }]
    }
}

fn element_blocks(node: ego_tree::NodeRef<'_, Node>, name: &str, depth: u32) -> Vec<Block> {
    let Some(element) = node.value().as_element() else {
        return Vec::new();
    };
    let blocks = visible_element_blocks(node, name, depth);
    styled_blocks(node, element, blocks)
}

/// What an element's own inline style says about what it holds. Fine
/// print is [`Block::Small`]. A short line set at 20 px or more is a
/// heading (`h2`), at 17 to 19 px a subheading (`h3`), as ESPs set their
/// headlines in a `<td>`. A line in a monospace face is code, and a bold
/// one is strong.
fn styled_blocks(
    node: ego_tree::NodeRef<'_, Node>,
    element: &scraper::node::Element,
    blocks: Vec<Block>,
) -> Vec<Block> {
    if blocks.is_empty() {
        return blocks;
    }
    if is_fine_print(element) || fine_print_inside(node) {
        return vec![Block::Small {
            blocks: blocks
                .into_iter()
                .flat_map(|block| match block {
                    Block::Small { blocks } => blocks,
                    other => vec![other],
                })
                .collect(),
        }];
    }
    let [Block::Paragraph { inlines }] = blocks.as_slice() else {
        return blocks;
    };
    if is_mono(element) {
        // A code set large (a booking or sign-in code) is one the reader
        // reads off and types: it keeps a little of that size.
        let large = text_size_px(node, 0).is_some_and(|size| size >= 20.0);
        return vec![Block::Code {
            text: inlines_plain(inlines),
            large,
        }];
    }
    if let Some(level) = heading_level(node)
        && reads_as_heading(inlines)
    {
        return vec![Block::Heading {
            level,
            inlines: inlines.clone(),
        }];
    }
    if is_bold(element) && !matches!(inlines.as_slice(), [Inline::Strong(_)]) {
        return vec![Block::Paragraph {
            inlines: vec![Inline::Strong(inlines.clone())],
        }];
    }
    blocks
}

/// The heading level an inline `font-size` implies, from the element or
/// the one element it wraps (`<td><span style="font-size:28px">`).
fn heading_level(node: ego_tree::NodeRef<'_, Node>) -> Option<u8> {
    let size = text_size_px(node, 0)?;
    if size >= 20.0 {
        Some(2)
    } else if size >= 17.0 {
        Some(3)
    } else {
        None
    }
}

fn text_size_px(node: ego_tree::NodeRef<'_, Node>, depth: u32) -> Option<f32> {
    let element = node.value().as_element()?;
    if let Some(size) = font_px(element) {
        return Some(size);
    }
    if depth >= 4 {
        return None;
    }
    let mut only = None;
    for child in node.children() {
        match child.value() {
            Node::Text(text) if is_blank_text(text) => {}
            Node::Element(_) if only.is_none() => only = Some(child),
            _ => return None,
        }
    }
    text_size_px(only?, depth + 1)
}

/// A headline is short and one or two lines.
fn reads_as_heading(inlines: &[Inline]) -> bool {
    let text = inlines_plain(inlines);
    let breaks = inlines
        .iter()
        .filter(|inline| matches!(inline, Inline::LineBreak))
        .count();
    breaks <= 1 && text.chars().count() <= 100 && !text.trim().is_empty()
}

fn inlines_plain(inlines: &[Inline]) -> String {
    StyledDocument {
        blocks: vec![Block::Paragraph {
            inlines: inlines.to_vec(),
        }],
    }
    .plain_text()
}

fn visible_element_blocks(node: ego_tree::NodeRef<'_, Node>, name: &str, depth: u32) -> Vec<Block> {
    match name {
        "script" | "style" | "head" | "meta" | "link" | "title" | "embed" | "input" | "button"
        | "textarea" => Vec::new(),
        // The HTML parser stores iframe fallback as raw text, not elements.
        // Parse it again so a paragraph inside the frame stays a paragraph.
        // The iframe tag and its src are never copied.
        "iframe" => iframe_fallback(node, depth),
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = name.as_bytes()[1].saturating_sub(b'0');
            vec![Block::Heading {
                level,
                inlines: collect_inlines(node, depth),
            }]
        }
        "p" => paragraph(collect_inlines(node, depth)),
        "blockquote" => vec![Block::Quote {
            blocks: children_of(node, depth),
        }],
        // Thunderbird writes its signature as `<pre class="moz-signature">`.
        // It is the sender's text, not code.
        "pre"
            if matches!(
                node.value().as_element().and_then(crate::history::marker),
                Some(crate::history::Marker::Signature)
            ) =>
        {
            crate::history::signature_container(pre_lines(node))
        }
        "pre" => vec![Block::Code {
            text: visible(&raw_text(node)).trim_matches('\n').to_string(),
            large: false,
        }],
        "ul" => vec![list_block(node, false, depth)],
        "ol" => vec![list_block(node, true, depth)],
        "hr" => vec![Block::ThematicBreak],
        "img" => node
            .value()
            .as_element()
            .filter(|element| !is_tracking_pixel(element) && !is_decorative(element))
            .map(image_block)
            .into_iter()
            .collect(),
        "table" => table_blocks(node, depth),
        "br" => Vec::new(),
        _ => {
            match node.value().as_element().and_then(crate::history::marker) {
                Some(crate::history::Marker::Quote) => {
                    return crate::history::quote_container(children_or_paragraph(node, depth));
                }
                Some(crate::history::Marker::Signature) => {
                    return crate::history::signature_container(children_or_paragraph(node, depth));
                }
                Some(crate::history::Marker::ReplyHeader) => {
                    let blocks = children_or_paragraph(node, depth);
                    if blocks.is_empty() {
                        return blocks;
                    }
                    return vec![Block::ReplyHeader { blocks }];
                }
                Some(crate::history::Marker::ReplyBoundary) => {
                    let mut blocks = vec![Block::ReplyHeader { blocks: Vec::new() }];
                    blocks.extend(children_or_paragraph(node, depth));
                    return blocks;
                }
                None => {}
            }
            if has_block_child(node, depth) {
                children_of(node, depth)
            } else {
                paragraph(collect_inlines(node, depth))
            }
        }
    }
}

fn iframe_fallback(node: ego_tree::NodeRef<'_, Node>, depth: u32) -> Vec<Block> {
    if depth >= MAX_HTML_DEPTH {
        return text_blocks(node);
    }
    let fallback = raw_text(node);
    if fallback.is_empty() {
        return Vec::new();
    }
    native_blocks(parse_html(&fallback), depth)
}

fn children_or_paragraph(node: ego_tree::NodeRef<'_, Node>, depth: u32) -> Vec<Block> {
    if has_block_child(node, depth) {
        children_of(node, depth)
    } else {
        paragraph(collect_inlines(node, depth))
    }
}

fn paragraph(inlines: Vec<Inline>) -> Vec<Block> {
    if inlines.is_empty() {
        Vec::new()
    } else {
        vec![Block::Paragraph { inlines }]
    }
}

/// The lines of a `pre` as one paragraph, for a signature written in one.
fn pre_lines(node: ego_tree::NodeRef<'_, Node>) -> Vec<Block> {
    let text = visible(&raw_text(node));
    let mut inlines = Vec::new();
    for (at, line) in text.trim_matches('\n').lines().enumerate() {
        if at > 0 {
            inlines.push(Inline::LineBreak);
        }
        if line == SIGNATURE_DELIMITER.trim_end() || line == SIGNATURE_DELIMITER {
            inlines.push(Inline::Text(SIGNATURE_DELIMITER.into()));
        } else if !line.trim().is_empty() {
            inlines.push(Inline::Text(line.trim().to_string()));
        }
    }
    paragraph(inlines)
}

/// The blocks of an element with block children. Text and inline elements
/// between them join one paragraph, as a browser's anonymous block does, so
/// `Keep <code>Compact</code> behind a setting.<ol>…` stays one sentence.
///
/// A `<div>` that holds only inline content is a line, as a browser lays it
/// out: Gmail writes every line of a paragraph as its own `<div>`, and
/// Outlook every line as a margin-less `<p class="MsoNormal">`. A run of
/// them is one paragraph of lines. A blank one (`<div><br></div>`,
/// `<p class="MsoNormal">&nbsp;</p>`) is the gap between paragraphs.
fn children_of(node: ego_tree::NodeRef<'_, Node>, depth: u32) -> Vec<Block> {
    let mut lines = Lines::default();
    let mut run = Vec::new();
    for child in node.children() {
        if is_inline_node(child, depth + 1) {
            push_inline(child, depth + 1, &mut run);
            continue;
        }
        lines.end_run(&mut run, depth + 1);
        if matches!(child.value(), Node::Comment(_)) && !lines.list.is_empty() {
            continue;
        }
        if lines.list_paragraph(child, depth + 1) {
            continue;
        }
        lines.flush_list(depth + 1);
        lines.child(child, depth + 1);
    }
    lines.end_run(&mut run, depth + 1);
    lines.flush_list(depth + 1);
    lines.gap();
    let mut blocks = merge_image_runs(lines.blocks);
    blocks.retain(|block| !block_is_empty(block));
    blocks
}

/// A paragraph built a line at a time.
#[derive(Default)]
struct Lines<'a> {
    blocks: Vec<Block>,
    paragraph: Vec<Inline>,
    list: ListRun<ego_tree::NodeRef<'a, Node>>,
}

impl<'a> Lines<'a> {
    fn child(&mut self, child: ego_tree::NodeRef<'a, Node>, depth: u32) {
        match line_kind(child, depth) {
            LineKind::Line(inlines) => self.line(inlines),
            LineKind::Spacer => self.gap(),
            LineKind::Nothing => {}
            LineKind::Block => {
                self.gap();
                self.blocks.extend(node_blocks(child, depth));
            }
        }
    }

    fn list_paragraph(&mut self, node: ego_tree::NodeRef<'a, Node>, depth: u32) -> bool {
        let Some(element) = node.value().as_element() else {
            return false;
        };
        if element.name() != "p" || depth >= MAX_HTML_DEPTH {
            return false;
        }
        let style = style_declarations(element);
        let level = declared_value(&style, "mso-list").and_then(|value| {
            value
                .split_ascii_whitespace()
                .find_map(|part| part.strip_prefix("level")?.parse::<u32>().ok())
                .filter(|level| (1..=9).contains(level))
        });
        let margin = list_margin(&style);
        // Use the same units for Outlook levels and the usual Word margins
        // so a regular indented paragraph can continue an Outlook item.
        let list_level = level.map_or(margin, |level| level * 48 * 16);
        let indent = Indent {
            level: list_level,
            text: if margin > 0 { margin } else { list_level },
        };
        let text = visible(&raw_text(node));
        let marker = typed_list::marker(&text);
        if level.is_some()
            && let Some((label, mut inlines)) = outlook_list_marker(node, depth, marker.as_ref())
            && strip_list_marker(&mut inlines, "")
        {
            let blocks = styled_blocks(node, element, paragraph(inlines));
            self.list_item(node, depth, indent, label, blocks);
            return true;
        }
        if let Some(marker) = marker
            .as_ref()
            .filter(|marker| marker.has_padding() || level.is_some())
        {
            let mut inlines = collect_inlines(node, depth);
            if strip_list_marker(&mut inlines, marker.token) {
                let blocks = styled_blocks(node, element, paragraph(inlines));
                self.list_item(node, depth, indent, marker.label, blocks);
                return true;
            }
        }
        if marker.is_none() && !self.list.is_empty() {
            if text.trim().is_empty() && node_blocks(node, depth).iter().all(block_is_empty) {
                // Word can put an empty paragraph between two items.
                self.list.keep_original(node);
                return true;
            }
            return self
                .list
                .continuation(indent.text, || node_blocks(node, depth), node);
        }
        false
    }

    fn list_item(
        &mut self,
        node: ego_tree::NodeRef<'a, Node>,
        depth: u32,
        indent: Indent,
        label: typed_list::Label,
        blocks: Vec<Block>,
    ) {
        if self.list.starts_new_root(indent, label) {
            self.flush_list(depth);
        }
        self.list
            .item(indent, label, indent.level > 0, blocks, node);
    }

    fn flush_list(&mut self, depth: u32) {
        match self.list.finish() {
            Ok(blocks) => {
                self.gap();
                self.blocks.extend(blocks);
            }
            Err(original) => {
                for child in original {
                    self.child(child, depth);
                }
            }
        }
    }

    fn line(&mut self, inlines: Vec<Inline>) {
        if inlines.is_empty() {
            return;
        }
        if !self.paragraph.is_empty() {
            self.paragraph.push(Inline::LineBreak);
        }
        self.paragraph.extend(inlines);
    }

    /// End the paragraph. One that is only an image is that image's block.
    fn gap(&mut self) {
        let mut inlines = std::mem::take(&mut self.paragraph);
        if inlines.is_empty() {
            return;
        }
        if let [Inline::Image { .. }] = inlines.as_slice() {
            let Some(Inline::Image { source, alt }) = inlines.pop() else {
                unreachable!("matched one image");
            };
            self.blocks.push(Block::Image { source, alt });
            return;
        }
        self.blocks.push(Block::Paragraph { inlines });
    }

    /// Text and inline elements between blocks are a line. A run that is
    /// only `<br>`s is a blank line: a paragraph gap.
    fn end_run(&mut self, run: &mut Vec<Inline>, depth: u32) {
        let mut inlines = std::mem::take(run);
        let breaks = inlines
            .iter()
            .any(|inline| matches!(inline, Inline::LineBreak));
        finish_inlines(&mut inlines);
        if inlines.is_empty() {
            if breaks {
                self.flush_list(depth);
                self.gap();
            }
            return;
        }
        self.flush_list(depth);
        self.line(inlines);
    }
}

/// Resolve the left margin from either declaration, using CSS source order
/// and priority. Store it in sixteenths of a CSS pixel for comparisons.
fn list_margin(style: &[Declaration]) -> u32 {
    let value = style
        .iter()
        .filter_map(|declaration| {
            let value = match declaration.name.as_str() {
                "margin-left" => declaration.value.as_str(),
                "margin" => match declaration
                    .value
                    .split_ascii_whitespace()
                    .collect::<Vec<_>>()[..]
                {
                    [all] => all,
                    [_, sides] | [_, sides, _] => sides,
                    [_, _, _, left] => left,
                    _ => return None,
                },
                _ => return None,
            };
            Some((declaration.important, value))
        })
        .max_by_key(|(important, _)| *important);
    let Some((_, value)) = value else { return 0 };
    for (unit, px) in [
        ("px", 1.0),
        ("pt", 4.0 / 3.0),
        ("in", 96.0),
        ("cm", 96.0 / 2.54),
        ("mm", 96.0 / 25.4),
    ] {
        if let Some(number) = value.strip_suffix(unit)
            && let Ok(number) = number.parse::<f32>()
            && number.is_finite()
        {
            return (number * px * 16.0).round() as u32;
        }
    }
    0
}

/// Outlook marks its dedicated glyph span with `mso-list:Ignore`. It can
/// be visible in the DOM or hidden inside a conditional comment. Read the
/// glyph separately before a Symbol or Courier span is styled as content.
fn outlook_list_marker(
    node: ego_tree::NodeRef<'_, Node>,
    depth: u32,
    visible_marker: Option<&typed_list::Marker<'_>>,
) -> Option<(typed_list::Label, Vec<Inline>)> {
    let mut children = node.children();
    let label = loop {
        let child = children.next()?;
        let text = match child.value() {
            Node::Text(text) if is_blank_text(text) => continue,
            Node::Comment(comment) => {
                let Some(html) = comment
                    .strip_prefix("[if !supportLists]>")
                    .and_then(|html| html.strip_suffix("<![endif]"))
                else {
                    continue;
                };
                let dom = Html::parse_fragment(html);
                raw_text(dom.tree.root())
            }
            Node::Element(element)
                if style_value(element, "mso-list").as_deref() == Some("ignore") =>
            {
                raw_text(child)
            }
            _ => return None,
        };
        let label = typed_list::marker(&text)
            .filter(|marker| marker.content.is_empty())
            .map(|marker| marker.label)
            .or_else(|| {
                visible_marker
                    .filter(|marker| marker.token == text.trim())
                    .map(|marker| marker.label)
            })?;
        break label;
    };
    let mut inlines = Vec::new();
    for child in children {
        push_inline(child, depth + 1, &mut inlines);
    }
    Some((label, inlines))
}

/// Check the displayed prefix before cutting it. Normalization can shrink
/// the original padding, and the marker and gap can cross style spans.
fn strip_list_marker(inlines: &mut Vec<Inline>, token: &str) -> bool {
    fn text_prefix<'a>(
        inlines: &'a mut [Inline],
        token: &str,
        parts: &mut Vec<&'a mut String>,
    ) -> bool {
        inlines.iter_mut().all(|inline| match inline {
            Inline::Text(text) => {
                parts.push(text);
                true
            }
            // Courier New list glyphs are styled as code before we strip
            // the marker. Inline code within the item still ends the prefix.
            Inline::Code(text)
                if text == token && parts.iter().all(|part| part.trim().is_empty()) =>
            {
                parts.push(text);
                true
            }
            Inline::Emphasis(children) | Inline::Strong(children) | Inline::Strike(children) => {
                text_prefix(children, token, parts)
            }
            Inline::Code(_) | Inline::Image { .. } | Inline::Link { .. } | Inline::LineBreak => {
                false
            }
        })
    }
    let mut parts = Vec::new();
    let all_text = text_prefix(inlines, token, &mut parts);
    let prefix: String = parts.iter().map(|text| text.as_str()).collect();
    let lead = prefix.trim_start();
    let Some(rest) = lead.strip_prefix(token) else {
        return false;
    };
    let content = rest.trim_start();
    if (!token.is_empty() && rest.len() == content.len()) || (all_text && content.is_empty()) {
        return false;
    }
    let mut remove = prefix.len() - content.len();
    for part in parts {
        let take = remove.min(part.len());
        part.drain(..take);
        remove -= take;
        if remove == 0 {
            break;
        }
    }
    finish_inlines(inlines);
    !inlines.is_empty()
}

enum LineKind {
    Line(Vec<Inline>),
    Spacer,
    Nothing,
    Block,
}

/// How a block-level child joins the lines around it.
fn line_kind(node: ego_tree::NodeRef<'_, Node>, depth: u32) -> LineKind {
    let Some(element) = node.value().as_element() else {
        return LineKind::Block;
    };
    if depth >= MAX_HTML_DEPTH {
        return LineKind::Block;
    }
    let name = element.name();
    if !matches!(name, "div" | "p")
        || crate::history::marker(element).is_some()
        || has_block_child(node, depth)
    {
        return LineKind::Block;
    }
    let inlines = collect_inlines(node, depth);
    let blank = inlines.iter().all(inline_is_blank);
    if blank {
        return if has_break_or_nbsp(node, depth) {
            LineKind::Spacer
        } else if name == "div" {
            LineKind::Nothing
        } else {
            LineKind::Block
        };
    }
    let mso = element
        .classes()
        .any(|class| class.eq_ignore_ascii_case("MsoNormal"));
    if (name == "p" && !mso)
        || is_fine_print(element)
        || is_mono(element)
        || is_bold(element)
        || heading_level(node).is_some()
    {
        return LineKind::Block;
    }
    LineKind::Line(inlines)
}

/// `<br>` or `&nbsp;` somewhere inside: a blank line that takes room.
fn has_break_or_nbsp(node: ego_tree::NodeRef<'_, Node>, depth: u32) -> bool {
    if depth >= MAX_HTML_DEPTH {
        return false;
    }
    node.children().any(|child| match child.value() {
        Node::Text(text) => text.contains('\u{a0}'),
        Node::Element(element) if element.name() == "br" => true,
        Node::Element(_) => has_break_or_nbsp(child, depth + 1),
        _ => false,
    })
}

/// Blocked remote images next to each other (a logo over a banner, a row
/// of social icons each in its own cell) join one paragraph, so the painter
/// draws them as one `Images blocked · …` line.
fn merge_image_runs(blocks: Vec<Block>) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::with_capacity(blocks.len());
    let mut run: Vec<Inline> = Vec::new();
    let mut count = 0usize;
    let mut first: Option<Block> = None;
    let flush = |out: &mut Vec<Block>,
                 run: &mut Vec<Inline>,
                 count: &mut usize,
                 first: &mut Option<Block>| {
        match *count {
            0 => {}
            1 => out.extend(first.take()),
            _ => out.push(Block::Paragraph {
                inlines: std::mem::take(run),
            }),
        }
        run.clear();
        *count = 0;
        *first = None;
    };
    for block in blocks {
        let inlines = match &block {
            Block::Image {
                source: source @ ImageSource::Remote { .. },
                alt,
            } => Some(vec![Inline::Image {
                source: source.clone(),
                alt: alt.clone(),
            }]),
            Block::Paragraph { inlines } if is_image_row(inlines) => Some(inlines.clone()),
            _ => None,
        };
        match inlines {
            Some(inlines) => {
                if !run.is_empty() {
                    run.push(Inline::Text(" ".into()));
                }
                run.extend(inlines);
                count += 1;
                if first.is_none() {
                    first = Some(block);
                }
            }
            None => {
                flush(&mut out, &mut run, &mut count, &mut first);
                out.push(block);
            }
        }
    }
    flush(&mut out, &mut run, &mut count, &mut first);
    out
}

/// Only remote images, maybe linked, with nothing but space between them.
pub(crate) fn is_image_row(inlines: &[Inline]) -> bool {
    fn walk(inlines: &[Inline], images: &mut usize) -> bool {
        inlines.iter().all(|inline| match inline {
            Inline::Image {
                source: ImageSource::Remote { .. },
                ..
            } => {
                *images += 1;
                true
            }
            Inline::Link { children, .. } => walk(children, images),
            Inline::Text(text) => is_blank_text(text),
            Inline::LineBreak => true,
            _ => false,
        })
    }
    let mut images = 0;
    walk(inlines, &mut images) && images > 0
}

/// Only repeated quote/answer pairs establish an inline reply. HTML mail
/// can put the answer on the next line or in a separate paragraph.
fn inline_reply_questions(blocks: &[Block]) -> Vec<(usize, usize)> {
    let mut questions = Vec::new();
    let mut previous_quote = None;
    for (block_at, block) in blocks.iter().enumerate() {
        let Block::Paragraph { inlines } = block else {
            if !block_is_empty(block) {
                previous_quote = None;
            }
            continue;
        };
        let mut remaining = inlines.as_slice();
        for (line_at, line) in inlines
            .split_inclusive(|inline| matches!(inline, Inline::LineBreak))
            .enumerate()
        {
            if quote_mark(line).is_some() {
                previous_quote = Some((block_at, line_at));
            } else if !line.iter().all(inline_is_blank)
                && let Some(question) = previous_quote.take()
            {
                // Read the whole unquoted run for disclaimers that wrap.
                let reply_len = remaining
                    .split_inclusive(|inline| matches!(inline, Inline::LineBreak))
                    .take_while(|line| quote_mark(line).is_none())
                    .map(<[_]>::len)
                    .sum();
                if crate::history::is_inline_reply(&remaining[..reply_len]) {
                    questions.push(question);
                }
            }
            remaining = &remaining[line.len()..];
        }
    }
    if questions.len() < 2 {
        questions.clear();
    }
    questions
}

/// Lines quoted with `>` in mail written as lines and `<br>`s, as plain
/// text clients and some webmail reply: a run of them is a quote, and
/// `>>` a quote inside it. One `>` line on its own is the sender's text
/// unless a client attribution introduces it.
/// `nested`: inside a quote this pass made, where one `>` line is a
/// quote too.
/// `mark_single_line`: context extraction removes single quoted lines
/// and has no use for nested quote levels.
fn quote_lines(blocks: Vec<Block>, nested: bool, mark_single_line: bool) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::with_capacity(blocks.len());
    let questions = if nested || mark_single_line {
        Vec::new()
    } else {
        inline_reply_questions(&blocks)
    };
    let mut questions = questions.into_iter().peekable();
    // The last block out is a quote this pass made, which the next
    // paragraph's quoted lines continue.
    let mut open_quote = false;
    let mut after_attribution = false;
    for (block_at, block) in blocks.into_iter().enumerate() {
        let Block::Paragraph { inlines } = block else {
            open_quote = false;
            after_attribution = false;
            out.push(block);
            continue;
        };
        let lines: Vec<&[Inline]> = inlines
            .split(|inline| matches!(inline, Inline::LineBreak))
            .collect();
        let markers: Vec<bool> = lines
            .iter()
            .map(|line| quote_mark(line).is_some())
            .collect();
        let ends_with_attribution = |at: usize| {
            let last = inlines_plain(lines[at]);
            crate::history::is_attribution_line(&last)
                || (at > 0
                    && crate::history::is_attribution_line(&format!(
                        "{} {}",
                        inlines_plain(lines[at - 1]),
                        last
                    )))
        };
        let marked = if mark_single_line || nested {
            markers
        } else {
            markers
                .iter()
                .enumerate()
                .map(|(at, marker)| {
                    if !marker {
                        return false;
                    }
                    let introduced = if at == 0 {
                        after_attribution || open_quote
                    } else {
                        markers[at - 1] || ends_with_attribution(at - 1)
                    };
                    let next_quote = markers.get(at + 1) == Some(&true);
                    let answered = questions.next_if_eq(&(block_at, at)).is_some();
                    introduced || next_quote || answered
                })
                .collect()
        };
        if !marked.iter().any(|marked| *marked) {
            after_attribution = ends_with_attribution(lines.len() - 1);
            open_quote = false;
            out.push(Block::Paragraph { inlines });
            continue;
        }
        let mut at = 0;
        while at < lines.len() {
            let start = at;
            let quoted = marked[at];
            while at < lines.len() && marked[at] == quoted {
                at += 1;
            }
            let run = &lines[start..at];
            if quoted {
                let inner =
                    lines_to_paragraphs(run.iter().map(|line| strip_quote_mark(line)).collect());
                let inner = if mark_single_line {
                    inner
                } else {
                    quote_lines(inner, true, false)
                };
                match out.last_mut() {
                    Some(Block::Quote { blocks }) if open_quote => blocks.extend(inner),
                    _ => out.push(Block::Quote { blocks: inner }),
                }
                open_quote = true;
            } else {
                let mut paragraph = Vec::new();
                for (index, line) in run.iter().enumerate() {
                    if index > 0 {
                        paragraph.push(Inline::LineBreak);
                    }
                    paragraph.extend_from_slice(line);
                }
                out.push(Block::Paragraph { inlines: paragraph });
                open_quote = false;
            }
        }
        after_attribution = !marked[marked.len() - 1] && ends_with_attribution(lines.len() - 1);
    }
    out
}

/// Where a line's `>` mark is: the first inline is text that starts with it.
fn quote_mark(line: &[Inline]) -> Option<()> {
    match line.first() {
        Some(Inline::Text(text)) if crate::plain_history::is_quote_line(text) => Some(()),
        _ => None,
    }
}

/// The line without its first `>` and the space after it.
fn strip_quote_mark(line: &[Inline]) -> Vec<Inline> {
    let mut out = line.to_vec();
    if let Some(Inline::Text(text)) = out.first_mut() {
        let rest = text.trim_start().strip_prefix('>').unwrap_or(text);
        *text = rest.strip_prefix(' ').unwrap_or(rest).to_string();
        if text.is_empty() {
            out.remove(0);
        }
    }
    out
}

/// Lines into paragraphs, a blank line between two.
fn lines_to_paragraphs(lines: Vec<Vec<Inline>>) -> Vec<Block> {
    let mut out = Vec::new();
    let mut current: Vec<Inline> = Vec::new();
    for line in lines {
        let blank = line.iter().all(|inline| match inline {
            Inline::Text(text) => text.trim().is_empty(),
            _ => false,
        });
        if blank {
            if !current.is_empty() {
                out.push(Block::Paragraph {
                    inlines: std::mem::take(&mut current),
                });
            }
            continue;
        }
        if !current.is_empty() {
            current.push(Inline::LineBreak);
        }
        current.extend(line);
    }
    if !current.is_empty() {
        out.push(Block::Paragraph { inlines: current });
    }
    out
}

/// Drop a blocked image whose `Image blocked` line would only repeat what
/// the reader sees anyway: a logo named for the sender (`alt="Bayline
/// Ferries"` in mail from Bayline Ferries), or a banner whose alt text
/// starts with the heading right under it.
pub(crate) fn drop_named_images(document: &mut StyledDocument, sender: &str) {
    let normal = |text: &str| {
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    let sender = normal(sender);
    let blocks = std::mem::take(&mut document.blocks);
    let mut out = Vec::with_capacity(blocks.len());
    for (at, block) in blocks.iter().enumerate() {
        let redundant = lone_remote_alt(block).is_some_and(|alt| {
            let alt = normal(alt);
            if alt.is_empty() {
                return false;
            }
            let heading = blocks[at + 1..]
                .iter()
                .find(|next| !block_is_empty(next))
                .and_then(|next| match next {
                    Block::Heading { inlines, .. } => Some(normal(&inlines_plain(inlines))),
                    _ => None,
                });
            (!sender.is_empty() && alt == sender)
                || heading.is_some_and(|heading| !heading.is_empty() && alt.starts_with(&heading))
        });
        if !redundant {
            out.push(block.clone());
        }
    }
    document.blocks = out;
}

/// The alt text of a block that is one remote image, linked or not.
fn lone_remote_alt(block: &Block) -> Option<&str> {
    fn inline(inline: &Inline) -> Option<&str> {
        match inline {
            Inline::Image {
                source: ImageSource::Remote { .. },
                alt,
            } => Some(alt),
            Inline::Link { children, .. } => match children.as_slice() {
                [only] => inline_alt(only),
                _ => None,
            },
            _ => None,
        }
    }
    match block {
        Block::Image {
            source: ImageSource::Remote { .. },
            alt,
        } => Some(alt),
        Block::Paragraph { inlines } => match inlines.as_slice() {
            [only] => inline(only),
            _ => None,
        },
        _ => None,
    }
}

fn inline_alt(inline: &Inline) -> Option<&str> {
    match inline {
        Inline::Image {
            source: ImageSource::Remote { .. },
            alt,
        } => Some(alt),
        _ => None,
    }
}

/// A paragraph with an empty line in it (`<br><br>`) is two paragraphs.
fn split_blank_lines(blocks: Vec<Block>) -> Vec<Block> {
    let mut out = Vec::with_capacity(blocks.len());
    for block in blocks {
        match block {
            Block::Paragraph { inlines } => {
                let mut current: Vec<Inline> = Vec::new();
                let mut breaks = 0usize;
                for inline in lift_line_breaks(inlines) {
                    match inline {
                        Inline::LineBreak => breaks += 1,
                        other if breaks > 0 && inline_is_blank(&other) => {}
                        other => {
                            if breaks >= 2 && !current.is_empty() {
                                out.push(Block::Paragraph {
                                    inlines: std::mem::take(&mut current),
                                });
                            } else if breaks == 1 && !current.is_empty() {
                                current.push(Inline::LineBreak);
                            }
                            breaks = 0;
                            current.push(other);
                        }
                    }
                }
                if !current.is_empty() {
                    out.push(Block::Paragraph { inlines: current });
                }
            }
            Block::Quote { blocks } => out.push(Block::Quote {
                blocks: split_blank_lines(blocks),
            }),
            Block::Small { blocks } => out.push(Block::Small {
                blocks: split_blank_lines(blocks),
            }),
            Block::ReplyHeader { blocks } => out.push(Block::ReplyHeader {
                blocks: split_blank_lines(blocks),
            }),
            Block::List {
                ordered,
                start,
                style,
                items,
            } => out.push(Block::List {
                ordered,
                start,
                style,
                items: items
                    .into_iter()
                    .map(|item| ListItem {
                        blocks: split_blank_lines(item.blocks),
                    })
                    .collect(),
            }),
            other => out.push(other),
        }
    }
    out
}

/// A break in a styled span still ends the line. Split the style at each
/// break so the paragraph pass can see consecutive breaks across spans.
fn lift_line_breaks(inlines: Vec<Inline>) -> Vec<Inline> {
    fn lift(out: &mut Vec<Inline>, children: Vec<Inline>, wrap: impl Fn(Vec<Inline>) -> Inline) {
        let mut run = Vec::new();
        for inline in lift_line_breaks(children) {
            if matches!(inline, Inline::LineBreak) {
                if !run.is_empty() {
                    out.push(wrap(std::mem::take(&mut run)));
                }
                out.push(inline);
            } else {
                run.push(inline);
            }
        }
        if !run.is_empty() {
            out.push(wrap(run));
        }
    }

    let mut out = Vec::with_capacity(inlines.len());
    for inline in inlines {
        match inline {
            Inline::Emphasis(children) => lift(&mut out, children, Inline::Emphasis),
            Inline::Strong(children) => lift(&mut out, children, Inline::Strong),
            Inline::Strike(children) => lift(&mut out, children, Inline::Strike),
            Inline::Link { href, children } => lift(&mut out, children, |children| Inline::Link {
                href: href.clone(),
                children,
            }),
            other => out.push(other),
        }
    }
    out
}

/// Text, or an element that lays out inline and holds no block.
pub(crate) fn is_inline_node(node: ego_tree::NodeRef<'_, Node>, depth: u32) -> bool {
    if depth >= MAX_HTML_DEPTH {
        return false;
    }
    match node.value() {
        Node::Text(_) => true,
        Node::Element(element) => {
            let name = element.name();
            if is_block_tag(name)
                || matches!(
                    name,
                    "iframe" | "object" | "noscript" | "svg" | "html" | "body" | "head"
                )
            {
                return false;
            }
            if crate::history::marker(element).is_some() || is_fine_print(element) {
                return false;
            }
            !has_block_child(node, depth)
        }
        _ => false,
    }
}
fn list_block(node: ego_tree::NodeRef<'_, Node>, ordered: bool, depth: u32) -> Block {
    let mut items = Vec::new();
    for child in node.children() {
        let Some(element) = child.value().as_element() else {
            continue;
        };
        if element.name() != "li" {
            continue;
        }
        let blocks = if has_block_child(child, depth + 1) {
            children_of(child, depth + 1)
        } else {
            paragraph(collect_inlines(child, depth + 1))
        };
        if !blocks.is_empty() {
            items.push(ListItem { blocks });
        }
    }
    let element = node.value().as_element();
    let start: u64 = element
        .and_then(|element| element.attr("start"))
        .and_then(|start| start.trim().parse().ok())
        .unwrap_or(1);
    let style = match element.and_then(|element| element.attr("type")) {
        Some("a") => ListLabelStyle::LowerAlpha,
        Some("A") => ListLabelStyle::UpperAlpha,
        Some("i") => ListLabelStyle::LowerRoman,
        Some("I") => ListLabelStyle::UpperRoman,
        _ => ListLabelStyle::Decimal,
    };
    let start = if style == ListLabelStyle::Decimal {
        start
    } else {
        start.max(1)
    };
    Block::List {
        ordered,
        start,
        style,
        items,
    }
}

/// One table cell: its blocks, the alignment it sets, and whether it is
/// a `<th>`.
struct Cell {
    blocks: Vec<Block>,
    align: Option<Align>,
    header: bool,
    quote_position: Option<crate::QuoteCellPosition>,
}

/// A data table stays a table. A layout table (`role="presentation"`, or
/// one with tables inside) is read row by row, its cells kept apart; but
/// one with no tables inside and at least two rows of two or more short
/// cells (a receipt's items and prices) reads as the data it is.
fn table_blocks(node: ego_tree::NodeRef<'_, Node>, depth: u32) -> Vec<Block> {
    let source = table_row_nodes(node, depth);
    // Only the composer parses quote fragments. In received HTML, table
    // attributes do not opt ordinary mail into quote layout.
    let is_quote = node
        .value()
        .as_element()
        .is_some_and(|element| element.attr("data-fell-quote").is_some())
        && node
            .ancestors()
            .last()
            .is_some_and(|root| matches!(root.value(), Node::Fragment));
    let mut rows = table_cells(&source, depth);
    if rows.is_empty() {
        return children_of(node, depth);
    }
    if is_quote {
        return crate::quote::source_grid(&source, false).map_or_else(
            || merge_image_runs(linearize(rows)),
            |grid| quoted_table(grid, depth),
        );
    }
    if !table_is_data(node, depth, &rows) {
        return merge_image_runs(linearize(rows));
    }
    let quote_columns = crate::quote::source_grid(&source, true).map_or(0, |grid| {
        let positions: std::collections::HashMap<_, _> = grid
            .cells()
            .map(|cell| (cell.value.id(), cell.position))
            .collect();
        let source_cells = source
            .iter()
            .copied()
            .map(row_cell_nodes)
            .filter(|cells| cells.clone().next().is_some());
        for (row, source_cells) in rows.iter_mut().zip(source_cells) {
            for (cell, node) in row.iter_mut().zip(source_cells) {
                cell.quote_position = positions.get(&node.id()).copied();
            }
        }
        grid.columns()
    });
    data_table(rows, false, Some((quote_columns, false)))
}

pub(crate) fn table_row_nodes(
    node: ego_tree::NodeRef<'_, Node>,
    depth: u32,
) -> Vec<ego_tree::NodeRef<'_, Node>> {
    let mut rows = Vec::new();
    table_rows(node, true, depth, &mut rows);
    rows
}

fn table_cells(rows: &[ego_tree::NodeRef<'_, Node>], depth: u32) -> Vec<Vec<Cell>> {
    rows.iter()
        .map(|&row| {
            row_cell_nodes(row)
                .map(|cell| parse_cell(cell, depth + 1))
                .collect::<Vec<_>>()
        })
        .filter(|row| !row.is_empty())
        .collect()
}

fn table_is_data(node: ego_tree::NodeRef<'_, Node>, depth: u32, rows: &[Vec<Cell>]) -> bool {
    let presentation = node.value().as_element().is_some_and(|element| {
        element.attr("role").is_some_and(|role| {
            role.eq_ignore_ascii_case("presentation") || role.eq_ignore_ascii_case("none")
        })
    });
    filled_columns(rows) >= 2
        && table_count(node, depth) <= 1
        && (!presentation || reads_as_data(rows))
}

pub(crate) fn source_table_is_data(
    node: ego_tree::NodeRef<'_, Node>,
    rows: &[ego_tree::NodeRef<'_, Node>],
    depth: u32,
) -> bool {
    table_is_data(node, depth, &table_cells(rows, depth))
}

fn quoted_table(grid: crate::QuoteTable<ego_tree::NodeRef<'_, Node>>, depth: u32) -> Vec<Block> {
    use crate::QuoteTableSlot::{Cell as Anchor, Covered, Empty};
    let columns = grid.columns();
    let has_rowspan = grid.cells().any(|cell| cell.position.rowspan() > 1);
    let rows = grid
        .slots()
        .into_iter()
        .map(|row| {
            let header = row.iter().all(|slot| match slot {
                Anchor(cell) => cell.value.value().as_element().unwrap().name() == "th",
                _ => true,
            });
            row.into_iter()
                .map(|slot| match slot {
                    Anchor(cell) => Cell {
                        quote_position: Some(cell.position),
                        ..parse_cell(cell.value, depth + 1)
                    },
                    Covered(cell) => Cell {
                        blocks: Vec::new(),
                        align: None,
                        header,
                        quote_position: Some(cell.position),
                    },
                    Empty => Cell {
                        blocks: Vec::new(),
                        align: None,
                        header,
                        quote_position: None,
                    },
                })
                .collect()
        })
        .collect();
    data_table(rows, true, has_rowspan.then_some((columns, true)))
}

/// Columns with something in them. A one-column table (an Outlook
/// signature, a boxed note) is text, not data.
fn filled_columns(rows: &[Vec<Cell>]) -> usize {
    let mut filled: Vec<bool> = Vec::new();
    for row in rows {
        for (column, cell) in row.iter().enumerate() {
            if filled.len() <= column {
                filled.resize(column + 1, false);
            }
            filled[column] |= !cell.blocks.is_empty();
        }
    }
    filled.into_iter().filter(|filled| *filled).count()
}

/// The `<tr>`s of this table, not of tables inside it.
fn table_rows<'a>(
    node: ego_tree::NodeRef<'a, Node>,
    root: bool,
    depth: u32,
    out: &mut Vec<ego_tree::NodeRef<'a, Node>>,
) {
    if depth >= MAX_HTML_DEPTH {
        return;
    }
    for child in node.children() {
        let Some(element) = child.value().as_element() else {
            continue;
        };
        match element.name() {
            "table" if !root => continue,
            "table" => {}
            "tr" => out.push(child),
            "td" | "th" => continue,
            _ => table_rows(child, false, depth + 1, out),
        }
    }
}

/// At least two rows with two or more short cells, and no long cell.
fn reads_as_data(rows: &[Vec<Cell>]) -> bool {
    let mut data_rows = 0;
    for row in rows {
        let filled: Vec<&Cell> = row.iter().filter(|cell| !cell.blocks.is_empty()).collect();
        if !filled.iter().all(|cell| short_cell(&cell.blocks)) {
            return false;
        }
        if filled.len() >= 2 {
            data_rows += 1;
        }
    }
    data_rows >= 2
}

fn short_cell(blocks: &[Block]) -> bool {
    match blocks {
        [Block::Paragraph { inlines }] => {
            !inlines
                .iter()
                .any(|inline| matches!(inline, Inline::LineBreak))
                && inlines_plain(inlines).chars().count() <= 60
        }
        _ => false,
    }
}

/// A layout table's rows, top to bottom. A row of one-line cells is one
/// line with the cells apart (`Logo · View online`), so no two cells run
/// together; cells holding more keep their blocks, one cell after another.
fn linearize(rows: Vec<Vec<Cell>>) -> Vec<Block> {
    let mut blocks = Vec::new();
    for row in rows {
        let cells: Vec<Vec<Block>> = row
            .into_iter()
            .map(|cell| cell.blocks)
            .filter(|blocks| !blocks.is_empty())
            .collect();
        if cells.len() >= 2 && cells.iter().all(|cell| one_line_cell(cell)) {
            let mut inlines = Vec::new();
            let mut previous_image = false;
            for cell in cells {
                let (cell_inlines, image) = match cell.into_iter().next() {
                    Some(Block::Paragraph { inlines }) => {
                        let image = is_image_row(&inlines);
                        (inlines, image)
                    }
                    Some(Block::Image { source, alt }) => {
                        let image = matches!(source, ImageSource::Remote { .. });
                        (vec![Inline::Image { source, alt }], image)
                    }
                    _ => continue,
                };
                if !inlines.is_empty() {
                    // Images side by side are one blocked line; text cells
                    // read as items of a row.
                    let gap = if image && previous_image {
                        " "
                    } else {
                        " \u{b7} "
                    };
                    inlines.push(Inline::Text(gap.into()));
                }
                inlines.extend(cell_inlines);
                previous_image = image;
            }
            blocks.push(Block::Paragraph { inlines });
        } else {
            for cell in cells {
                blocks.extend(cell);
            }
        }
    }
    blocks
}

fn one_line_cell(blocks: &[Block]) -> bool {
    match blocks {
        [Block::Paragraph { inlines }] => !inlines
            .iter()
            .any(|inline| matches!(inline, Inline::LineBreak)),
        [Block::Image { .. }] => true,
        _ => false,
    }
}

fn received_table_layout<'a>(
    rows: impl Iterator<Item = &'a Vec<Cell>>,
    filled: &[bool],
    columns: usize,
) -> Option<crate::ReceivedTableLayout> {
    if columns < 2 {
        return None;
    }
    let mut align = vec![None; columns];
    let mut starts = vec![false; columns];
    let rows: Vec<_> = rows.collect();
    let title_before_header = rows.first().is_some_and(|row| {
        matches!(row.as_slice(), [cell] if cell.header && cell.quote_position.is_some_and(|position| position.colspan() > 1))
    }) && rows.get(1).is_some_and(|row| row.len() > 1 && row.iter().all(|cell| cell.header));
    let mut slots = vec![vec![None; columns]; rows.len()];
    let mut displaced = false;
    for (row, cells) in rows.into_iter().enumerate() {
        for (index, (cell, _)) in cells
            .iter()
            .zip(filled)
            .filter(|(_, filled)| **filled)
            .enumerate()
        {
            let Some(position) = cell.quote_position else {
                if cell.blocks.is_empty() {
                    continue;
                }
                return None;
            };
            // The quote grid can preserve empty or decorative columns the
            // reader doesn't paint. Keep the old shape when those diverge.
            if row != position.row() {
                return None;
            }
            let column = position.column();
            starts[column] = true;
            displaced |= !cell.blocks.is_empty() && index != column;
            align[column] = align[column].or(cell.align);
            for coverage in slots.get_mut(row..row + position.rowspan())? {
                coverage[column..column + position.colspan()].fill(Some((row, index)));
            }
        }
    }
    (displaced && starts.iter().all(|started| *started)).then(|| crate::ReceivedTableLayout {
        align: align.into_iter().map(Option::unwrap_or_default).collect(),
        title_before_header,
        slots,
    })
}

/// Rows as a table. Each column takes the first alignment a cell in it
/// sets, and a column with nothing in any row is dropped.
fn data_table(
    rows: Vec<Vec<Cell>>,
    keep_empty_columns: bool,
    quote_layout: Option<(usize, bool)>,
) -> Vec<Block> {
    let mut header: Vec<Cell> = Vec::new();
    let mut body: Vec<Vec<Cell>> = Vec::new();
    for row in rows {
        let all_header = row.iter().all(|cell| cell.header);
        if all_header && header.is_empty() && body.is_empty() {
            header = row;
        } else {
            body.push(row);
        }
    }
    let columns = body
        .iter()
        .map(Vec::len)
        .chain(std::iter::once(header.len()))
        .max()
        .unwrap_or(0);
    let mut align = vec![None; columns];
    let mut filled = vec![keep_empty_columns; columns];
    for row in std::iter::once(&header).chain(body.iter()) {
        for (column, cell) in row.iter().enumerate() {
            if align[column].is_none() {
                align[column] = cell.align;
            }
            filled[column] |= !cell.blocks.is_empty();
        }
    }
    let keep = |row: Vec<Cell>| -> Vec<Vec<Block>> {
        row.into_iter()
            .enumerate()
            .filter(|(column, _)| filled[*column])
            .map(|(_, cell)| cell.blocks)
            .collect()
    };
    let has_header = filled.iter().take(header.len()).any(|&filled| filled);
    let source_rows = has_header.then_some(&header).into_iter().chain(&body);
    let quote = quote_layout.map(|(columns, preview)| crate::QuoteTableLayout {
        preview,
        columns,
        reader: if preview {
            None
        } else {
            received_table_layout(source_rows.clone(), &filled, columns)
        },
        rows: source_rows
            .map(|row| {
                row.iter()
                    .zip(&filled)
                    .filter(|(_, filled)| **filled)
                    .map(|(cell, _)| cell.quote_position)
                    .collect()
            })
            .collect(),
    });
    let align = align
        .into_iter()
        .zip(&filled)
        .filter(|(_, filled)| **filled)
        .map(|(align, _)| align.unwrap_or_default())
        .collect();
    let header = keep(header);
    let rows: Vec<Vec<Vec<Block>>> = body.into_iter().map(keep).collect();
    if header.is_empty() && rows.iter().all(Vec::is_empty) {
        return Vec::new();
    }
    vec![Block::Table {
        header,
        rows,
        align,
        quote,
    }]
}

fn cell_align(element: &scraper::node::Element) -> Option<Align> {
    let styled = style_value(element, "text-align");
    let value = styled.or_else(|| {
        element
            .attr("align")
            .map(|value| value.trim().to_ascii_lowercase())
    })?;
    match value.as_str() {
        "left" | "start" | "justify" => Some(Align::Start),
        "center" | "middle" => Some(Align::Center),
        "right" | "end" => Some(Align::End),
        _ => None,
    }
}

pub(crate) fn row_cell_nodes(
    row: ego_tree::NodeRef<'_, Node>,
) -> impl Iterator<Item = ego_tree::NodeRef<'_, Node>> + Clone {
    row.children().filter(|cell| {
        cell.value()
            .as_element()
            .is_some_and(|element| matches!(element.name(), "td" | "th"))
    })
}

fn parse_cell(cell: ego_tree::NodeRef<'_, Node>, depth: u32) -> Cell {
    let element = cell.value().as_element().expect("table cell");
    Cell {
        blocks: styled_blocks(cell, element, cell_blocks(cell, depth)),
        align: cell_align(element),
        header: element.name() == "th",
        quote_position: None,
    }
}

/// A cell keeps its paragraphs, lists, and quotes. Inlines are only for a cell
/// that has no block children, where a `<br>` is still a line break.
fn cell_blocks(cell: ego_tree::NodeRef<'_, Node>, depth: u32) -> Vec<Block> {
    let blocks = if has_block_child(cell, depth) {
        children_of(cell, depth)
    } else {
        paragraph(collect_inlines(cell, depth))
    };
    blocks
        .into_iter()
        .filter(|block| !block_is_empty(block))
        .collect()
}

fn table_count(node: ego_tree::NodeRef<'_, Node>, depth: u32) -> usize {
    let here = node
        .value()
        .as_element()
        .is_some_and(|element| element.name() == "table") as usize;
    if depth >= MAX_HTML_DEPTH {
        return here;
    }
    here + node
        .children()
        .map(|child| table_count(child, depth + 1))
        .sum::<usize>()
}

fn has_block_child(node: ego_tree::NodeRef<'_, Node>, depth: u32) -> bool {
    if depth >= MAX_HTML_DEPTH {
        return false;
    }
    // Fine print and history containers are blocks of their own, so a row
    // of plain cells does not swallow them into one line of inlines.
    node.children().any(|child| {
        child.value().as_element().is_some_and(|element| {
            is_block_tag(element.name())
                || is_fine_print(element)
                || crate::history::marker(element).is_some()
        }) || has_block_child(child, depth + 1)
    })
}

fn is_block_tag(name: &str) -> bool {
    matches!(
        name,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "div"
            | "dl"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hr"
            | "li"
            | "main"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "table"
            | "ul"
            | "tr"
            | "center"
    )
}

/// A block's inlines, with spaces collapsed as a browser lays them out.
fn collect_inlines(node: ego_tree::NodeRef<'_, Node>, depth: u32) -> Vec<Inline> {
    let mut out = inline_children(node, depth);
    finish_inlines(&mut out);
    out
}

/// An inline element's children as they are: spaces at its edges belong
/// to the sentence around it (`foo<b> bar</b>`).
fn inline_children(node: ego_tree::NodeRef<'_, Node>, depth: u32) -> Vec<Inline> {
    let mut out = Vec::new();
    let mut after_block = false;
    for child in node.children() {
        let block = child.value().as_element().is_some_and(|element| {
            is_block_tag(element.name())
                || style_value(element, "display").as_deref() == Some("block")
        });
        let previous = out.len();
        push_inline(child, depth + 1, &mut out);
        if out.len() > previous {
            if previous > 0 && (block || after_block) {
                out.insert(previous, Inline::Text(" ".into()));
            }
            after_block = block;
        }
    }
    out
}

fn push_inline(node: ego_tree::NodeRef<'_, Node>, depth: u32, out: &mut Vec<Inline>) {
    if depth >= MAX_HTML_DEPTH {
        let text = normalize_ws(&raw_text(node));
        let text = text.trim_matches(is_ascii_html_ws);
        if !text.is_empty() {
            out.push(Inline::Text(text.to_string()));
        }
        return;
    }
    match node.value() {
        Node::Text(text) if is_signature_delimiter(text.deref()) => {
            out.push(Inline::Text(SIGNATURE_DELIMITER.to_string()));
        }
        Node::Text(text) => {
            let text = normalize_ws(text.deref());
            if !text.is_empty() {
                out.push(Inline::Text(text));
            }
        }
        Node::Element(element) => match element.name() {
            "script" | "style" | "input" | "button" | "textarea" | "head" | "meta" | "link"
            | "title" | "embed" => {}
            "img" if is_tracking_pixel(element) || is_decorative(element) => {}
            "br" => out.push(Inline::LineBreak),
            "a" => out.push(Inline::Link {
                href: safe_href(element.attr("href").unwrap_or("")),
                children: inline_children(node, depth),
            }),
            "em" | "i" => out.push(Inline::Emphasis(inline_children(node, depth))),
            "strong" | "b" => out.push(Inline::Strong(inline_children(node, depth))),
            "s" | "del" | "strike" => out.push(Inline::Strike(inline_children(node, depth))),
            "code" | "tt" | "kbd" | "samp" => push_code(node, out),
            "img" => out.push(image_inline(element)),
            _ if is_mono(element) => push_code(node, out),
            _ => {
                let mut children = inline_children(node, depth);
                if is_strike(element) {
                    children = vec![Inline::Strike(children)];
                }
                if is_italic(element) {
                    children = vec![Inline::Emphasis(children)];
                }
                if is_bold(element) {
                    children = vec![Inline::Strong(children)];
                }
                out.extend(children);
            }
        },
        _ => {}
    }
}

fn push_code(node: ego_tree::NodeRef<'_, Node>, out: &mut Vec<Inline>) {
    let code = visible(&raw_text(node));
    let code = code.trim();
    if !code.is_empty() {
        out.push(Inline::Code(code.to_string()));
    }
}

/// Collapse spaces as a browser does: one space between words whatever
/// element each sits in, none at a block's edges or either side of a
/// `<br>`. The `-- ` signature delimiter keeps its space. Empty text and
/// empty wrappers go, and so do `<br>`s at the start or end.
pub(crate) fn finish_inlines(inlines: &mut Vec<Inline>) {
    fn forward(inlines: &mut [Inline], drop: &mut bool) {
        for inline in inlines {
            match inline {
                Inline::Text(text) if text == SIGNATURE_DELIMITER => *drop = true,
                Inline::Text(text) => {
                    if *drop {
                        let trimmed = text.trim_start_matches(' ');
                        if trimmed.len() != text.len() {
                            *text = trimmed.to_string();
                        }
                    }
                    if !text.is_empty() {
                        *drop = text.ends_with(' ');
                    }
                }
                Inline::LineBreak => *drop = true,
                Inline::Code(_) | Inline::Image { .. } => *drop = false,
                Inline::Emphasis(children)
                | Inline::Strong(children)
                | Inline::Strike(children)
                | Inline::Link { children, .. } => forward(children, drop),
            }
        }
    }
    fn backward(inlines: &mut [Inline], drop: &mut bool) {
        for inline in inlines.iter_mut().rev() {
            match inline {
                Inline::Text(text) if text == SIGNATURE_DELIMITER => *drop = false,
                Inline::Text(text) => {
                    if *drop {
                        let trimmed = text.trim_end_matches(' ');
                        if trimmed.len() != text.len() {
                            *text = trimmed.to_string();
                        }
                    }
                    if !text.is_empty() {
                        *drop = false;
                    }
                }
                Inline::LineBreak => *drop = true,
                Inline::Code(_) | Inline::Image { .. } => *drop = false,
                Inline::Emphasis(children)
                | Inline::Strong(children)
                | Inline::Strike(children)
                | Inline::Link { children, .. } => backward(children, drop),
            }
        }
    }
    fn prune(inlines: &mut Vec<Inline>) {
        inlines.retain_mut(|inline| match inline {
            Inline::Text(text) | Inline::Code(text) => !text.is_empty(),
            Inline::Emphasis(children)
            | Inline::Strong(children)
            | Inline::Strike(children)
            | Inline::Link { children, .. } => {
                prune(children);
                !children.is_empty()
            }
            Inline::Image { .. } | Inline::LineBreak => true,
        });
    }
    forward(inlines, &mut true);
    backward(inlines, &mut true);
    prune(inlines);
    while matches!(inlines.first(), Some(Inline::LineBreak)) {
        inlines.remove(0);
    }
    while matches!(inlines.last(), Some(Inline::LineBreak)) {
        inlines.pop();
    }
}

fn image_block(element: &scraper::node::Element) -> Block {
    let inline = image_inline(element);
    match inline {
        Inline::Image { source, alt } => Block::Image { source, alt },
        _ => Block::Paragraph {
            inlines: vec![inline],
        },
    }
}

fn image_inline(element: &scraper::node::Element) -> Inline {
    let alt = normalize_ws(&visible(element.attr("alt").unwrap_or("")))
        .trim()
        .to_string();
    let mut source = image_source(element.attr("src").unwrap_or_default());
    if let ImageSource::Remote { width, height, .. } = &mut source {
        *width = image_dimension(element, "width");
        *height = image_dimension(element, "height");
    }
    Inline::Image { source, alt }
}

pub(crate) fn image_source_from_markdown(src: &str) -> ImageSource {
    image_source(src)
}

fn image_source(src: &str) -> ImageSource {
    let src = src.trim();
    if let Some(rest) = src.strip_prefix("cid:") {
        return ImageSource::Cid(rest.to_string());
    }
    if let Some(rest) = src.strip_prefix("data:") {
        return data_image(rest);
    }
    ImageSource::Remote {
        url: src.to_owned(),
        width: None,
        height: None,
    }
}

fn data_image(rest: &str) -> ImageSource {
    let Some((meta, data)) = rest.split_once(',') else {
        return remote_data_uri(rest);
    };
    let media_type = meta
        .split(';')
        .next()
        .unwrap_or("application/octet-stream")
        .to_string();
    let base64 = meta.to_ascii_lowercase().contains("base64");
    if !base64 {
        if data.len() > crate::MAX_DATA_IMAGE_BYTES {
            return placeholder_image(media_type);
        }
        return ImageSource::Data {
            media_type,
            bytes: data.as_bytes().to_vec(),
        };
    }
    // RFC 2397 percent-decodes the payload before the base64 step, so `%2B`
    // and `%2F` are `+` and `/`. Whitespace, including a percent-encoded
    // newline, is stripped after that. The decoded length is checked before
    // the output buffer is allocated.
    match collect_base64_payload(data) {
        Err(PayloadLimit::TooLarge) => placeholder_image(media_type),
        Ok(payload) => match decode_base64_payload(&payload) {
            Some(bytes) => ImageSource::Data { media_type, bytes },
            None if rest.len() > crate::MAX_DATA_IMAGE_BYTES => placeholder_image(media_type),
            None => remote_data_uri(rest),
        },
    }
}

fn remote_data_uri(rest: &str) -> ImageSource {
    if rest.len() > crate::MAX_DATA_IMAGE_BYTES {
        return placeholder_image("application/octet-stream".to_string());
    }
    ImageSource::Remote {
        url: format!("data:{rest}"),
        width: None,
        height: None,
    }
}

fn placeholder_image(media_type: String) -> ImageSource {
    ImageSource::Data {
        media_type,
        bytes: Vec::new(),
    }
}

enum PayloadLimit {
    TooLarge,
}

/// Largest base64 input whose [`base64::decoded_len_estimate`] stays inside
/// [`crate::MAX_DATA_IMAGE_BYTES`].
fn max_base64_chars() -> usize {
    (crate::MAX_DATA_IMAGE_BYTES / 3) * 4
}

fn collect_base64_payload(data: &str) -> Result<Vec<u8>, PayloadLimit> {
    let max_chars = max_base64_chars();
    let mut payload = Vec::with_capacity(data.len().min(max_chars));
    let bytes = data.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let decoded = if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && bytes[index + 1].is_ascii_hexdigit()
            && bytes[index + 2].is_ascii_hexdigit()
        {
            let value = hex_nibble(bytes[index + 1]) << 4 | hex_nibble(bytes[index + 2]);
            index += 3;
            value
        } else {
            let value = bytes[index];
            index += 1;
            value
        };
        if decoded.is_ascii_whitespace() {
            continue;
        }
        if payload.len() >= max_chars {
            return Err(PayloadLimit::TooLarge);
        }
        payload.push(decoded);
    }
    Ok(payload)
}

fn hex_nibble(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        b'A'..=b'F' => byte - b'A' + 10,
        _ => 0,
    }
}

fn decode_base64_payload(payload: &[u8]) -> Option<Vec<u8>> {
    let estimate = base64::decoded_len_estimate(payload.len());
    if estimate > crate::MAX_DATA_IMAGE_BYTES {
        return None;
    }
    let mut buf = vec![0u8; estimate];
    let written = base64::Engine::decode_slice(
        &base64::engine::general_purpose::STANDARD,
        payload,
        &mut buf,
    )
    .or_else(|_| {
        base64::Engine::decode_slice(
            &base64::engine::general_purpose::STANDARD_NO_PAD,
            payload,
            &mut buf,
        )
    })
    .ok()?;
    buf.truncate(written);
    Some(buf)
}

/// Link targets that may be opened: `http`, `https` and `mailto`, and
/// nothing else. Browsers drop ASCII tabs and newlines anywhere in a URL and
/// C0 controls and spaces at its ends, so `java\nscript:` is `javascript:`;
/// the scheme is read the same way before it is checked.
pub(crate) fn safe_href(href: &str) -> String {
    let cleaned: String = href
        .trim_matches(|ch: char| ch <= ' ')
        .chars()
        .filter(|ch| !matches!(ch, '\t' | '\n' | '\r'))
        .collect();
    let Some((scheme, _)) = cleaned.split_once(':') else {
        return String::new();
    };
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" => cleaned,
        // Parse the original address and query before URL cleanup strips line breaks.
        "mailto" => href
            .split_once(':')
            .and_then(|(_, rest)| crate::plain_links::canonical_mailto(rest))
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// The RFC 3676 signature delimiter, as the walk keeps it: two dashes and a
/// space. The space is what tells it from a sender's own `--`.
pub(crate) const SIGNATURE_DELIMITER: &str = "-- ";

/// A text node that is the delimiter line: `-- ` (or `--&nbsp;`), with only
/// a line ending after it.
fn is_signature_delimiter(raw: &str) -> bool {
    let line = raw
        .trim_start_matches(is_ascii_html_ws)
        .trim_end_matches(['\r', '\n']);
    line == "-- " || line == "--\u{a0}"
}

/// Characters that reorder or hide what is drawn: bidi overrides and
/// isolates, zero-width marks, and the joiners newsletters pad a preheader
/// with. The same set compose's `display_safe` strips. Letters of
/// right-to-left scripts are kept; only the invisible controls go.
pub fn is_invisible(ch: char) -> bool {
    matches!(
        ch,
        '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2069}'
            | '\u{FEFF}'
            | '\u{034F}'
            | '\u{00AD}'
            | '\u{061C}'
    ) || (ch.is_control() && !matches!(ch, '\t' | '\n' | '\r' | '\u{000c}'))
}

fn visible(text: &str) -> String {
    text.chars().filter(|ch| !is_invisible(*ch)).collect()
}

#[derive(Clone)]
pub(crate) struct Declaration {
    pub name: String,
    pub value: String,
    pub important: bool,
}

impl Declaration {
    pub(crate) fn writing_mode(&self) -> Option<WritingMode> {
        let name = self.name.as_str();
        if !matches!(name, "all" | "writing-mode" | "-webkit-writing-mode") {
            return None;
        }
        let value = self.value.as_str();
        match value {
            "initial" => Some(WritingMode::Horizontal),
            "inherit" | "unset" => Some(WritingMode::Inherited),
            "revert" | "revert-layer" => Some(WritingMode::PossiblyVertical),
            _ if ["var(", "env(", "attr("]
                .iter()
                .any(|prefix| value.starts_with(prefix)) =>
            {
                Some(WritingMode::PossiblyVertical)
            }
            _ if name == "all" => None,
            "horizontal-tb" | "lr" | "lr-tb" | "rl" | "rl-tb" => Some(WritingMode::Horizontal),
            "vertical-rl" | "vertical-lr" | "sideways-rl" | "sideways-lr" | "tb" | "tb-rl" => {
                Some(WritingMode::PossiblyVertical)
            }
            _ => None,
        }
    }
}

pub(crate) enum WritingMode {
    Horizontal,
    Inherited,
    PossiblyVertical,
}

/// Inline declarations only, in source order.
pub(crate) fn style_declarations(element: &scraper::node::Element) -> Vec<Declaration> {
    element.attr("style").map_or_else(Vec::new, |style| {
        let mut input = ParserInput::new(style);
        parse_declarations(&mut Parser::new(&mut input))
    })
}

pub(crate) fn case_preserving_style(element: &scraper::node::Element) -> Vec<Declaration> {
    element.attr("style").map_or_else(Vec::new, |style| {
        let mut input = ParserInput::new(style);
        let mut parser = Parser::new(&mut input);
        RuleBodyParser::new(
            &mut parser,
            &mut Declarations {
                preserve_case: true,
            },
        )
        .filter_map(Result::ok)
        .collect()
    })
}

pub(crate) fn parse_declarations(input: &mut Parser<'_, '_>) -> Vec<Declaration> {
    RuleBodyParser::new(input, &mut Declarations::default())
        .filter_map(Result::ok)
        .collect()
}

pub(crate) fn parse_stylesheet_declarations<'i>(
    input: &mut Parser<'i, '_>,
) -> Result<Vec<Declaration>, ParseError<'i, ()>> {
    RuleBodyParser::new(input, &mut Declarations::default())
        .map(|result| result.map_err(|(error, _)| error))
        .collect()
}

#[derive(Default)]
struct Declarations {
    preserve_case: bool,
}

impl<'i> DeclarationParser<'i> for Declarations {
    type Declaration = Declaration;
    type Error = ();

    fn parse_value<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i, 't>,
    ) -> Result<Declaration, ParseError<'i, ()>> {
        let mut value = String::new();
        let mut important = false;
        while !input.is_exhausted() {
            let start = input.position();
            match input.next_including_whitespace_and_comments()?.clone() {
                Token::Delim('!') => {
                    input.expect_ident_matching("important")?;
                    input.expect_exhausted()?;
                    important = true;
                }
                Token::Ident(part) => value.push_str(&part),
                Token::Dimension {
                    value: number,
                    unit,
                    ..
                } => {
                    value.push_str(&number.to_string());
                    value.push_str(&unit);
                }
                Token::Comment(_) => value.push(' '),
                token if token.is_parse_error() => {
                    return Err(input.new_unexpected_token_error(token));
                }
                Token::Function(_)
                | Token::ParenthesisBlock
                | Token::SquareBracketBlock
                | Token::CurlyBracketBlock => {
                    input.parse_nested_block(|nested| {
                        while nested.next().is_ok() {}
                        Ok(())
                    })?;
                    value.push_str(input.slice_from(start));
                }
                _ => value.push_str(input.slice_from(start)),
            }
        }
        let value = value.trim();
        Ok(Declaration {
            name: name.to_ascii_lowercase(),
            value: if self.preserve_case {
                value.to_owned()
            } else {
                value.to_ascii_lowercase()
            },
            important,
        })
    }
}

impl<'i> AtRuleParser<'i> for Declarations {
    type Prelude = ();
    type AtRule = Declaration;
    type Error = ();
}

impl<'i> QualifiedRuleParser<'i> for Declarations {
    type Prelude = ();
    type QualifiedRule = Declaration;
    type Error = ();
}

impl<'i> RuleBodyItemParser<'i, Declaration, ()> for Declarations {
    fn parse_declarations(&self) -> bool {
        true
    }

    fn parse_qualified(&self) -> bool {
        false
    }
}

/// A length of zero: `0`, `0px`, `0pt`, `0em`, `0%`.
pub(crate) fn is_zero_length(value: &str) -> bool {
    let number = value.trim_end_matches(|ch: char| ch.is_ascii_alphabetic() || ch == '%');
    number.parse::<f32>().is_ok_and(|n| n == 0.0)
}

/// Prune once before the native walk, including text used by code blocks
/// and the depth fallback. Zero font size hides inherited text but can
/// leave images and explicitly sized descendants visible.
pub(crate) fn prune_hidden(dom: &mut Html, styles: &crate::webview_html::LayoutStyles) {
    use crate::webview_html::VisibilityRules;

    let mut todo = vec![(*dom.root_element(), false, None, false)];
    let mut remove = Vec::new();
    // Subtrees made invisible, and those a descendant makes visible again.
    let (mut concealed, mut revealed) = (Vec::new(), std::collections::HashSet::new());
    while let Some((node, inherited_zero, hidden_root, vertical_ancestor)) = todo.pop() {
        match node.value() {
            Node::Element(element) => {
                let (style, uncertain) =
                    styles.visibility_declarations(scraper::ElementRef::wrap(node).unwrap());
                let zero = !uncertain.affects(VisibilityRules::FONT)
                    && has_zero_font_size(element, &style, inherited_zero);
                let mode = style
                    .iter()
                    .filter_map(|rule| Some((rule.important, rule.writing_mode()?)))
                    .max_by_key(|(important, _)| *important)
                    .map_or(WritingMode::Inherited, |(_, mode)| mode);
                let may_write_vertically = match mode {
                    WritingMode::Horizontal => false,
                    WritingMode::Inherited => vertical_ancestor,
                    WritingMode::PossiblyVertical => true,
                } || uncertain.affects(VisibilityRules::WRITING_MODE)
                    || (vertical_ancestor
                        && uncertain.affects(VisibilityRules::INHERITED_WRITING_MODE));
                let can_reveal_box = uncertain.affects(VisibilityRules::BOX)
                    || may_write_vertically && uncertain.affects(VisibilityRules::VERTICAL_PADDING);
                let hidden = !uncertain.affects(VisibilityRules::VISIBILITY)
                    && declared_value(&style, "all").is_none()
                    && match declared_value(&style, "visibility") {
                        Some("hidden") => true,
                        None | Some("inherit" | "unset") => hidden_root.is_some(),
                        Some(_) => false,
                    };
                let removed = !uncertain.affects(VisibilityRules::DISPLAY)
                    && hidden_display(element, &style)
                    || !can_reveal_box && zero_clipped_box(element, &style, may_write_vertically)
                    || (zero || hidden) && element.name() == "br"
                    || hidden && matches!(element.name(), "img" | "hr" | "iframe");
                let root = match (hidden, hidden_root) {
                    (true, None) => {
                        concealed.push(node);
                        Some(node.id())
                    }
                    (true, root) => root,
                    (false, root) => {
                        revealed.extend(root);
                        None
                    }
                };
                if removed {
                    remove_node(node, &mut remove);
                } else if element.name() != "iframe" {
                    // Visibility is inherited, but a child can make itself visible.
                    todo.extend(
                        node.children()
                            .map(|child| (child, zero, root, may_write_vertically)),
                    );
                }
            }
            Node::Text(_) if inherited_zero || hidden_root.is_some() => remove.push(node.id()),
            _ => {}
        }
    }
    for node in concealed {
        if !revealed.contains(&node.id()) {
            remove_node(node, &mut remove);
        }
    }
    for id in remove {
        dom.tree.get_mut(id).unwrap().detach();
    }
}

fn remove_node(node: ego_tree::NodeRef<'_, Node>, remove: &mut Vec<ego_tree::NodeId>) {
    if matches!(node.value(), Node::Element(e) if matches!(e.name(), "td" | "th")) {
        // The table reader keeps an empty slot for hidden cells.
        remove.extend(node.children().map(|child| child.id()));
    } else {
        remove.push(node.id());
    }
}

fn hidden_display(element: &scraper::node::Element, style: &[Declaration]) -> bool {
    // mso-hide is Outlook-specific. Its ordinary HTML fallback is visible here.
    let display = declared_value(style, "display");
    let all = declared_value(style, "all");
    all.is_none()
        && (display == Some("none") || (element.attr("hidden").is_some() && display.is_none()))
}

fn zero_clipped_box(
    element: &scraper::node::Element,
    style: &[Declaration],
    may_write_vertically: bool,
) -> bool {
    if !clips_vertical_overflow(style)
        || ["min-height", "min-block-size"]
            .into_iter()
            .any(|name| declared_value(style, name).is_some_and(|value| !is_zero_length(value)))
        || declared_value(style, "all").is_some()
    {
        return false;
    }
    let block = match declared_value(style, "display") {
        Some(
            "block" | "flow-root" | "inline-block" | "flex" | "inline-flex" | "grid"
            | "inline-grid" | "block flex" | "inline flex",
        ) => true,
        None => is_block_tag(element.name()) && !matches!(element.name(), "table" | "tr"),
        _ => false,
    };
    block
        && ["height", "max-height"]
            .into_iter()
            .any(|name| declared_value(style, name).is_some_and(is_zero_length))
        && !crate::webview_html::has_visible_padding(style, may_write_vertically)
}

pub(crate) fn clips_vertical_overflow(style: &[Declaration]) -> bool {
    style
        .iter()
        .filter_map(|declaration| {
            let value = match declaration.name.as_str() {
                "overflow-y" => declaration.value.as_str(),
                "overflow" => declaration.value.split_ascii_whitespace().next_back()?,
                _ => return None,
            };
            Some((declaration.important, value))
        })
        .max_by_key(|(important, _)| *important)
        .is_some_and(|(_, value)| matches!(value, "hidden" | "clip"))
}

pub(crate) fn has_zero_font_size(
    element: &scraper::node::Element,
    style: &[Declaration],
    inherited: bool,
) -> bool {
    let font = style
        .iter()
        .filter(|declaration| matches!(declaration.name.as_str(), "font" | "font-size"))
        .max_by_key(|declaration| declaration.important);
    let Some(font) = font else {
        // Legacy HTML can set an absolute font size without a style.
        let absolute = element.name() == "font"
            && element
                .attr("size")
                .is_some_and(|size| matches!(size.trim(), "1" | "2" | "3" | "4" | "5" | "6" | "7"));
        return inherited && !absolute;
    };
    if declared_value(style, "all").is_some() {
        return false;
    }
    let size = font.value.as_str();
    if font.name == "font" {
        return inherited && matches!(size, "inherit" | "unset");
    }
    is_zero_length(size)
        || (inherited
            && (matches!(size, "inherit" | "unset" | "smaller" | "larger")
                || size.ends_with('%')
                || size.ends_with("em") && !size.ends_with("rem")))
}

pub(crate) fn declared_value<'a>(style: &'a [Declaration], property: &str) -> Option<&'a str> {
    style
        .iter()
        .filter(|declaration| {
            declaration.name == property
                && (property != "all" || declaration.writing_mode().is_some())
        })
        .max_by_key(|declaration| declaration.important)
        .map(|declaration| declaration.value.as_str())
}

/// A font size in CSS pixels, from `px` or `pt`.
fn font_px(element: &scraper::node::Element) -> Option<f32> {
    let value = style_value(element, "font-size")?;
    if let Some(number) = value.strip_suffix("px") {
        return number.trim().parse().ok();
    }
    if let Some(number) = value.strip_suffix("pt") {
        return number.trim().parse::<f32>().ok().map(|pt| pt * 4.0 / 3.0);
    }
    None
}

/// Fine print set on the one element a block wraps:
/// `<p><span style="font-size:x-small">Legal</span></p>`.
fn fine_print_inside(node: ego_tree::NodeRef<'_, Node>) -> bool {
    let mut only = None;
    for child in node.children() {
        match child.value() {
            Node::Text(text) if is_blank_text(text) => {}
            Node::Element(_) if only.is_none() => only = Some(child),
            _ => return false,
        }
    }
    only.and_then(|child| child.value().as_element())
        .is_some_and(|element| !is_block_tag(element.name()) && is_fine_print(element))
}

/// Fine print: 12 px or smaller, as newsletters set their footer, or the
/// `small` and `x-small` keywords Outlook and Gmail write for it.
fn is_fine_print(element: &scraper::node::Element) -> bool {
    if style_value(element, "font-size")
        .is_some_and(|value| matches!(value.as_str(), "small" | "x-small" | "xx-small"))
    {
        return true;
    }
    font_px(element).is_some_and(|size| size > 0.0 && size <= 12.0)
}

pub(crate) fn style_value(element: &scraper::node::Element, property: &str) -> Option<String> {
    declared_value(&style_declarations(element), property).map(str::to_owned)
}

fn is_bold(element: &scraper::node::Element) -> bool {
    style_value(element, "font-weight").is_some_and(|value| {
        matches!(
            value.as_str(),
            "bold" | "bolder" | "600" | "700" | "800" | "900"
        )
    })
}

fn is_italic(element: &scraper::node::Element) -> bool {
    style_value(element, "font-style").is_some_and(|value| value == "italic")
}

fn is_strike(element: &scraper::node::Element) -> bool {
    ["text-decoration", "text-decoration-line"]
        .iter()
        .any(|property| style_value(element, property).is_some_and(|v| v.contains("line-through")))
}

/// Set in a monospace face: `font-family: Menlo, Consolas, monospace`, or
/// `<font face="Courier New">`.
fn is_mono(element: &scraper::node::Element) -> bool {
    let family = style_value(element, "font-family")
        .or_else(|| element.attr("face").map(str::to_ascii_lowercase));
    family.is_some_and(|family| {
        [
            "monospace",
            "menlo",
            "consolas",
            "courier",
            "monaco",
            "sfmono",
        ]
        .iter()
        .any(|face| family.contains(face))
    })
}

/// An image the sender marked as decoration (`alt=""`): a hero banner, a
/// spacer, an icon beside its own label. A remote one never draws here,
/// so it is dropped rather than shown as `Image blocked`.
fn is_decorative(element: &scraper::node::Element) -> bool {
    let Some(alt) = element.attr("alt") else {
        return false;
    };
    let remote = element.attr("src").is_none_or(|src| {
        let src = src.trim_start();
        !src.starts_with("data:") && !src.starts_with("cid:")
    });
    remote && visible(alt).trim().is_empty()
}

/// An image 2 px or smaller on a side: an open-tracking pixel or a spacer.
fn is_tracking_pixel(element: &scraper::node::Element) -> bool {
    ["width", "height"]
        .iter()
        .any(|name| image_length_px(element, name).is_some_and(|value| value <= 2.))
}

fn image_length_px(element: &scraper::node::Element, name: &str) -> Option<f32> {
    element
        .attr(name)
        .and_then(|value| value.trim().trim_end_matches("px").parse().ok())
        .or_else(|| {
            style_value(element, name)
                .and_then(|value| value.strip_suffix("px")?.trim().parse().ok())
        })
}

fn image_dimension(element: &scraper::node::Element, name: &str) -> Option<u32> {
    let value = image_length_px(element, name)?;
    (value.is_finite() && value > 0.).then(|| value.round().max(1.) as u32)
}

/// The text under `node` as written, line breaks included. Script and
/// style contents are code for a browser, never text to show.
fn raw_text(node: ego_tree::NodeRef<'_, Node>) -> String {
    let mut out = String::new();
    let mut skipping = None;
    for edge in node.traverse() {
        match edge {
            ego_tree::iter::Edge::Open(node) if skipping.is_none() => match node.value() {
                Node::Text(text) => out.push_str(text.deref()),
                Node::Element(element) if element.name() == "br" => out.push('\n'),
                Node::Element(element) if matches!(element.name(), "script" | "style") => {
                    skipping = Some(node.id());
                }
                _ => {}
            },
            ego_tree::iter::Edge::Close(node) if skipping == Some(node.id()) => skipping = None,
            _ => {}
        }
    }
    out
}

fn is_ascii_html_ws(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n' | '\r' | '\u{000c}')
}

fn normalize_ws(text: &str) -> String {
    let text = collapse_filler(&visible(text));
    let text = text.as_str();
    let mut out = String::new();
    let mut pending_space = false;
    if text.chars().next().is_some_and(is_ascii_html_ws) {
        out.push(' ');
    }
    for ch in text.chars() {
        if is_ascii_html_ws(ch) {
            pending_space = true;
            continue;
        }
        if pending_space && !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
        pending_space = false;
        out.push(ch);
    }
    if pending_space && !out.is_empty() && !out.ends_with(' ') {
        out.push(' ');
    }
    // A text node of only spaces between two inline elements is one
    // space: `<s>$180</s> <b>$126</b>` reads `$180 $126`.
    if out.is_empty() && !text.is_empty() {
        out.push(' ');
    }
    out
}

/// Preheader filler (`&#847;&zwnj;&nbsp;` repeated) is a run of no-break
/// spaces once the invisible marks are gone. Three or more in a row are
/// padding, not spacing the sender typed, so they collapse like spaces.
fn collapse_filler(text: &str) -> String {
    if !text.contains("\u{a0}\u{a0}\u{a0}") {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut run = 0usize;
    for ch in text.chars() {
        if ch == '\u{a0}' {
            run += 1;
            continue;
        }
        push_nbsp_run(&mut out, run);
        run = 0;
        out.push(ch);
    }
    push_nbsp_run(&mut out, run);
    out
}

fn push_nbsp_run(out: &mut String, run: usize) {
    match run {
        0 => {}
        1 | 2 => out.extend(std::iter::repeat_n('\u{a0}', run)),
        _ => out.push(' '),
    }
}

/// Blank to a reader: ASCII space or no-break space only.
fn is_blank_text(text: &str) -> bool {
    text.chars()
        .all(|ch| is_ascii_html_ws(ch) || ch == '\u{a0}')
}

fn inline_is_blank(inline: &Inline) -> bool {
    match inline {
        Inline::Text(text) => text != SIGNATURE_DELIMITER && is_blank_text(text),
        Inline::LineBreak => true,
        Inline::Emphasis(children)
        | Inline::Strong(children)
        | Inline::Strike(children)
        | Inline::Link { children, .. } => children.iter().all(inline_is_blank),
        _ => false,
    }
}

pub(crate) fn block_is_empty(block: &Block) -> bool {
    match block {
        // `<div><br></div>` is a spacer: the painter already spaces blocks.
        // So is a paragraph of only `&nbsp;` (Outlook's spacer).
        Block::Heading { inlines, .. } | Block::Paragraph { inlines } => {
            inlines.iter().all(inline_is_blank)
        }
        Block::Small { blocks } => blocks.iter().all(block_is_empty),
        // An empty reply header is the `#appendonsend` boundary.
        Block::ReplyHeader { blocks } => !blocks.is_empty() && blocks.iter().all(block_is_empty),
        Block::List { items, .. } => items.is_empty(),
        Block::Quote { blocks } => blocks.is_empty(),
        Block::Code { text, .. } => text.trim().is_empty(),
        Block::Table { header, rows, .. } => header.is_empty() && rows.is_empty(),
        Block::Image { .. } | Block::ThematicBreak => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_remote_image_dimensions_in_the_native_document() {
        let doc = html_to_document(
            r#"<img src="https://example.test/map.png" alt="Map" width="480" style="height: 320px">
                <img src="https://example.test/portrait.png" alt="Portrait" width="100%">"#,
        );
        let [Block::Paragraph { inlines }] = doc.blocks.as_slice() else {
            panic!("expected a paragraph, got {doc:?}");
        };
        assert!(
            matches!(
                inlines.as_slice(),
                [
                    Inline::Image {
                        source: ImageSource::Remote {
                            width: Some(480),
                            height: Some(320),
                            ..
                        },
                        ..
                    },
                    Inline::Text(_),
                    Inline::Image {
                        source: ImageSource::Remote {
                            width: None,
                            height: None,
                            ..
                        },
                        ..
                    },
                ]
            ),
            "{doc:?}"
        );
    }

    #[test]
    fn consecutive_empty_paragraphs_and_styled_breaks_make_one_paragraph_gap() {
        let clean =
            html_to_document("<p><strong>One</strong></p><p>Two<br>Next line</p><p>Three</p>");
        let spaced = html_to_document(concat!(
            "<p><strong>One<br><br><br></strong>Two<br>Next line</p>",
            "<p><em>&nbsp;</em></p><p><br><br></p><br><br>",
            "<p><span><b>&nbsp;</b></span></p><p>Three</p>",
        ));
        assert_eq!(spaced, clean);
    }

    #[test]
    fn reply_keeps_emphasis_link_quote_list_and_image() {
        let doc = html_to_document(include_str!("../fixtures/native-personal-reply.html"));
        let text = doc.plain_text();
        assert!(text.contains("Thursday"));
        assert!(text.contains("bridge"));
        assert!(
            doc.blocks
                .iter()
                .any(|block| matches!(block, Block::Quote { .. }))
        );
        assert!(
            doc.blocks
                .iter()
                .any(|block| matches!(block, Block::List { .. }))
        );
        assert!(text.contains("cabin"));
        assert!(doc.plain_text().contains("sketch"));
    }

    #[test]
    fn flattened_flex_and_block_items_keep_words_separate() {
        let html = r#"<style>@media print {div {display:block}} a:hover {color:blue} .masthead {display:flex}</style>
            <div class="masthead"><b>THE LAKESIDE DISPATCH</b><span>No. 42</span></div>
            <h1><span style="display:block">First</span><span>Second</span></h1>
            <p>un<b>break</b><span>able</span></p>"#;
        let text = html_to_document(html).plain_text();
        assert!(text.contains("THE LAKESIDE DISPATCH No. 42"), "{text}");
        assert!(text.contains("First Second"), "{text}");
        assert!(text.contains("unbreakable"), "{text}");
    }

    #[test]
    fn stylesheet_pruning_keeps_conditionally_visible_mail() {
        let html = concat!(
            "<style>.preheader {display:none}.mobile {display:none}",
            "@media (max-width: 540px) {.mobile {display:block}.height{min-height:1em}}",
            "@media (prefers-color-scheme: dark) {.dark {visibility:visible}}",
            ".concealed {visibility:hidden}.shown {visibility:visible}",
            ".height, .clip {height:0;overflow:hidden}",
            ".protected {max-height:0;min-height:2em;overflow:hidden}",
            ".zero {font-size:0}.reset {font:16px serif}</style>",
            "<div class=preheader>Discard preheader</div>",
            "<p class=mobile>Keep mobile</p><p class='dark concealed'>Keep dark</p>",
            "<div class=height>Keep responsive height</div>",
            "<div class=protected>Keep minimum height</div>",
            "<div class=clip>Discard clipped block</div><span class=clip>Keep inline</span>",
            "<div class=concealed>Discard concealed <span class=shown>Keep child</span></div>",
            "<div class=zero>Discard zero <span class=reset>Keep resized</span></div>",
            "<p>Keep main</p>",
        );
        let renderer = html_to_document(html).plain_text();
        let reply = crate::quote::quote_source_html(html).unwrap();
        for output in [renderer, reply] {
            assert!(!output.contains("Discard"), "{output}");
            for visible in [
                "mobile",
                "dark",
                "responsive height",
                "minimum height",
                "inline",
                "child",
                "resized",
                "main",
            ] {
                assert!(output.contains(&format!("Keep {visible}")), "{output}");
            }
        }
    }

    #[test]
    fn responsive_font_rules_do_not_reveal_display_none() {
        let source = concat!(
            "<style>::-webkit-scrollbar {display:none}",
            ".preheader {display:none}",
            "@media (max-width:620px) {table.body span {font-size:16px !important}",
            ".padded {padding-bottom:56%}}",
            ".padded {height:0;overflow:hidden}",
            ".inline {max-height:0;overflow:hidden}",
            ".small {font-size:0}.small::first-line {font-size:14px}",
            ".clip {max-height:0;overflow:hidden}",
            "@media (max-width:480px) {.clip{padding:0 !important}}</style>",
            "<table class=body><tr><td><span class=preheader>Hide one</span>",
            "<span style='display:none'>Hide two</span>Keep body</td></tr></table>",
            "<p class=padded>Keep conditional padding</p>",
            "<span class=inline>Keep inline height</span>",
            "<p class=small>Keep resized first line</p><div class=clip>Hide clipped</div>",
        );
        let plain = html_to_document(source).plain_text();
        let quoted = crate::quote::quote_source_html(source).unwrap();
        for output in [plain, quoted] {
            assert!(!output.contains("Hide"), "{output}");
            for label in [
                "Keep body",
                "Keep conditional padding",
                "Keep inline height",
                "Keep resized first line",
            ] {
                assert!(output.contains(label), "{output}");
            }
        }
    }

    #[test]
    fn repeated_hiding_rules_and_winning_shorthands_omit_preheaders() {
        let source = concat!(
            "<style>@media (max-width:620px) {",
            ".repeat {display:none!important;visibility:hidden!important;font-size:0!important}",
            ".repeat-clip {height:0!important;overflow:hidden!important;padding:0!important}",
            ".reveal {display:block!important}.resize {font-size:16px!important}",
            ".unclip {overflow:visible!important}",
            ".show {visibility:visible!important}",
            "}</style>",
            "<span class=repeat style='display:none'>Hide display</span>",
            "<span class=repeat style='visibility:hidden'>Hide visibility</span>",
            "<span class=repeat style='font-size:0'>Hide repeated font</span>",
            "<div class=repeat-clip style='height:0;overflow:hidden'>Hide repeated clip</div>",
            "<div style='height:0;overflow:hidden;padding:10px;padding:0!important'>Hide padding</div>",
            "<div style='height:0;overflow:hidden;padding-bottom:10px;padding:0'>Hide side</div>",
            "<div style='height:0;overflow:hidden;padding:0;padding-bottom:10px'>Keep side</div>",
            "<div style='height:0;overflow:hidden;padding:0 4px 0;padding-left:0'>Keep right</div>",
            "<div style='height:0;overflow:hidden;padding-top:4px!important;padding:0'>Keep important</div>",
            "<div style='height:0;overflow:hidden;padding:4px;padding:0 invalid'>Keep invalid reset</div>",
            "<div style='height:0;overflow:hidden;padding:10px;",
            "padding-top:0;padding-right:0;padding-bottom:0;padding-left:0'>Hide all sides</div>",
            "<div style='height:0;overflow:hidden;padding:0;padding-inline:4px'>Keep logical</div>",
            "<div style='font-size:0'>",
            "<span style='font:inherit'>Hide inherited</span>",
            "<span style='font-size:16px;font:unset'>Hide unset</span>",
            "<span style='font:16px serif'>Keep absolute</span>",
            "<span class=resize>Keep responsive font</span></div>",
            "<span class=reveal style='display:none'>Keep responsive display</span>",
            "<div class=unclip style='height:0;overflow:hidden'>Keep responsive overflow</div>",
            "<span class=show style='visibility:hidden'>Keep responsive visibility</span>",
        );
        let reader = html_to_document(source).plain_text();
        let reply = crate::quote::quote_source_html(source).unwrap();
        for output in [reader, reply] {
            assert!(!output.contains("Hide"), "{output}");
            for label in [
                "side",
                "right",
                "important",
                "invalid reset",
                "logical",
                "absolute",
                "responsive font",
                "responsive display",
                "responsive overflow",
                "responsive visibility",
            ] {
                assert!(output.contains(&format!("Keep {label}")), "{output}");
            }
        }
    }

    #[test]
    fn physical_and_logical_padding_share_the_cascade() {
        let source = concat!(
            "<style>.clip {height:0;overflow:hidden}",
            "@media (max-width:620px) {",
            ".vertical {writing-mode:vertical-rl}",
            ".media-pad {padding-left:10px;padding-inline:0}",
            "}</style>",
            "<div class=clip style='padding-inline:10px;padding:0!important'>Hide shorthand</div>",
            "<div class=clip style='padding:0!important;padding-block:10px'>Hide important</div>",
            "<div class=clip style='padding-inline:10px;padding-inline:0'>Hide logical</div>",
            "<div class=clip style='padding-block:10px 0;padding-block-start:0'>Hide start</div>",
            "<div class=clip dir=rtl style='padding-left:10px;padding-inline:0'>Hide mixed</div>",
            "<div class=clip style='padding-inline:0;padding-left:10px'>Keep later side</div>",
            "<div class=clip style='padding-inline:10px!important;padding:0'>Keep important side</div>",
            "<div class=clip style='padding-left:10px;padding-inline-start:0'>Keep possible RTL</div>",
            "<div class='clip media-pad'>Hide responsive padding in horizontal writing</div>",
            "<div style='writing-mode:vertical-rl'>",
            "<div class=clip style='padding-left:10px;padding-inline:0'>Keep vertical side</div>",
            "<div class='clip media-pad'>Keep responsive padding in inherited vertical writing</div>",
            "<div class=clip style='padding-block:10px;padding:0'>Hide vertical reset</div></div>",
            "<div class=vertical>",
            "<div class=clip style='padding-left:10px;padding-inline:0'>Keep responsive side</div>",
            "<div class='clip media-pad'>Keep responsive padding in possible vertical writing</div>",
            "</div>",
        );
        let reader = html_to_document(source).plain_text();
        let reply = crate::quote::quote_source_html(source).unwrap();
        for output in [reader, reply] {
            assert!(!output.contains("Hide"), "{output}");
            for label in [
                "later side",
                "important side",
                "possible RTL",
                "vertical side",
                "responsive side",
                "responsive padding in inherited vertical writing",
                "responsive padding in possible vertical writing",
            ] {
                assert!(output.contains(&format!("Keep {label}")), "{output}");
            }
        }
    }

    #[test]
    fn only_winning_media_declarations_can_reveal_preheaders() {
        let source = concat!(
            "<style>.clip {height:0;overflow:hidden}",
            "@media (max-width:620px) {",
            ".display {display:block;display:none}",
            ".font {font-size:0!important;font-size:16px}",
            ".pad {padding:8px;padding:0!important}",
            ".writing {writing-mode:vertical-rl;writing-mode:horizontal-tb}",
            ".overflow {overflow:visible;overflow:auto hidden}",
            ".reveal {display:block!important;display:none}",
            ".invalid-font {font-size:16px;font-size:0bogus!important}",
            ".invalid-pad {padding:8px;padding:0 0 0 0 0!important}",
            ".invalid-overflow {overflow:visible;overflow:bogus hidden!important}",
            "}</style>",
            "<div class=display style='display:none'>Hide display</div>",
            "<div class=font style='font-size:0'>Hide font</div>",
            "<div class='clip pad'>Hide padding</div>",
            "<div class='clip writing' style='padding-left:10px;padding-inline:0'>Hide writing</div>",
            "<div class='clip overflow'>Hide overflow</div>",
            "<div class=reveal style='display:none'>Keep responsive reveal</div>",
            "<div class=invalid-font style='font-size:0'>Keep valid size</div>",
            "<div class='clip invalid-pad'>Keep valid padding</div>",
            "<div class='clip invalid-overflow'>Keep valid overflow</div>",
        );
        let reader = html_to_document(source).plain_text();
        let reply = crate::quote::quote_source_html(source).unwrap();
        for output in [reader, reply] {
            assert!(!output.contains("Hide"), "{output}");
            for label in [
                "responsive reveal",
                "valid size",
                "valid padding",
                "valid overflow",
            ] {
                assert!(output.contains(&format!("Keep {label}")), "{output}");
            }
        }
    }

    #[test]
    fn media_shorthands_share_the_cascade_with_their_longhands() {
        let source = concat!(
            "<style>.clip {height:0;overflow:hidden}",
            "@media (max-width:620px) {",
            ".pad {padding-top:12px;padding:0!important}",
            ".logical {padding-inline-start:12px;padding:0!important}",
            ".font {font-size:0!important;font:16px sans-serif}",
            ".display {display:none!important;all:initial}",
            ".overflow {overflow:visible;overflow-y:hidden!important}",
            ".real-pad {padding:0!important;padding-top:12px!important}",
            ".real-font {font-size:0;font:16px sans-serif!important}",
            ".real-display {display:none;all:initial!important}",
            ".real-overflow {overflow-y:hidden;overflow:visible!important}",
            "}</style>",
            "<div class='clip pad'>Hide padding</div>",
            "<div class='clip logical'>Hide logical padding</div>",
            "<div class=font style='font-size:0'>Hide font</div>",
            "<div class=display style='display:none'>Hide display</div>",
            "<div class='clip overflow'>Hide overflow</div>",
            "<div class='clip real-pad'>Keep padding</div>",
            "<div class=real-font style='font-size:0'>Keep font</div>",
            "<div class=real-display style='display:none'>Keep display</div>",
            "<div class='clip real-overflow'>Keep overflow</div>",
        );
        let reader = html_to_document(source).plain_text();
        let reply = crate::quote::quote_source_html(source).unwrap();
        for output in [reader, reply] {
            assert!(!output.contains("Hide"), "{output}");
            for label in ["padding", "font", "display", "overflow"] {
                assert!(output.contains(&format!("Keep {label}")), "{output}");
            }
        }
    }

    #[test]
    fn invalid_padding_and_zero_media_fonts_keep_preheaders_hidden() {
        let source = concat!(
            "<style>.clip {height:0;overflow:hidden}",
            "@media (max-width:620px) {",
            ".pad {padding:0 0 0 0 0}",
            ".font {font-size:16px;font:0px sans-serif!important}",
            ".line {font:0px/0 a}",
            ".normal {font:normal 0px/0 sans-serif!important}",
            ".italic {font:italic 0px sans-serif}",
            ".bold {font:bold 0px sans-serif}",
            ".weight {font:700 0px sans-serif}",
            ".invalid-font {font-size:16px;font:0px 123!important}",
            ".invalid-font-reset {font-size:0;font:0px 123!important}",
            ".invalid-height {height:0;height:0px extra!important}",
            ".invalid-overflow {overflow:hidden;overflow:bogus!important}",
            ".calculated {padding:0 min(2px, 4px)}",
            ".medium {font-size:medium}",
            ".auto {height:auto}",
            "}</style>",
            "<div class=clip style='padding:0 0 0 0 0'>Hide invalid count</div>",
            "<div class=clip style='padding:0;padding:0bogus'>Hide invalid unit</div>",
            "<div class='clip pad'>Hide invalid media padding</div>",
            "<div class=font style='font-size:0'>Hide zero font</div>",
            "<div class=line style='font-size:0'>Hide zero line</div>",
            "<div class=normal style='font-size:0'>Hide normal font</div>",
            "<div class=italic style='font-size:0'>Hide italic font</div>",
            "<div class=bold style='font-size:0'>Hide bold font</div>",
            "<div class=weight style='font-size:0'>Hide weighted font</div>",
            "<div class=invalid-font-reset style='font-size:0'>Hide invalid font</div>",
            "<div class='clip invalid-height'>Hide invalid height</div>",
            "<div class='clip invalid-overflow'>Hide invalid overflow</div>",
            "<div class=clip style='--p:10px;padding:var(--p)'>Keep variable padding</div>",
            "<div class=clip style='padding:calc(2px + 4px)'>Keep calculated padding</div>",
            "<div class='clip calculated'>Keep mixed calculated padding</div>",
            "<div class=invalid-font style='font-size:0'>Keep valid font</div>",
            "<div class=medium style='font-size:0'>Keep medium font</div>",
            "<div class='clip auto'>Keep auto height</div>",
        );
        let reader = html_to_document(source).plain_text();
        let reply = crate::quote::quote_source_html(source).unwrap();
        for output in [reader, reply] {
            assert!(!output.contains("Hide"), "{output}");
            for label in [
                "variable padding",
                "calculated padding",
                "mixed calculated padding",
                "valid font",
                "medium font",
                "auto height",
            ] {
                assert!(output.contains(&format!("Keep {label}")), "{output}");
            }
        }
    }

    #[test]
    fn invalid_media_keywords_leave_hiding_declarations_in_effect() {
        let source = concat!(
            "<style>.clip {height:0;overflow:hidden}",
            "@media (max-width:620px) {",
            ".font {font-size:0;font-size:normal!important}",
            ".width {font-size:0;font:100% 16px/1.4 sans-serif!important}",
            ".height {height:0;height:none!important}",
            ".display {display:none;display:blockk!important}",
            ".visibility {visibility:hidden;visibility:shown!important}",
            ".real-font {font:condensed 16px/1.4 sans-serif}",
            ".real-height {max-height:none}",
            ".real-display {display:-webkit-box}",
            ".multi-display {display:inline flow-root}",
            ".real-visibility {visibility:visible}",
            "}</style>",
            "<div class=font style='font-size:0'>Hide font</div>",
            "<div class=width style='font-size:0'>Hide percentage width</div>",
            "<div class='clip height'>Hide height</div>",
            "<div class=display style='display:none'>Hide display</div>",
            "<div class=visibility style='visibility:hidden'>Hide visibility</div>",
            "<div class=real-font style='font-size:0'>Keep condensed font</div>",
            "<div class=real-height style='max-height:0;overflow:hidden'>Keep maximum height reset</div>",
            "<div class=real-display style='display:none'>Keep vendor display</div>",
            "<div class=multi-display style='display:none'>Keep multi-keyword display</div>",
            "<div class=real-visibility style='visibility:hidden'>Keep visibility</div>",
        );
        let reader = html_to_document(source).plain_text();
        let reply = crate::quote::quote_source_html(source).unwrap();
        for output in [reader, reply] {
            assert!(!output.contains("Hide"), "{output}");
            for label in [
                "condensed font",
                "maximum height reset",
                "vendor display",
                "multi-keyword display",
                "visibility",
            ] {
                assert!(output.contains(&format!("Keep {label}")), "{output}");
            }
        }
    }

    #[test]
    fn responsive_preheaders_ignore_invalid_display_and_extra_hiding() {
        let source = concat!(
            "<style>@media (max-width:620px) {",
            ".bad-keywords {display:none; display:none extra!important}",
            ".bad-function {display:none; display:bogus(foo)!important}",
            ".bad-list {display:none; display:inline flex list-item!important}",
            ".list {display:list-item inline flow-root}",
            ".lanes {display:inline Grid-Lanes}",
            ".inline-lanes {display:inline-grid-lanes}",
            ".flex {display:Inline Flex}",
            ".attribute {display:Attr(data-layout)}",
            r".escaped {display:\49 nline \46 lex}",
            r".escaped-function {display:\41 ttr(data-layout)}",
            ".variable {display:var(--layout)}",
            ".collapsed {visibility:collapse}",
            ".forced {visibility:force-hidden}",
            ".fallback {visibility:visible; visibility:force-hidden}",
            "}</style>",
            "<div class=bad-keywords style='display:none'>Hide invalid keywords</div>",
            "<div class=bad-function style='display:none'>Hide invalid function</div>",
            "<div class=bad-list style='display:none'>Hide invalid list</div>",
            "<div class=list style='display:none'>Keep list display</div>",
            "<div class=lanes style='display:none'>Keep grid lanes</div>",
            "<div class=inline-lanes style='display:none'>Keep inline grid lanes</div>",
            "<div class=flex style='display:none'>Keep mixed-case flex</div>",
            "<div class=attribute style='display:none'>Keep mixed-case function</div>",
            "<div class=escaped style='display:none'>Keep escaped flex</div>",
            "<div class=escaped-function style='display:none'>Keep escaped function</div>",
            "<div class=variable style='display:none'>Keep variable display</div>",
            "<div class=collapsed style='visibility:hidden'>Hide collapsed box",
            "<span style='visibility:visible'>Keep visible child</span></div>",
            "<table><tr class=collapsed style='visibility:hidden'><td>Hide collapsed row</td></tr>",
            "<tr><td>Keep visible row</td></tr></table>",
            "<div class=forced style='visibility:hidden'>Hide forced box</div>",
            "<div class=fallback style='visibility:hidden'>Keep visibility fallback</div>",
        );
        let reader = html_to_document(source).plain_text();
        let reply = crate::quote::quote_source_html(source).unwrap();
        for output in [reader, reply] {
            assert!(!output.contains("Hide"), "{output}");
            for label in [
                "list display",
                "grid lanes",
                "inline grid lanes",
                "mixed-case flex",
                "mixed-case function",
                "escaped flex",
                "escaped function",
                "variable display",
                "visible child",
                "visible row",
                "visibility fallback",
            ] {
                assert!(output.contains(&format!("Keep {label}")), "{output}");
            }
        }
    }

    #[test]
    fn media_zero_lengths_accept_mixed_case_units() {
        let source = concat!(
            "<style>.clip {height:0;overflow:hidden}",
            "@media (max-width:620px) {",
            ".pad {padding:0PT!important}.font {font-size:0PX}.height {height:0Pt}",
            "}</style>",
            "<div class='clip pad'>Hide padding</div>",
            "<div class=font style='font-size:0'>Hide font</div>",
            "<div class='clip height'>Hide height</div>",
            "<p>Keep body</p>",
        );
        let reader = html_to_document(source).plain_text();
        let reply = crate::quote::quote_source_html(source).unwrap();
        for output in [reader, reply] {
            assert!(!output.contains("Hide"), "{output}");
            assert!(output.contains("Keep body"), "{output}");
        }
    }

    #[test]
    fn horizontal_writing_mode_resets_clipped_preheader_padding() {
        let source = concat!(
            "<style>.clip {height:0;overflow:hidden;padding-left:10px;padding-inline:0}",
            "@media (max-width:620px) {",
            ".initial {writing-mode:initial!important}",
            ".inherit {writing-mode:inherit!important}",
            ".invalid {writing-mode:horizontal-tb;writing-mode:vertical!important}",
            "}</style>",
            "<div style='writing-mode:vertical-rl'>",
            "<div class=clip style='writing-mode:horizontal-tb'>Hide reset</div>",
            "<div class=clip style='writing-mode:initial'>Hide initial</div>",
            "<div class=clip style='writing-mode:unset'>Keep inherited vertical</div>",
            "<div class=clip style='writing-mode:revert-layer'>Keep rolled-back mode</div>",
            "<div style='all:horizontal-tb'><div class=clip>Keep invalid all</div></div>",
            "<div class='clip inherit' style='writing-mode:horizontal-tb'>Keep responsive inherit</div>",
            "<div style='all:initial'><div class=clip>Hide after all reset</div></div>",
            "</div>",
            "<div class=clip style='writing-mode:vertical-rl;writing-mode:horizontal-tb'>Hide later</div>",
            "<div class=clip style='writing-mode:horizontal-tb!important;writing-mode:vertical-rl'>Hide important</div>",
            "<div class=clip style='writing-mode:vertical-rl!important;writing-mode:horizontal-tb'>Keep important vertical</div>",
            "<div class=clip style='writing-mode:inherit'>Hide inherit</div>",
            "<div class=clip style='writing-mode:unset'>Hide unset</div>",
            "<div class=clip style='writing-mode:horizontal-tb;writing-mode:vertical!important'>Hide invalid mode</div>",
            "<div class='clip invalid'>Hide invalid media mode</div>",
            "<div class=clip style='writing-mode:vertical-rl;writing-mode:lr-tb'>Hide legacy horizontal</div>",
            "<div style='writing-mode:vertical-rl'><div class=clip style='writing-mode:rl-tb'>",
            "Hide legacy override</div></div>",
            "<div class='clip initial'>Hide responsive initial</div>",
            "<div class='clip inherit'>Hide responsive horizontal inherit</div>",
        );
        let reader = html_to_document(source).plain_text();
        let reply = crate::quote::quote_source_html(source).unwrap();
        for output in [reader, reply] {
            assert!(!output.contains("Hide"), "{output}");
            for label in [
                "inherited vertical",
                "rolled-back mode",
                "invalid all",
                "responsive inherit",
                "important vertical",
            ] {
                assert!(output.contains(&format!("Keep {label}")), "{output}");
            }
        }
    }

    #[test]
    fn a_trailing_line_break_draws_no_line() {
        let doc = html_to_document("<div>On Monday, Ada wrote:<br></div><p>One<br>Two<br> </p>");
        assert_eq!(
            doc.blocks[0],
            Block::Paragraph {
                inlines: vec![Inline::Text("On Monday, Ada wrote:".into())]
            }
        );
        let Block::Paragraph { inlines } = &doc.blocks[1] else {
            panic!("{:?}", doc.blocks);
        };
        assert_eq!(inlines.len(), 3, "{inlines:?}");
    }

    #[test]
    fn a_line_break_spacer_is_not_a_paragraph() {
        let doc = html_to_document(
            "<div dir=\"ltr\"><div>One</div><div><br></div><div> <br> </div><blockquote><div><br></div><p>Two</p></blockquote></div>",
        );
        assert_eq!(doc.blocks.len(), 2, "{:?}", doc.blocks);
        let Block::Quote { blocks } = &doc.blocks[1] else {
            panic!("{:?}", doc.blocks);
        };
        assert_eq!(blocks.len(), 1);
    }

    #[test]
    fn ordinary_tables_keep_their_reader_grids_when_cells_span_columns() {
        let doc = html_to_document(concat!(
            "<table><tr><td colspan='2'>Rope</td><td>$15</td></tr>",
            "<tr><td colspan='2'>Paper</td><td>$8</td></tr></table>",
            "<table><tr><th>Item</th><th>Qty</th><th>Price</th><th>Notes</th></tr>",
            "<tr><td colspan='6'>Order summary</td></tr>",
            "<tr><td colspan='4'>Paid</td></tr>",
            "<tr><td colspan='4'>Collected</td></tr></table>",
        ));
        let [
            Block::Table {
                rows: receipt,
                align: receipt_align,
                quote: Some(receipt_quote),
                ..
            },
            Block::Table {
                header,
                rows: full_width,
                align,
                ..
            },
        ] = doc.blocks.as_slice()
        else {
            panic!("expected two tables, got {:?}", doc.blocks);
        };
        let cells = |row: &[Vec<Block>]| row.iter().map(|cell| cell_text(cell)).collect::<Vec<_>>();
        assert_eq!(receipt_align.len(), 2);
        assert_eq!(receipt_quote.columns, 3);
        assert_eq!(receipt_quote.rows[0][0].unwrap().colspan(), 2);
        assert_eq!(
            receipt.iter().map(|row| cells(row)).collect::<Vec<_>>(),
            [vec!["Rope", "$15"], vec!["Paper", "$8"]]
        );
        assert_eq!(align.len(), 4);
        assert_eq!(cells(header), ["Item", "Qty", "Price", "Notes"]);
        assert_eq!(
            full_width.iter().map(|row| cells(row)).collect::<Vec<_>>(),
            [vec!["Order summary"], vec!["Paid"], vec!["Collected"]]
        );
    }

    #[test]
    fn quote_spans_leave_received_title_and_total_rows_in_their_original_cells() {
        let doc = html_to_document(concat!(
            "<table data-fell-quote><tr><td colspan='6'>Title</td></tr>",
            "<tr><td>Item</td><td>Qty</td><td>Price</td></tr>",
            "<tr><td colspan='2'>Total</td><td>$30</td></tr></table>",
        ));
        let [Block::Table { rows, align, .. }] = doc.blocks.as_slice() else {
            panic!("expected a native table, got {:?}", doc.blocks);
        };
        assert_eq!(align.len(), 3);
        assert_eq!(
            rows.iter()
                .map(|row| row.iter().map(|cell| cell_text(cell)).collect::<Vec<_>>())
                .collect::<Vec<_>>(),
            [
                vec!["Title"],
                vec!["Item", "Qty", "Price"],
                vec!["Total", "$30"]
            ]
        );
    }

    #[test]
    fn simple_table_stays_a_table() {
        let doc = html_to_document(include_str!("../fixtures/native-personal-table.html"));
        let Block::Table { header, rows, .. } = doc
            .blocks
            .iter()
            .find(|block| matches!(block, Block::Table { .. }))
            .expect("table")
        else {
            unreachable!("find");
        };
        assert_eq!(header.len(), 2);
        assert_eq!(rows.len(), 2);
        assert!(cell_text(&rows[0][1]).contains("Coffee"));
        assert!(!cell_text(&rows[1][1]).contains("Walkthrough"));

        let rich = html_to_document(
            "<table>\
                <tr><th>When</th><th>What</th></tr>\
                <tr>\
                    <td><p>Hello</p><p>World</p></td>\
                    <td><ul><li>One</li><li>Two</li></ul><ol><li>Third</li></ol></td>\
                    <td><blockquote><p>Said</p></blockquote></td>\
                </tr>\
            </table>",
        );
        let Block::Table { rows, .. } = rich
            .blocks
            .iter()
            .find(|block| matches!(block, Block::Table { .. }))
            .expect("rich table")
        else {
            unreachable!("find");
        };
        let paragraphs = &rows[0][0];
        assert_eq!(paragraphs.len(), 2, "{paragraphs:?}");
        let text = cell_text(paragraphs);
        assert!(text.contains("Hello"), "{text}");
        assert!(text.contains("World"), "{text}");
        assert!(!text.contains("HelloWorld"), "{text}");
        assert!(
            matches!(
                &rows[0][1][0],
                Block::List {
                    ordered: false,
                    items, ..
                } if items.len() == 2
            ),
            "unordered marker: {:?}",
            rows[0][1]
        );
        assert!(
            matches!(&rows[0][1][1], Block::List { ordered: true, .. }),
            "ordered marker: {:?}",
            rows[0][1]
        );
        assert!(
            matches!(&rows[0][2][0], Block::Quote { .. }),
            "quote marker: {:?}",
            rows[0][2]
        );
        assert!(cell_text(&rows[0][2]).contains("Said"));
    }

    fn cell_text(blocks: &[Block]) -> String {
        StyledDocument {
            blocks: blocks.to_vec(),
        }
        .plain_text()
    }

    #[test]
    fn wrapped_data_uri_decodes() {
        let raw: Vec<u8> = (0..180).map(|index| (index % 251) as u8).collect();
        let payload = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &raw);
        assert!(payload.len() > 76);
        let mut wrapped = String::new();
        for (index, ch) in payload.chars().enumerate() {
            if index > 0 && index % 76 == 0 {
                wrapped.push('\n');
            }
            wrapped.push(ch);
        }
        let source = image_source(&format!("data:image/png;base64,{wrapped}"));
        match source {
            ImageSource::Data { bytes, .. } => assert_eq!(bytes, raw),
            other => panic!("wrapped payload became {other:?}"),
        }
        let break_at = payload.len() / 2;
        let mut encoded = String::new();
        for (index, ch) in payload.chars().enumerate() {
            if index == break_at {
                encoded.push_str("%0A");
            }
            encoded.push(ch);
        }
        let source = image_source(&format!("data:image/png;base64,{encoded}"));
        match source {
            ImageSource::Data { bytes, .. } => assert_eq!(bytes, raw),
            other => panic!("percent-encoded newline became {other:?}"),
        }
    }

    #[test]
    fn angle_address_stays_plain_text() {
        let body = "<ada@example.com> wrote:\n\nHello";
        assert!(!looks_like_html(body));
        let text = document_from_body(body).plain_text();
        assert!(text.contains("<ada@example.com>"));
        assert!(text.contains("Hello"));

        for body in ["<p Hello there>", "<table for Thursday>"] {
            assert!(!looks_like_html(body), "{body}");
            let text = document_from_body(body).plain_text();
            assert!(
                text.contains("Hello") || text.contains("Thursday"),
                "{text}"
            );
            assert!(text.contains("there") || text.contains("for"), "{text}");
        }
        assert!(looks_like_html("<p>Hello</p>"));
        assert!(looks_like_html("<br/>"));
        assert!(looks_like_html("<p class=\"x\">Hello</p>"));
        assert!(looks_like_html("\u{feff}<p>Hello</p>"));
        assert!(looks_like_html("<!-- note --><p>Hello</p>"));
        assert!(!looks_like_html("<!-- note --> Hello there"));
        assert!(looks_like_html(
            "<!--[if mso]><table><tr><td>Hidden</td></tr></table><![endif]--><p>Visible</p>"
        ));
        let outlook = document_from_body("<!--[if mso]><p>Hidden</p><![endif]--><p>Visible</p>");
        assert!(outlook.plain_text().contains("Visible"), "{outlook:?}");
        assert!(!outlook.plain_text().contains("[if mso]"));
    }

    #[test]
    fn deep_nesting_keeps_the_text() {
        let mut html = String::new();
        for _ in 0..2_000 {
            html.push_str("<div>");
        }
        html.push_str("Still here");
        for _ in 0..2_000 {
            html.push_str("</div>");
        }
        let text = html_to_document(&html).plain_text();
        assert!(text.contains("Still here"), "{text}");

        let mut spans = String::from("<p>");
        for _ in 0..2_000 {
            spans.push_str("<span>");
        }
        spans.push_str("Inline");
        for _ in 0..2_000 {
            spans.push_str("</span>");
        }
        spans.push_str("</p>");
        let text = html_to_document(&spans).plain_text();
        assert!(text.contains("Inline"), "{text}");
    }

    #[test]
    fn iframe_and_object_keep_fallback_text_without_their_url() {
        let doc = html_to_document(
            r#"<iframe src="https://example.com/x"><p>Thursday at 3pm</p></iframe><object data="https://example.com/y"><p>Friday at 4</p></object>"#,
        );
        let text = doc.plain_text();
        assert!(text.contains("Thursday at 3pm"), "{text}");
        assert!(text.contains("Friday at 4"), "{text}");
        assert!(!text.contains("example.com"), "{text}");
        assert!(!text.contains("<iframe"), "{text}");
        assert!(!text.contains("<object"), "{text}");
    }

    #[test]
    fn pre_and_code_keep_a_newline_for_each_br() {
        let doc = html_to_document("<pre>a<br>b</pre><p><code>c<br>d</code></p>");
        let Block::Code { text, .. } = &doc.blocks[0] else {
            panic!("{:?}", doc.blocks);
        };
        assert_eq!(text, "a\nb");
        let Block::Paragraph { inlines } = &doc.blocks[1] else {
            panic!("{:?}", doc.blocks);
        };
        assert!(
            matches!(&inlines[0], Inline::Code(text) if text == "c\nd"),
            "{inlines:?}"
        );
    }

    #[test]
    fn percent_encoded_base64_plus_and_slash_decode() {
        let raw = [0xfb_u8, 0xef, 0xff];
        let payload = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, raw);
        assert!(payload.contains('+') && payload.contains('/'), "{payload}");
        for (plus, slash) in [("%2B", "%2F"), ("%2b", "%2f")] {
            let escaped = payload.replace('+', plus).replace('/', slash);
            let source = image_source(&format!("data:image/png;base64,{escaped}"));
            match source {
                ImageSource::Data { bytes, .. } => assert_eq!(bytes, raw),
                other => panic!("{plus} {slash} became {other:?}"),
            }
        }
    }

    #[test]
    fn data_uri_over_the_cap_keeps_no_bytes() {
        let payload = "A".repeat(max_base64_chars() + 1);
        let source = image_source(&format!("data:image/png;base64,{payload}"));
        match source {
            ImageSource::Data { bytes, .. } => assert!(bytes.is_empty(), "stored {}", bytes.len()),
            other => panic!("oversized payload became {other:?}"),
        }
        assert!(base64::decoded_len_estimate(max_base64_chars()) <= crate::MAX_DATA_IMAGE_BYTES);
        assert!(base64::decoded_len_estimate(max_base64_chars() + 1) > crate::MAX_DATA_IMAGE_BYTES);
    }

    #[test]
    fn form_and_noscript_keep_their_text() {
        let doc = html_to_document(
            "<form><p>See you Thursday</p><input type=\"text\"><button>Go</button><textarea>secret</textarea></form><noscript><p>Plain fallback</p></noscript><svg><text>Label</text></svg>",
        );
        let text = doc.plain_text();
        assert!(text.contains("See you Thursday"));
        assert!(text.contains("Plain fallback"));
        assert!(text.contains("Label"));
        assert!(!text.contains("<p>"), "{text}");
        assert!(!text.contains("Go"));
        assert!(!text.contains("secret"));
    }

    #[test]
    fn nbsp_is_kept_and_ascii_space_collapses() {
        // Outlook's `<p>&nbsp;</p>` spacer is not a paragraph.
        let only =
            html_to_document("<p>&nbsp;&nbsp;</p><p>Hi</p><p class=\"MsoNormal\">&nbsp;</p>");
        assert_eq!(only.blocks.len(), 1, "{:?}", only.blocks);
        let mixed = html_to_document("<p>a&nbsp;b  c</p>");
        let text = mixed.plain_text();
        assert!(text.contains("a\u{00A0}b"), "{text:?}");
        assert!(text.contains("b c"), "{text:?}");
        assert!(!text.contains("b  c"), "{text:?}");
    }

    #[test]
    fn plain_text_is_paragraphs() {
        let doc = document_from_body("Hello\n\nNext");
        assert_eq!(doc.blocks.len(), 2);
        assert!(!looks_like_html("Hello"));
    }

    #[test]
    fn inline_code_stays_in_its_sentence() {
        let doc = html_to_document(
            "<ol><li>Keep <code>Compact</code> behind a setting.<ol><li>Only if asked.</li></ol></li></ol><div>Run <code>fell sync</code> then <b>wait</b>.<div>Next</div></div>",
        );
        let Block::List { items, .. } = &doc.blocks[0] else {
            panic!("{:?}", doc.blocks);
        };
        let Block::Paragraph { inlines } = &items[0].blocks[0] else {
            panic!("{:?}", items[0].blocks);
        };
        assert_eq!(
            inlines,
            &vec![
                Inline::Text("Keep ".into()),
                Inline::Code("Compact".into()),
                Inline::Text(" behind a setting.".into()),
            ]
        );
        assert!(matches!(items[0].blocks[1], Block::List { .. }));
        // `Next` is the next line of the same paragraph, as a browser
        // lays out a `<div>` of inline text.
        assert_eq!(doc.blocks.len(), 2, "{:?}", doc.blocks);
        let Block::Paragraph { inlines } = &doc.blocks[1] else {
            panic!("{:?}", doc.blocks);
        };
        assert_eq!(inlines.len(), 7, "{inlines:?}");
        assert_eq!(inlines[5], Inline::LineBreak);
    }

    #[test]
    fn hidden_preheaders_and_filler_never_show() {
        let doc = html_to_document(concat!(
            "<span style=\"display:none;max-height:0;overflow:hidden\">Preheader one&#847;&zwnj;&nbsp;&#847;&zwnj;&nbsp;</span>",
            "<div style=\"display: none !important\">Preheader two</div>",
            "<div style=\"max-height:0px;overflow:hidden\">Preheader three</div>",
            "<div style=\"font-size:0\">Preheader four</div>",
            "<div style=\"mso-hide:all;display:none\">Preheader five</div>",
            "<div style=\"visibility:hidden\">Preheader six</div>",
            "<div hidden>Preheader seven</div>",
            "<p>The week the river slowed.&#847;&zwnj;&nbsp;&#847;&zwnj;&nbsp;&#847;&zwnj;&nbsp;&#847;&zwnj;&nbsp;Next.</p>",
            "<p>&#847;&zwnj;&nbsp;&#847;&zwnj;&nbsp;&#847;&zwnj;&nbsp;</p>",
        ));
        let text = doc.plain_text();
        assert!(!text.contains("Preheader"), "{text:?}");
        assert_eq!(doc.blocks.len(), 1, "{:?}", doc.blocks);
        assert_eq!(text, "The week the river slowed. Next.");
    }

    #[test]
    fn bidi_overrides_and_zero_width_marks_are_dropped() {
        let doc = html_to_document(
            "<p>Invoice \u{202E}fdp.exe\u{202C} from a\u{200B}d\u{FEFF}a <a href=\"https://x.test\" title=\"t\">li\u{2066}nk\u{2069}</a></p><p>\u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{200F}</p><pre>co\u{202D}de</pre><p><code>c\u{200D}d</code><img src=\"cid:x\" alt=\"al\u{202E}t\"></p>",
        );
        let debug = format!("{doc:?}");
        for mark in [
            '\u{202E}', '\u{202C}', '\u{200B}', '\u{FEFF}', '\u{2066}', '\u{2069}', '\u{200F}',
            '\u{202D}', '\u{200D}',
        ] {
            assert!(!debug.contains(mark), "{mark:?} in {debug}");
        }
        let text = doc.plain_text();
        assert!(text.contains("Invoice fdp.exe from ada link"), "{text}");
        // Hebrew letters stay.
        assert!(text.contains("\u{5e9}\u{5dc}\u{5d5}\u{5dd}"), "{text}");
        assert!(text.contains("code"));
    }

    #[test]
    fn only_web_and_mail_links_keep_their_target() {
        for (href, kept) in [
            ("https://fell.test/a", true),
            ("  HTTP://fell.test/a ", true),
            ("mailto:ada@fell.test", true),
            ("javascript:alert(1)", false),
            ("java\nscript:alert(1)", false),
            ("java\tscript:alert(1)", false),
            ("\u{1}javascript:alert(1)", false),
            (" JaVaScRiPt:alert(1)", false),
            ("data:text/html,<script>x</script>", false),
            ("data:image/svg+xml,<svg onload=x>", false),
            ("vbscript:x", false),
            ("file:///etc/passwd", false),
            ("/relative", false),
            ("#top", false),
        ] {
            let target = safe_href(href);
            assert_eq!(!target.is_empty(), kept, "{href:?} -> {target:?}");
        }
        assert_eq!(safe_href("https://fell.test/a\nb"), "https://fell.test/ab");
    }

    #[test]
    fn tracking_pixels_go_and_fine_print_is_marked() {
        let doc = html_to_document(
            "<table role=\"presentation\"><tr><td style=\"font-size:11px\">View online</td></tr></table><p>Story</p><img src=\"https://t.test/o.gif\" width=\"1\" height=\"1\" alt=\"\"><p>Hi<img src=\"https://t.test/p.gif\" style=\"width:1px;height:1px\"></p><img src=\"https://t.test/logo.png\" width=\"180\" height=\"40\" alt=\"Logo\"><td><div style=\"font-size:11px;color:#999\">4 Quay Row<br><a href=\"https://x.test/u\">Unsubscribe</a></div></td><p style=\"font-size:8pt\">Legal</p><p style=\"font-size:16px\">Body</p>",
        );
        let debug = format!("{doc:?}");
        assert!(
            !debug.contains("o.gif") && !debug.contains("p.gif"),
            "{debug}"
        );
        assert!(debug.contains("logo.png"));
        let small: Vec<_> = doc
            .blocks
            .iter()
            .filter(|block| matches!(block, Block::Small { .. }))
            .collect();
        assert_eq!(small.len(), 3, "{:?}", doc.blocks);
        // A message set entirely in a small face is ordinary text.
        let all_small = html_to_document("<div style=\"font-size:12px\"><p>Hi</p><p>Bye</p></div>");
        assert!(
            matches!(all_small.blocks[0], Block::Paragraph { .. }),
            "{:?}",
            all_small.blocks
        );
    }

    #[test]
    fn table_cells_start_aligned_unless_the_column_says_otherwise() {
        let doc = html_to_document(
            "<table align=\"center\"><tr><th>Day</th><th align=\"right\">Count</th><th style=\"text-align: center\">Where</th></tr><tr><td>Sat</td><td>3</td><td>Pier</td></tr><tr><td>Sun</td><td>4</td><td align=\"right\">Square</td></tr></table>",
        );
        let Block::Table { align, .. } = &doc.blocks[0] else {
            panic!("{:?}", doc.blocks);
        };
        assert_eq!(align, &vec![Align::Start, Align::End, Align::Center]);
        let plain = html_to_document("<table><tr><td>a</td><td>b</td></tr></table>");
        let Block::Table { align, .. } = &plain.blocks[0] else {
            panic!("{:?}", plain.blocks);
        };
        assert_eq!(align, &vec![Align::Start, Align::Start]);
    }

    #[test]
    fn gt_quoted_lines_in_line_break_mail_are_a_quote() {
        let doc = html_to_document(
            "<div>Sounds good.<br><br>On Monday, Ada wrote:<br>&gt; Lunch on Thursday?<br>&gt;<br>&gt; &gt; Or Friday.<br>&gt; Either works.</div>",
        );
        assert_eq!(doc.blocks.len(), 3, "{:?}", doc.blocks);
        assert_eq!(doc.plain_text().lines().next(), Some("Sounds good."));
        let Block::Quote { blocks } = &doc.blocks[2] else {
            panic!("{:?}", doc.blocks);
        };
        assert!(matches!(blocks[0], Block::Paragraph { .. }));
        assert!(matches!(blocks[1], Block::Quote { .. }), "{blocks:?}");
        assert!(format!("{blocks:?}").contains("Either works."));
        // One `>` line the sender wrote stays theirs.
        let doc = html_to_document("<div>Score so far:<br>&gt; 3 wins</div>");
        assert!(matches!(doc.blocks[0], Block::Paragraph { .. }));
        assert_eq!(doc.blocks.len(), 1);
    }

    #[test]
    fn small_font_keywords_are_fine_print() {
        for size in ["small", "x-small", "XX-SMALL"] {
            let doc = html_to_document(&format!(
                "<p>Body</p><p style=\"font-size:{size}\">Legal</p>"
            ));
            assert!(matches!(doc.blocks[1], Block::Small { .. }), "{size}");
        }
        let doc = html_to_document("<p>Body</p><p style=\"font-size:medium\">More</p>");
        assert!(matches!(doc.blocks[1], Block::Paragraph { .. }));
    }

    #[test]
    fn a_code_set_large_is_marked_large() {
        let doc = html_to_document(
            "<p>Your code:</p><div style=\"font-family:monospace;font-size:28px\">482 913</div><div style=\"font-family:monospace\">ls -la</div>",
        );
        assert_eq!(
            doc.blocks[1],
            Block::Code {
                text: "482 913".into(),
                large: true
            }
        );
        assert_eq!(
            doc.blocks[2],
            Block::Code {
                text: "ls -la".into(),
                large: false
            }
        );
    }

    #[test]
    fn a_blocked_logo_named_for_the_sender_or_its_heading_goes() {
        let mut doc = html_to_document(
            "<img src=\"https://a.test/logo.png\" alt=\"Bayline  Ferries\"><h2>Booked</h2><a href=\"https://a.test\"><img src=\"https://a.test/b.png\" alt=\"Ridge Parka in moss\"></a><h3>Ridge Parka</h3><img src=\"https://a.test/c.png\" alt=\"Map of the route\"><p>Text</p>",
        );
        drop_named_images(&mut doc, "Bayline Ferries");
        let text = format!("{:?}", doc.blocks);
        assert!(!text.contains("logo.png"), "{text}");
        assert!(!text.contains("b.png"), "{text}");
        assert!(text.contains("Map of the route"), "{text}");
    }
}
