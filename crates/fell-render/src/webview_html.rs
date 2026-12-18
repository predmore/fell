use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::ops::{Deref, Range};

use cssparser::{Delimiter, ParseError, Parser, ParserInput, Token};

use crate::html;

mod layout;
use layout::style_applies;
pub(crate) use layout::{LayoutStyles, VisibilityRules, has_visible_padding};

/// Largest scroll width that can be captured in a single raster.
pub const WEB_SNAPSHOT_WIDTH_LIMIT: i32 = 8192;

/// Typography shared by the reader and styled compose preview.
pub enum ReaderText {
    Body,
    Heading,
    Code,
}

impl ReaderText {
    pub const fn line_height_ratio(self) -> f32 {
        match self {
            Self::Body => 1.6,
            Self::Heading => 1.25,
            Self::Code => 1.4,
        }
    }

    pub const fn line_height(self, font_size: f32) -> f32 {
        font_size * self.line_height_ratio()
    }
}

/// Space under a heading, as a fraction of the body size. The space above
/// one is the paragraph gap.
pub const READER_HEADING_GAP_BELOW: f32 = 0.35;

/// Heading sizes in pixels, `h1` to `h6`, in the native reader and in
/// colourless web mail: GPUI's `text_xl`, `text_lg` and `text_base` at its
/// 16 px rem.
pub const READER_HEADING_SIZES: [f32; 6] = [20., 18., 16., 16., 16., 16.];

/// Space between items in a native or colorless web list.
pub fn reader_list_gap(size: f32) -> f32 {
    size * 0.25
}

/// Default marker column and gap, measured to the start of the item text.
pub const READER_LIST_INDENT: f32 = 24.;
pub const READER_MARKER_GAP: f32 = 6.;

/// A tabular digit for each character of the decimal label, including its dot.
pub fn reader_decimal_indent(digits: u32, digit_width: f32) -> f32 {
    READER_LIST_INDENT.max(((digits as f32 + 1.) * digit_width).ceil() + READER_MARKER_GAP)
}

/// Typography and colors shared with the native reader for colorless mail.
#[derive(Clone, Debug, PartialEq)]
pub struct WebTextStyle {
    pub family: Option<String>,
    pub size: f32,
    pub foreground: u32,
    pub link: u32,
    pub border: u32,
    /// Whether a body without its own spacing should have a paper inset.
    pub inset: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WebHeightLimit {
    Width,
    ClippedWidth,
}

fn web_page(content: &str, scheme: &str, body_css: &str, link_css: &str) -> String {
    format!(
        r#"<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8">
<meta name="color-scheme" content="{scheme}">
<meta name="referrer" content="no-referrer">
<meta http-equiv="x-dns-prefetch-control" content="off">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; img-src data: cid:; font-src data:; media-src 'none'; frame-src 'none'; script-src 'none'; connect-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none';">
<style>
  html, body {{ margin: 0; padding: 0; }}
  img, span[data-fell-image-tile] {{ max-width: 100%; }}
  body {{ overflow-wrap: anywhere; {body_css} }}
  {link_css}
  span[data-fell-image-tile], img[src=""] {{
    box-sizing: border-box;
    border: 0 !important;
    border-radius: 4px;
    outline: 0 !important;
    box-shadow: inset 0 0 0 1px color-mix(in srgb, currentColor 22%, transparent);
  }}
  span[data-fell-image-tile] {{
    display: inline-block;
    position: relative;
    vertical-align: var(--fell-reader-image-align, baseline);
    text-decoration: none;
    overflow: hidden;
    width: min(100%, var(--fell-tile-width, 120px));
    height: var(--fell-tile-height, auto);
    aspect-ratio: var(--fell-tile-ratio, 3 / 2);
  }}
  span[data-fell-image-tile]:not([width])[height] {{ width: auto; }}
  span[data-fell-image-tile]::before {{
    position: absolute;
    inset-inline: 8px;
    top: 50%;
    transform: translateY(-50%);
    font: 12px/16px system-ui, sans-serif;
    filter: grayscale(1);
    opacity: 0.8;
    text-align: center;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    content: attr(aria-label);
  }}
  span[data-fell-image-tile][data-fell-image-caption]::before {{ content: attr(data-fell-image-caption); }}
  span[data-fell-image-tile][data-fell-tiny-image]::before {{ content: none; }}
  img[src=""] {{ padding: 4px; }}
  img[src=""]:not([width][height]) {{ aspect-ratio: 3 / 2; }}
  img[src=""]:not([width], [height]) {{ width: 120px; }}
  img {{ height: auto; object-fit: contain; }}
</style>
</head>
<body{content}</body>
</html>"#,
    )
}

/// A sanitized page with slots for remote raster images. The browser only ever
/// sees local bytes. The caller supplies a slot value after the user consents.
#[derive(Debug)]
pub struct WebMail {
    content: String,
    slots: Vec<(usize, Slot)>,
    has_remote_images: bool,
    layout: layout::Estimate,
    source_bytes: usize,
    mapped_history: bool,
    decimal_lists: u16,
    root_decimal_digits: u32,
}

#[derive(Debug)]
enum Slot {
    Image(String),
    ImageTag {
        url: Option<String>,
        label: String,
        remote: bool,
    },
    ImageEnd,
    HideFold {
        end: usize,
    },
}

#[derive(Default)]
struct PageImages {
    resources: Vec<(usize, Slot)>,
    tags: Vec<(usize, Slot)>,
    no_author_styles: bool,
    decimal_lists: u16,
    root_decimal_digits: u32,
}

struct HistoryStyles<'a> {
    nodes: &'a HashSet<ego_tree::NodeId>,
    styles: Vec<Range<usize>>,
}

impl WebMail {
    pub fn prepare(html: &str) -> Self {
        Self::prepare_with_metrics(html, layout::TextMetrics::DEFAULT, None)
    }

    pub fn prepare_with_history(html: &str, folded: &crate::FoldedDocument) -> Self {
        Self::prepare_with_metrics(html, layout::TextMetrics::DEFAULT, Some(folded))
    }

    #[cfg(feature = "test-utils")]
    #[doc(hidden)]
    pub fn calibration(html: &str) -> Self {
        Self::prepare_with_metrics(html, layout::TextMetrics::CALIBRATION, None)
    }

    #[cfg(feature = "test-utils")]
    #[doc(hidden)]
    pub fn calibration_page(&self, scheme: &str) -> String {
        use base64::Engine;
        static FONT_CSS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        let css = FONT_CSS.get_or_init(|| {
            let font = base64::engine::general_purpose::STANDARD.encode(layout::CALIBRATION_FONT);
            format!(
                r#"<style>
                @font-face {{ font-family: FellCalibration; src: url(data:font/ttf;base64,{font}); }}
                * {{ font-family: FellCalibration !important; font-synthesis: none !important;
                     font-kerning: none !important; font-variant-ligatures: none !important; }}
                </style></head>"#,
            )
        });
        self.page(scheme, |_| None).replacen("</head>", css, 1)
    }

    fn prepare_with_metrics(
        html: &str,
        metrics: layout::TextMetrics,
        folded: Option<&crate::FoldedDocument>,
    ) -> Self {
        let dom = crate::html::parse_html(html);
        let nodes = folded
            .filter(|doc| doc.has_folds())
            .and_then(|doc| history_nodes(&dom, doc));
        let mut history = nodes.as_ref().map(|nodes| HistoryStyles {
            nodes,
            styles: Vec::new(),
        });
        let mut content = String::new();
        let no_author_styles = !dom
            .root_element()
            .descendants()
            .filter_map(scraper::ElementRef::wrap)
            .any(|node| node.value().name() == "style" && style_applies(node.value()));
        let mut images = PageImages {
            no_author_styles,
            ..PageImages::default()
        };
        // Keep the body's presentation attributes while replacing its wrapper.
        let mut author_background = false;
        if let Some(element) = dom
            .root_element()
            .children()
            .filter_map(scraper::ElementRef::wrap)
            .find(|element| element.value().name() == "body")
        {
            use std::fmt::Write;
            for name in ["id", "class", "bgcolor", "text", "link", "vlink", "alink"] {
                if let Some(value) = element.attr(name) {
                    write!(content, " {name}=\"{}\"", escape_attr(value)).unwrap();
                }
            }
            if let Some(value) = element.attr("background") {
                if let Some(url) = remote_image_url(value) {
                    content.push_str(" background=\"");
                    images.resources.push((content.len(), Slot::Image(url)));
                    content.push('"');
                } else if keep_offline_attr(element.value(), "background", value) {
                    write!(content, " background=\"{}\"", escape_attr(value)).unwrap();
                }
            }
            content.push_str(" style=\"");
            for rule in html::case_preserving_style(element.value()) {
                author_background |= layout::sets_color(&rule);
                if layout::is_body_spacing(&rule.name) || layout::is_color_property(&rule.name) {
                    write!(content, "{}:", rule.name).unwrap();
                    serialize_css_with_property(
                        &rule.value,
                        Some(&rule.name),
                        &mut content,
                        Some(&mut images.resources),
                        escape_attr,
                    );
                    if rule.important {
                        content.push_str(" !important");
                    }
                    content.push(';');
                }
            }
            content.push('"');
        }
        content.push('>');
        serialize_children(
            dom.root_element(),
            &mut content,
            false,
            true,
            0,
            Some(&mut images),
            history.as_mut(),
        );
        let layout_dom = html::parse_html(&format!("<body{content}</body>"));
        // Remote background attributes have empty slots in the offline page.
        author_background |= dom
            .root_element()
            .descendants()
            .filter_map(scraper::ElementRef::wrap)
            .any(|node| {
                node.attr("background")
                    .is_some_and(|url| !url.trim().is_empty())
            });
        let layout = layout::Estimate::prepare(
            &layout_dom,
            metrics,
            author_background,
            history.is_some(),
            images.root_decimal_digits,
        );
        let has_remote_images = !images.resources.is_empty();
        let mut slots = images.tags;
        slots.extend(images.resources);
        if let Some(history) = history {
            slots.extend(
                history
                    .styles
                    .into_iter()
                    .map(|range| (range.start, Slot::HideFold { end: range.end })),
            );
        }
        slots.sort_unstable_by_key(|(offset, _)| *offset);
        Self {
            content,
            slots,
            has_remote_images,
            layout,
            source_bytes: html.len(),
            mapped_history: nodes.is_some(),
            decimal_lists: images.decimal_lists,
            root_decimal_digits: images.root_decimal_digits,
        }
    }

    pub fn mapped_history(&self) -> bool {
        self.mapped_history
    }

    pub fn has_reader_decimal_lists(&self) -> bool {
        self.decimal_lists != 0 && !self.has_author_colors()
    }

    pub fn source_bytes(&self) -> usize {
        self.source_bytes
    }

    pub fn has_grouped_layouts(&self) -> bool {
        self.layout.has_grouped_layouts()
    }

    /// Make the exact layout for a grouped interval available. Call on a
    /// preparation worker: a cache miss parses the sanitized page and builds
    /// the layout for the active media rules. Returns true once the viewport
    /// can use a refined layout, including on a cache hit.
    pub fn prepare_width(&self, width: i32) -> bool {
        self.layout.prepare_width(width, || {
            html::parse_html(&format!("<body{}</body>", self.content))
        })
    }

    pub fn estimated_height(&self, width: f32) -> f32 {
        self.layout.height(width, Self::image_height_limit(width))
    }

    /// Returns no web height when the snapshot would clip columns or exceed its width budget.
    pub fn estimated_height_with_style(
        &self,
        width: f32,
        style: Option<&WebTextStyle>,
    ) -> Option<f32> {
        self.snapshot_height(width, style).ok()
    }

    pub fn snapshot_height(
        &self,
        width: f32,
        style: Option<&WebTextStyle>,
    ) -> Result<f32, WebHeightLimit> {
        let size = style.map_or(layout::BODY_FONT_SIZE, |style| style.size);
        self.layout.height_at_size(
            width,
            Self::image_height_limit(width),
            size,
            self.body_inset(style),
            style.is_some(),
        )
    }

    fn body_inset(&self, style: Option<&WebTextStyle>) -> bool {
        self.layout.native_body_inset
            && (self.has_author_colors() || style.is_none_or(|style| style.inset))
    }

    pub fn has_author_colors(&self) -> bool {
        self.layout.author_colors
    }

    pub fn appearance<'a>(&self, scheme: &'a str, surface: u32) -> (&'a str, u32) {
        if self.has_author_colors() {
            ("light", 0xffffff)
        } else {
            (scheme, surface)
        }
    }

    pub fn has_remote_images(&self) -> bool {
        self.has_remote_images
    }

    pub fn image_height_limit(width: f32) -> f32 {
        1.5 * width
    }

    pub fn page(&self, scheme: &str, image: impl FnMut(&str) -> Option<String>) -> String {
        self.page_with_style(scheme, None, image)
    }

    pub fn page_with_style(
        &self,
        scheme: &str,
        text: Option<&WebTextStyle>,
        image: impl FnMut(&str) -> Option<String>,
    ) -> String {
        self.render_page(scheme, text, false, image)
    }

    /// Build a page after image consent. Missing remote images could not
    /// be fetched, so their captions match the reader's retry prompt.
    pub fn page_with_remote_images(
        &self,
        scheme: &str,
        text: Option<&WebTextStyle>,
        image: impl FnMut(&str) -> Option<String>,
    ) -> String {
        self.render_page(scheme, text, true, image)
    }

    fn render_page(
        &self,
        scheme: &str,
        text: Option<&WebTextStyle>,
        remote_images_requested: bool,
        mut image: impl FnMut(&str) -> Option<String>,
    ) -> String {
        use std::fmt::Write;
        let mut body_css = String::new();
        let mut link_css = String::new();
        if !self.has_author_colors() {
            body_css.push_str("font-family: ");
            if let Some(family) = text.and_then(|style| style.family.as_deref()) {
                cssparser::serialize_string(&family.replace('<', "\u{fffd}"), &mut body_css)
                    .unwrap();
                body_css.push_str(", ");
            }
            let size = text.map_or(layout::BODY_FONT_SIZE, |style| style.size);
            let line_height = format!("{}px", ReaderText::Body.line_height(size));
            // Unitless, so larger runs such as headings keep their own pitch.
            write!(
                body_css,
                "system-ui, sans-serif; font-size: {size}px; line-height: {};",
                ReaderText::Body.line_height_ratio(),
            )
            .unwrap();
            // Zero specificity: an author's heading or font rule still wins.
            // Headings take the native reader's sizes, so `w` keeps them.
            let [h1, h2, h3, ..] = READER_HEADING_SIZES;
            write!(
                link_css,
                ":where(h1, h2, h3, h4, h5, h6) {{ line-height: {}; }} \
                 :where(h1) {{ font-size: {h1}px; }} :where(h2) {{ font-size: {h2}px; }} \
                 :where(h3, h4, h5, h6) {{ font-size: {h3}px; }} ",
                ReaderText::Heading.line_height_ratio(),
            )
            .unwrap();
            if let Some(text) = text {
                write!(body_css, " color: #{:06x};", text.foreground).unwrap();
                let paragraph_gap = reader_paragraph_gap(text.size);
                let list_gap = reader_list_gap(text.size);
                let heading_gap = text.size * READER_HEADING_GAP_BELOW;
                write!(
                    link_css,
                    "a:any-link {{ color: #{:06x}; }}
                     hr {{ border: 0; border-top: 1px solid #{:06x}; }}
                     :where(p, ul, ol) {{ margin-block: 0 {paragraph_gap}px; }}
                     :where(h1, h2, h3, h4, h5, h6) {{ margin-block: {paragraph_gap}px {heading_gap}px; }}
                     :where([data-fell-reader-opening]) {{ margin-block-start: 0; }}
                     :where(:is(p, ul, ol, h1, h2, h3, h4, h5, h6):last-child) {{ margin-block-end: 0; }}
                     :where([data-fell-reader-list-intro], [data-fell-reader-prose]:not(body[data-fell-collapsed] [data-fell-folded]) + :is(ul, ol)) {{ margin-block-start: {paragraph_gap}px; }}
                     :where([data-fell-reader-compact-list]) {{ padding-inline-start: {READER_LIST_INDENT}px; }}
                     :where(ul[data-fell-reader-bullet] > li) {{ position: relative; list-style-type: none; }}
                     :where(ul[data-fell-reader-bullet] > li)::before {{
                         content: \"•\";
                         position: absolute;
                         inset-inline-end: calc(100% + {READER_MARKER_GAP}px);
                         top: 0;
                     }}
                     :where(img[data-fell-reader-image]) {{ vertical-align: top; }}
                     :where(span[data-fell-reader-image]) {{ --fell-reader-image-align: top; }}
                     span[data-fell-image-tile][data-fell-reader-image-line] {{
                         background: transparent;
                         box-shadow: none;
                         aspect-ratio: auto;
                         width: fit-content;
                         height: {line_height};
                     }}
                     /* Keep the base tile's one-line truncation. */
                     span[data-fell-image-tile][data-fell-reader-image-line][data-fell-image-alt]::before {{
                         content: attr(aria-label);
                         position: static;
                         display: block;
                         transform: none;
                         filter: none;
                         text-align: start;
                         font: inherit;
                         font-size: 0.875rem;
                         line-height: {line_height};
                     }}
                     li + li {{ margin-top: {list_gap}px; }}
                     li > :is(ul, ol) {{ margin-block: {list_gap}px 0; }}
                     li > :is(ul, ol):where([data-fell-reader-list-continuation]) {{ margin-block-end: {list_gap}px; }}
                     :where(li > p:has(+ :is(ul, ol))) {{ margin-block-end: 0; }}
                     [data-fell-reader-extra-break] {{ display: none; }}
                     [data-fell-reader-spacer] {{ height: {paragraph_gap}px; margin: 0; overflow: hidden; }}
                     [data-fell-reader-spacer=\"hidden\"] {{ display: none; }}
                     body > :first-child:where(:not([data-fell-reader-list-intro], h1, h2, h3, h4, h5, h6)), p:first-child {{ margin-top: 0; }}
                     div:has(> br:only-child:where(:not([data-fell-folded]))) {{ min-height: {paragraph_gap}px; }}",
                    text.link,
                    text.border,
                )
                .unwrap();
                if self.decimal_lists != 0 {
                    link_css.push_str(
                        " :where(ol[data-fell-reader-decimal]) { font-variant-numeric: tabular-nums; }
                          :where(ol[data-fell-reader-decimal] > li) { position: relative; list-style: none; font-variant-numeric: normal; }
                          :where(ol[data-fell-reader-decimal] > li)::before {
                            content: counter(list-item) '.';
                            position: absolute; inset-inline-end: calc(100% + 6px); top: 0;
                            white-space: nowrap; font-variant-numeric: tabular-nums;
                          }",
                    );
                    for digits in (1..=10).filter(|digits| self.decimal_lists & (1 << digits) != 0)
                    {
                        let cells = digits + 1;
                        write!(link_css, " :where(ol[data-fell-reader-decimal='{digits}']) {{ padding-inline-start: max({READER_LIST_INDENT}px, calc(round(up, {cells}ch, 1px) + {READER_MARKER_GAP}px)); }}").unwrap();
                    }
                    if self.root_decimal_digits > 0 {
                        let cells = self.root_decimal_digits + 1;
                        write!(link_css, " :where([data-fell-reader-root-list]) {{ padding-inline-start: max({READER_LIST_INDENT}px, calc(round(up, {cells}ch, 1px) + {READER_MARKER_GAP}px)); }}").unwrap();
                    }
                }
            }
        }
        if self.body_inset(text) {
            write!(
                body_css,
                " padding: {}px {}px;",
                layout::BODY_PAD_Y,
                layout::BODY_PAD_X,
            )
            .unwrap();
        } else if self.layout.native_body_inset && text.is_some() {
            write!(
                body_css,
                " padding-top: 1px; padding-bottom: {}px;",
                layout::READER_BOTTOM_PAD - 1.
            )
            .unwrap();
        }
        let mut content = String::with_capacity(self.content.len());
        if self.has_remote_images {
            content.push_str(" data-fell-remote-images");
        }
        let collapsed = self.mapped_history && !self.has_author_colors() && text.is_some();
        if collapsed {
            content.push_str(" data-fell-collapsed");
            link_css.push_str(
                " body[data-fell-collapsed] [data-fell-folded] { display: none !important; }
                  :where(body[data-fell-collapsed] :is(p, ul, ol, h1, h2, h3, h4, h5, h6):nth-last-child(1 of :not([data-fell-folded]))) { margin-block-end: 0; }",
            );
        }
        let mut offset = 0;
        let mut tile = false;
        for (at, slot) in &self.slots {
            if *at < offset {
                continue;
            }
            content.push_str(&self.content[offset..*at]);
            offset = *at;
            match slot {
                Slot::Image(url) => {
                    if let Some(data) = image(url).filter(|data| data.starts_with("data:image/")) {
                        content.push_str(&escape_attr(&data));
                    }
                }
                Slot::ImageTag { url, label, remote } => {
                    offset += "img".len();
                    let data = url
                        .as_deref()
                        .and_then(&mut image)
                        .filter(|data| data.starts_with("data:image/"));
                    tile = data.is_none();
                    if let Some(data) = data {
                        write!(
                            content,
                            "img src=\"{}\" alt=\"{}\"",
                            escape_attr(&data),
                            escape_attr(label)
                        )
                        .unwrap();
                        if *remote && let Some(source) = url {
                            write!(
                                content,
                                " data-fell-remote-raster=\"{}\"",
                                remote_image_key(source)
                            )
                            .unwrap();
                        }
                    } else if *remote {
                        let alt = escape_attr(label);
                        let status = if remote_images_requested {
                            "Image unavailable"
                        } else {
                            "Image blocked"
                        };
                        let description = if alt.trim().is_empty() {
                            status.to_owned()
                        } else {
                            format!("{status} · {alt}")
                        };
                        let caption = if remote_images_requested {
                            description.as_str()
                        } else if alt.trim().is_empty() {
                            "Image"
                        } else {
                            alt.as_str()
                        };
                        write!(
                            content,
                            "span data-fell-image-tile role=\"img\" aria-label=\"{description}\" data-fell-image-alt=\"{alt}\" data-fell-image-caption=\"{caption}\""
                        )
                        .unwrap();
                    } else {
                        write!(
                            content,
                            "span data-fell-image-tile role=\"img\" aria-label=\"{}\"",
                            escape_attr(label)
                        )
                        .unwrap();
                    }
                }
                Slot::ImageEnd if tile => {
                    content.push_str("</span>");
                    tile = false;
                }
                Slot::ImageEnd => {}
                Slot::HideFold { end } if collapsed => {
                    content.push_str("display:none !important");
                    offset = *end;
                }
                Slot::HideFold { .. } => {}
            }
        }
        content.push_str(&self.content[offset..]);
        web_page(&content, self.appearance(scheme, 0).0, &body_css, &link_css)
    }
}

/// One em between paragraphs in the native reader and themed web snapshots.
pub fn reader_paragraph_gap(size: f32) -> f32 {
    size
}

/// Reconcile native history with the source before hiding any of the author's
/// DOM. In particular, quotes answered in place and short signatures stay open.
fn history_nodes(
    dom: &scraper::Html,
    folded: &crate::FoldedDocument,
) -> Option<HashSet<ego_tree::NodeId>> {
    use scraper::node::Node;
    type SourceNode<'a> = ego_tree::NodeRef<'a, Node>;

    struct Span {
        text: Range<usize>,
        spacing: bool,
        starts_with_visible_empty: bool,
    }

    fn normalized(text: &str) -> impl Iterator<Item = char> + '_ {
        text.chars()
            .filter(|ch| !ch.is_whitespace() && !html::is_invisible(*ch))
    }

    fn measure(
        node: SourceNode<'_>,
        source: &mut String,
        spans: &mut HashMap<ego_tree::NodeId, Span>,
        depth: u32,
    ) -> bool {
        if depth >= html::MAX_HTML_DEPTH {
            return false;
        }
        let start = source.len();
        let mut starts_with_visible_empty = false;
        let spacing = match node.value() {
            Node::Text(text) => {
                source.extend(normalized(text));
                start == source.len()
            }
            Node::Element(element) => match element.name() {
                "style" | "script" | "head" | "title" | "template" => return true,
                "img" => {
                    source.extend(normalized(element.attr("alt").unwrap_or_default()));
                    false
                }
                _ => {
                    let mut spacing = matches!(element.name(), "br" | "div" | "p" | "span");
                    for child in node.children() {
                        spacing &= measure(child, source, spans, depth + 1);
                        if let Some(span) = spans.get(&child.id())
                            && span.text.start == start
                        {
                            starts_with_visible_empty |= (span.text.is_empty() && !span.spacing)
                                || span.starts_with_visible_empty;
                        }
                    }
                    // A marked quote owns even its leading non-text content.
                    if element.name() == "blockquote" || crate::history::marker(element).is_some() {
                        starts_with_visible_empty = false;
                    }
                    spacing
                }
            },
            _ => return true,
        };
        spans.insert(
            node.id(),
            Span {
                text: start..source.len(),
                spacing,
                starts_with_visible_empty,
            },
        );
        spacing
    }

    let body = dom.root_element().children().find(|node| {
        node.value()
            .as_element()
            .is_some_and(|element| element.name() == "body")
    })?;
    let mut source = String::new();
    let mut spans = HashMap::new();
    measure(body, &mut source, &mut spans, 0);
    let mut at = 0;
    let mut hidden: Vec<Range<usize>> = Vec::new();
    let mut folded_rules = HashMap::new();
    for section in &folded.sections {
        let blocks = folded.blocks(section);
        let text = crate::StyledDocument::blocks_text(blocks);
        let text: String = normalized(&text).collect();
        let start = at;
        let rest = &source[at..];
        let skip_signature_delimiter = matches!(
            section.fold,
            Some(crate::Fold::Signature | crate::Fold::SignatureAndQuote)
        ) || section.quiet;
        if skip_signature_delimiter && !rest.starts_with(&text) && rest.starts_with("--") {
            at += 2;
        }
        let with_numbers = source[at..].starts_with(&text);
        let text = if with_numbers {
            text
        } else {
            // An HTML list's marker is painted by the renderer. Word-style
            // lists may instead have the number literally in the source.
            let without = crate::StyledDocument::blocks_text_with_numbers(blocks, false);
            let without: String = normalized(&without).collect();
            source[at..].starts_with(&without).then_some(without)?
        };
        if section
            .fold
            .is_some_and(|fold| fold != crate::Fold::Signature)
            && blocks
                .iter()
                .any(|block| matches!(block, crate::Block::ThematicBreak))
        {
            let mut offset = at;
            for block in blocks {
                if matches!(block, crate::Block::ThematicBreak) {
                    *folded_rules.entry(offset).or_insert(0) += 1;
                }
                let text = crate::StyledDocument::blocks_text_with_numbers(
                    std::slice::from_ref(block),
                    with_numbers,
                );
                offset += normalized(&text).map(char::len_utf8).sum::<usize>();
            }
        }
        at += text.len();
        if section.fold.is_some() && start < at {
            hidden.push(start..at);
        }
    }
    if at != source.len() || hidden.is_empty() {
        return None;
    }

    let mut nodes = HashSet::new();
    let mut boundary_spacing = Vec::new();
    let mut source_rules: HashMap<_, Vec<_>> = HashMap::new();
    for node in body.descendants().skip(1) {
        let Some(Span {
            text: span,
            spacing,
            starts_with_visible_empty,
        }) = spans.get(&node.id())
        else {
            continue;
        };
        // A spacer at the start of a fold shares its text offset with any
        // alt-free images, rules and other visible nodes beside it.
        let index = hidden.partition_point(|range| range.end <= span.start);
        let Some(range) = hidden.get(index).filter(|range| range.start <= span.end) else {
            continue;
        };
        if span.is_empty() {
            if node
                .value()
                .as_element()
                .is_some_and(|element| element.name() == "hr")
                && folded_rules.contains_key(&span.start)
            {
                source_rules.entry(span.start).or_default().push(node.id());
                boundary_spacing.clear();
                continue;
            }
            if span.start == range.start {
                if *spacing {
                    boundary_spacing.push(node.id());
                } else {
                    boundary_spacing.clear();
                }
            } else if *spacing {
                nodes.insert(node.id());
            }
        } else if span.start >= range.start && span.end <= range.end {
            nodes.extend(boundary_spacing.drain(..));
            if span.start > range.start || !starts_with_visible_empty {
                nodes.insert(node.id());
            }
        } else if span.start < range.end && span.end > range.start && node.value().is_text() {
            // A source text node can straddle a native history boundary.
            return None;
        }
    }
    for (offset, count) in folded_rules {
        if let Some(rules) = source_rules.remove(&offset) {
            // An Outlook header owns its immediately preceding rule. An
            // authored rule next to it can have the same text offset.
            nodes.extend(rules.into_iter().rev().take(count));
        }
    }
    Some(nodes)
}

pub fn sanitize_html(html: &str, allow_remote_images: bool) -> String {
    let dom = crate::html::parse_html(html);
    let mut out = String::new();
    serialize_children(
        dom.root_element(),
        &mut out,
        allow_remote_images,
        true,
        0,
        None,
        None,
    );
    out
}

fn serialize_children(
    node: scraper::ElementRef<'_>,
    out: &mut String,
    allow_remote_images: bool,
    allow_style: bool,
    depth: u32,
    mut images: Option<&mut PageImages>,
    mut history: Option<&mut HistoryStyles<'_>>,
) {
    for child in node.children() {
        serialize_node(
            child,
            out,
            allow_remote_images,
            allow_style,
            depth + 1,
            images.as_deref_mut(),
            history.as_deref_mut(),
        );
    }
}

fn reader_spacer(node: ego_tree::NodeRef<'_, scraper::node::Node>, depth: u32) -> bool {
    use scraper::node::Node;
    depth < html::MAX_HTML_DEPTH
        && node.children().all(|child| match child.value() {
            Node::Text(text) => text.chars().all(char::is_whitespace),
            Node::Comment(_) => true,
            Node::Element(element) => match element.name() {
                "br" => true,
                "span" | "b" | "strong" | "i" | "em" | "s" | "strike" | "del" => {
                    reader_spacer(child, depth + 1)
                }
                _ => false,
            },
            _ => false,
        })
}

fn reader_content(node: &ego_tree::NodeRef<'_, scraper::node::Node>) -> bool {
    use scraper::node::Node;
    match node.value() {
        Node::Text(text) => !text.chars().all(char::is_whitespace),
        Node::Element(element) => !stripped_element(element.name()) && element.name() != "style",
        _ => false,
    }
}

fn stripped_element(name: &str) -> bool {
    matches!(
        name,
        "script" | "embed" | "link" | "meta" | "base" | "input" | "button" | "textarea"
    )
}

fn is_reader_spacer(node: ego_tree::NodeRef<'_, scraper::node::Node>, depth: u32) -> bool {
    node.value().as_element().is_some_and(|element| {
        matches!(element.name(), "p" | "div")
            && element.attr("style").is_none()
            && element.attr("class").is_none()
            && reader_spacer(node, depth)
            && (element.name() == "p"
                || node.children().any(|child| {
                    child
                        .value()
                        .as_element()
                        .is_some_and(|element| element.name() == "br")
                }))
    })
}

fn hide_reader_spacer(node: ego_tree::NodeRef<'_, scraper::node::Node>, depth: u32) -> bool {
    let Some(before) = node.prev_siblings().find(reader_content) else {
        return true;
    };
    before
        .value()
        .as_element()
        .is_some_and(|element| matches!(element.name(), "p" | "ul" | "ol"))
        || is_reader_spacer(before, depth)
        || !node.next_siblings().any(|sibling| reader_content(&sibling))
}

/// A heading that opens the mail: nothing but whitespace before it, in the
/// body or the first wrapper or two around the message, as Gmail writes
/// `<div dir="ltr">`. The reader starts it at the top, as the native reader
/// does its first block. Text before it keeps the paragraph gap, which CSS
/// `:first-child` can't see.
fn opens_mail(node: ego_tree::NodeRef<'_, scraper::node::Node>) -> bool {
    use scraper::node::Node;
    let mut at = node;
    let mut wrappers = 0;
    loop {
        let content_before = at.prev_siblings().any(|sibling| match sibling.value() {
            Node::Element(element) => !stripped_element(element.name()),
            Node::Text(text) => !text.trim().is_empty(),
            _ => false,
        });
        if content_before {
            return false;
        }
        let Some(parent) = at.parent().filter(|parent| parent.value().is_element()) else {
            return false;
        };
        match parent.value().as_element().map(|parent| parent.name()) {
            Some("body") => return true,
            // The serializer unwraps these, so they are not wrappers.
            Some("form" | "noscript" | "object") => {}
            _ => {
                wrappers += 1;
                if wrappers > 2 {
                    return false;
                }
            }
        }
        at = parent;
    }
}

fn reader_prose_before_list(node: ego_tree::NodeRef<'_, scraper::node::Node>, depth: u32) -> bool {
    node.value().as_element().is_some_and(|element| {
        element.name() == "div"
            && match element.attr("class") {
                None => element.attr("style").is_none(),
                Some("gmail_default") => html::style_declarations(element)
                    .iter()
                    .all(|rule| matches!(rule.name.as_str(), "font" | "font-family" | "font-size")),
                Some(_) => false,
            }
            && element.attr("id").is_none()
            && element.attr("hidden").is_none()
            && node
                .next_siblings()
                .find(reader_content)
                .is_some_and(|next| {
                    next.value()
                        .as_element()
                        .is_some_and(|element| matches!(element.name(), "ul" | "ol"))
                })
            && !reader_spacer(node, depth)
            && node
                .children()
                .filter(reader_content)
                .all(|child| html::is_inline_node(child, depth + 1))
            && !in_table(node)
    })
}

fn inline_prose_before_list(
    node: ego_tree::NodeRef<'_, scraper::node::Node>,
    depth: u32,
    history: Option<&HistoryStyles<'_>>,
) -> bool {
    node.prev_siblings()
        .find(reader_content)
        .is_some_and(|before| {
            history.is_none_or(|history| !history.nodes.contains(&before.id()))
                && html::is_inline_node(before, depth)
                && before.value().as_element().is_none_or(|element| {
                    matches!(element.name(), "a" | "b" | "em" | "i" | "span" | "strong")
                        && !reader_spacer(before, depth)
                })
        })
        && !in_table(node)
}

fn compact_reader_list(node: ego_tree::NodeRef<'_, scraper::node::Node>) -> bool {
    node.value().as_element().is_some_and(|element| {
        element.name() == "ul" && plain_list_element(element) && !in_table(node)
    })
}

fn plain_list_element(element: &scraper::node::Element) -> bool {
    ["type", "style", "class", "id", "hidden"]
        .iter()
        .all(|attr| element.attr(attr).is_none())
}

fn plain_bullet_item(node: ego_tree::NodeRef<'_, scraper::node::Node>, depth: u32) -> bool {
    if !node
        .value()
        .as_element()
        .is_some_and(|element| element.name() == "li" && plain_list_element(element))
    {
        return false;
    }
    let mut line = node
        .children()
        .filter(reader_content)
        .take_while(|child| html::is_inline_node(*child, depth))
        .peekable();
    line.peek().is_some()
        && line.all(|part| {
            part.descendants()
                .filter_map(scraper::ElementRef::wrap)
                .all(|element| {
                    let element = element.value();
                    !matches!(element.name(), "font" | "sup" | "sub" | "img")
                        && element.attr("style").is_none()
                })
        })
}

fn has_inherited_list_style(node: ego_tree::NodeRef<'_, scraper::node::Node>) -> bool {
    node.ancestors()
        .filter_map(scraper::ElementRef::wrap)
        .any(|ancestor| {
            let element = ancestor.value();
            element.attr("hidden").is_some()
                || html::style_declarations(element)
                    .iter()
                    .any(|rule| rule.name == "list-style" || rule.name.starts_with("list-style-"))
        })
}

fn decimal_list_digits(node: ego_tree::NodeRef<'_, scraper::node::Node>) -> Option<u32> {
    let element = node.value().as_element()?;
    if element.name() != "ol"
        || !plain_list_element(element)
        || element.attr("reversed").is_some()
        || in_table(node)
        || has_inherited_list_style(node)
    {
        return None;
    }
    let start: u32 = element.attr("start").unwrap_or("1").trim().parse().ok()?;
    let mut count = 0_u32;
    for child in node.children().filter(reader_content) {
        let item = child.value().as_element()?;
        if item.name() != "li" || !plain_list_element(item) || item.attr("value").is_some() {
            return None;
        }
        count = count.checked_add(1)?;
    }
    let last = start.checked_add(count.checked_sub(1)?)?;
    (last <= i32::MAX as u32).then(|| last.checked_ilog10().unwrap_or(0) + 1)
}

fn top_level_reader_list(node: ego_tree::NodeRef<'_, scraper::node::Node>) -> bool {
    !node.ancestors().any(|parent| {
        parent.id() != node.id()
            && parent
                .value()
                .as_element()
                .is_some_and(|element| matches!(element.name(), "ul" | "ol" | "blockquote"))
    })
}

fn in_table(node: ego_tree::NodeRef<'_, scraper::node::Node>) -> bool {
    node.ancestors().any(|parent| {
        parent
            .value()
            .as_element()
            .is_some_and(|parent| parent.name() == "table")
    })
}

fn reader_block_image(node: ego_tree::NodeRef<'_, scraper::node::Node>) -> bool {
    let plain = |element: &scraper::node::Element| {
        ["style", "class", "id", "align", "hidden"]
            .iter()
            .all(|attr| element.attr(attr).is_none())
    };
    if !node.value().as_element().is_some_and(plain) {
        return false;
    }
    let only_content = |parent: ego_tree::NodeRef<'_, scraper::node::Node>, child| {
        let mut content = parent.children().filter(reader_content);
        content.next().is_some_and(|node| node.id() == child) && content.next().is_none()
    };
    let Some(parent) = node.parent() else {
        return false;
    };
    let Some(element) = parent.value().as_element() else {
        return false;
    };
    if !plain(element) || !only_content(parent, node.id()) {
        return false;
    }
    let block = if element.name() == "a" {
        let Some(block) = parent.parent() else {
            return false;
        };
        if !only_content(block, parent.id()) {
            return false;
        }
        block
    } else {
        parent
    };
    block.value().as_element().is_some_and(|element| {
        matches!(element.name(), "p" | "div") && plain(element) && !in_table(block)
    })
}

fn extra_reader_break(node: ego_tree::NodeRef<'_, scraper::node::Node>) -> bool {
    node.prev_siblings()
        .filter(reader_content)
        .take(2)
        .take_while(|sibling| {
            sibling
                .value()
                .as_element()
                .is_some_and(|element| element.name() == "br")
        })
        .count()
        == 2
        && !node.ancestors().any(|ancestor| {
            ancestor
                .value()
                .as_element()
                .is_some_and(|element| element.name() == "pre")
        })
}

fn serialize_node(
    node: ego_tree::NodeRef<'_, scraper::node::Node>,
    out: &mut String,
    allow_remote_images: bool,
    allow_style: bool,
    depth: u32,
    mut images: Option<&mut PageImages>,
    mut history: Option<&mut HistoryStyles<'_>>,
) {
    if depth >= crate::html::MAX_HTML_DEPTH {
        out.push_str(&escape(&subtree_text(node)));
        return;
    }
    let folded = history
        .as_ref()
        .is_some_and(|history| history.nodes.contains(&node.id()));
    match node.value() {
        scraper::node::Node::Text(text) => {
            let wrap = history.as_mut().filter(|history| {
                folded
                    && !node
                        .ancestors()
                        .any(|parent| history.nodes.contains(&parent.id()))
            });
            let wrapped = wrap.is_some();
            if let Some(history) = wrap {
                out.push_str("<span data-fell-folded style=\"");
                history.styles.push(out.len()..out.len());
                out.push_str("\">");
            }
            out.push_str(&escape(text.deref()));
            if wrapped {
                out.push_str("</span>");
            }
        }
        scraper::node::Node::Element(element) => {
            let name = element.name();
            if name == "iframe" {
                // Fallback markup is raw text. Parse it and keep the children.
                // The iframe tag and its src are not emitted.
                let fallback = subtree_text(node);
                let parsed = crate::html::parse_html(&fallback);
                serialize_children(
                    parsed.root_element(),
                    out,
                    allow_remote_images,
                    allow_style,
                    depth,
                    images,
                    None,
                );
                return;
            }
            if stripped_element(name) {
                return;
            }
            if matches!(
                name,
                "html" | "body" | "head" | "form" | "noscript" | "object"
            ) {
                for child in node.children() {
                    serialize_node(
                        child,
                        out,
                        allow_remote_images,
                        allow_style,
                        depth + 1,
                        images.as_deref_mut(),
                        history.as_deref_mut(),
                    );
                }
                return;
            }
            if name == "style" {
                if !allow_style || !style_applies(element) {
                    return;
                }
                let css = node
                    .children()
                    .filter_map(|child| match child.value() {
                        scraper::node::Node::Text(text) => Some(text.deref()),
                        _ => None,
                    })
                    .collect::<String>();
                out.push_str("<style");
                if let Some(media) = element.attr("media") {
                    out.push_str(" media=\"");
                    out.push_str(&escape_attr(media));
                    out.push('"');
                }
                out.push('>');
                if let Some(slots) = images.as_deref_mut() {
                    serialize_css(&css, out, Some(&mut slots.resources), escape_style);
                } else {
                    serialize_css(&css, out, None, escape_style);
                }
                out.push_str("</style>");
                return;
            }
            let prepared_page = images.is_some();
            out.push('<');
            let image_tag = images
                .as_mut()
                .is_some_and(|slots| name == "img" && prepare_image_tag(element, out.len(), slots));
            out.push_str(name);
            if folded {
                out.push_str(" data-fell-folded");
            }
            if prepared_page && is_reader_spacer(node, depth) {
                if hide_reader_spacer(node, depth) {
                    out.push_str(" data-fell-reader-spacer=\"hidden\"");
                } else {
                    out.push_str(" data-fell-reader-spacer");
                }
            }
            if prepared_page && name == "br" && extra_reader_break(node) {
                out.push_str(" data-fell-reader-extra-break");
            }
            if prepared_page && reader_prose_before_list(node, depth) {
                out.push_str(" data-fell-reader-prose");
            }
            if prepared_page
                && matches!(name, "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
                && opens_mail(node)
            {
                out.push_str(" data-fell-reader-opening");
            }
            if let Some(page) = images.as_mut()
                && matches!(name, "ul" | "ol")
            {
                use std::fmt::Write;
                if inline_prose_before_list(node, depth, history.as_deref()) {
                    out.push_str(" data-fell-reader-list-intro");
                }
                // CSS sibling selectors cannot see an item's trailing text.
                if node
                    .parent()
                    .and_then(|parent| parent.value().as_element())
                    .is_some_and(|parent| parent.name() == "li")
                    && node
                        .next_siblings()
                        .any(|next| reader_content(&next) && !is_reader_spacer(next, depth))
                {
                    out.push_str(" data-fell-reader-list-continuation");
                }
                let bullets = compact_reader_list(node);
                let digits = page
                    .no_author_styles
                    .then(|| decimal_list_digits(node))
                    .flatten();
                if bullets {
                    out.push_str(" data-fell-reader-compact-list");
                    if page.no_author_styles
                        && top_level_reader_list(node)
                        && !has_inherited_list_style(node)
                        && node
                            .children()
                            .filter(reader_content)
                            .all(|item| plain_bullet_item(item, depth + 1))
                    {
                        out.push_str(" data-fell-reader-bullet");
                    }
                }
                if let Some(digits) = digits {
                    write!(out, " data-fell-reader-decimal=\"{digits}\"").unwrap();
                    page.decimal_lists |= 1 << digits;
                }
                if (bullets || digits.is_some()) && top_level_reader_list(node) {
                    out.push_str(" data-fell-reader-root-list");
                    page.root_decimal_digits = page.root_decimal_digits.max(digits.unwrap_or(0));
                }
            }
            if image_tag && reader_block_image(node) {
                out.push_str(" data-fell-reader-image");
                // reader_block_image excludes inline styles, including CSS dimensions.
                if images.as_ref().is_some_and(|page| page.no_author_styles)
                    && element.attr("width").is_none()
                    && element.attr("height").is_none()
                    && element.attr("src").and_then(remote_image_url).is_some()
                {
                    out.push_str(" data-fell-reader-image-line");
                }
            }
            let mut wrote_style = false;
            for (name_attr, value) in &element.attrs {
                let attr = name_attr.local.as_ref();
                if matches!(
                    attr,
                    "data-fell-folded"
                        | "data-fell-collapsed"
                        | "data-fell-image-tile"
                        | "data-fell-remote-raster"
                        | "data-fell-tiny-image"
                        | "data-fell-image-alt"
                        | "data-fell-image-caption"
                        | "data-fell-reader-spacer"
                        | "data-fell-reader-extra-break"
                        | "data-fell-reader-prose"
                        | "data-fell-reader-compact-list"
                        | "data-fell-reader-bullet"
                        | "data-fell-reader-list-intro"
                        | "data-fell-reader-opening"
                        | "data-fell-reader-list-continuation"
                        | "data-fell-reader-decimal"
                        | "data-fell-reader-root-list"
                        | "data-fell-reader-image"
                        | "data-fell-reader-image-line"
                ) || (image_tag
                    && matches!(attr, "src" | "srcset" | "alt" | "role" | "aria-label"))
                {
                    continue;
                }
                // Only image attributes and image-valued CSS declarations
                // may enter the fetch list.
                if let Some(slots) = images.as_deref_mut() {
                    if name_attr.prefix.is_none()
                        && attr == "background"
                        && matches!(name, "table" | "tr" | "td" | "th")
                        && let Some(url) = remote_image_url(value)
                    {
                        if slots.resources.len() < 48 {
                            out.push(' ');
                            out.push_str(attr);
                            out.push_str("=\"");
                            slots.resources.push((out.len(), Slot::Image(url)));
                            out.push('"');
                        }
                        continue;
                    }
                    if attr == "style" {
                        let start = out.len();
                        let first_slot = slots.resources.len();
                        out.push_str(" style=\"");
                        let style_start = out.len();
                        serialize_css(value, out, Some(&mut slots.resources), escape_attr);
                        if contains_external_url(value) && contains_external_url(&out[start..]) {
                            out.truncate(start);
                            slots.resources.truncate(first_slot);
                        } else {
                            if let Some(history) = history.as_mut().filter(|_| folded) {
                                history.styles.push(style_start..out.len());
                            }
                            out.push('"');
                            wrote_style = true;
                        }
                        continue;
                    }
                    let link = attr == "href"
                        && name_attr.prefix.is_none()
                        && (name.eq_ignore_ascii_case("a") || name.eq_ignore_ascii_case("area"));
                    if !link && !keep_offline_attr(element, attr, value) {
                        continue;
                    }
                }
                if !keep_attr(name, attr, value, allow_remote_images) {
                    continue;
                }
                let value =
                    if prepared_page && attr == "width" && layout::fluid_width_fallback(value) {
                        "100%".into()
                    } else {
                        rewrite_attr(name, attr, value, allow_remote_images)
                    };
                out.push(' ');
                if let Some(prefix) = &name_attr.prefix {
                    out.push_str(prefix.as_ref());
                    out.push(':');
                }
                out.push_str(attr);
                out.push_str("=\"");
                out.push_str(&escape_attr(&value));
                out.push('"');
            }
            if !wrote_style && let Some(history) = history.as_mut().filter(|_| folded) {
                out.push_str(" style=\"");
                history.styles.push(out.len()..out.len());
                out.push('"');
            }
            out.push('>');
            if image_tag && let Some(slots) = images.as_mut() {
                slots.tags.push((out.len(), Slot::ImageEnd));
            }
            if !VOID.contains(&name) {
                let child_style = allow_style && name != "svg" && name != "math";
                for child in node.children() {
                    serialize_node(
                        child,
                        out,
                        allow_remote_images,
                        child_style,
                        depth + 1,
                        images.as_deref_mut(),
                        history.as_deref_mut(),
                    );
                }
                out.push_str("</");
                out.push_str(name);
                out.push('>');
            }
        }
        _ => {}
    }
}

/// Save the image's tag separately so the offline page can draw a tile
/// without giving WebKit a broken image to paint.
fn prepare_image_tag(element: &scraper::node::Element, at: usize, slots: &mut PageImages) -> bool {
    let src = element.attr("src").unwrap_or_default().trim();
    if src
        .get(..11)
        .is_some_and(|head| head.eq_ignore_ascii_case("data:image/"))
    {
        return false;
    }
    let alt = element.attr("alt").unwrap_or_default();
    let cid = src
        .split_once(':')
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("cid"));
    let label = if cid {
        let alt = alt.trim();
        if alt.is_empty() {
            "Inline image".to_owned()
        } else {
            format!("Inline image · {alt}")
        }
    } else {
        alt.to_owned()
    };
    let url = remote_image_url(src);
    let remote = url.is_some();
    let url = url.filter(|_| slots.resources.len() < 48);
    let list = if url.is_some() {
        &mut slots.resources
    } else {
        &mut slots.tags
    };
    list.push((at, Slot::ImageTag { url, label, remote }));
    true
}

const VOID: &[&str] = &["area", "br", "hr", "img", "wbr", "col"];

fn resource_attr(name: &str) -> bool {
    matches!(
        name,
        "href"
            | "xlink:href"
            | "src"
            | "srcset"
            | "imagesrcset"
            | "poster"
            | "background"
            | "lowsrc"
            | "dynsrc"
            | "data"
            | "codebase"
            | "archive"
            | "classid"
            | "manifest"
            | "profile"
            | "longdesc"
            | "usemap"
            | "action"
            | "formaction"
            | "cite"
            | "base"
            | "xml:base"
    )
}

fn local_resource(value: &str) -> bool {
    let value = value.trim();
    let (scheme, _) = value.split_once(':').unwrap_or_default();
    value.is_empty()
        || value.starts_with('#')
        || scheme.eq_ignore_ascii_case("cid")
        || value
            .get(..11)
            .is_some_and(|head| head.eq_ignore_ascii_case("data:image/"))
}

fn contains_external_url(value: &str) -> bool {
    // Base64 may contain consecutive slashes without containing a URL.
    if let Some((header, payload)) = value.split_once(',')
        && header.to_ascii_lowercase().starts_with("data:image/")
        && header.to_ascii_lowercase().ends_with(";base64")
        && payload
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'='))
    {
        return false;
    }
    let normalized = normalize_resource_url(value).to_ascii_lowercase();
    ["http:", "https:", "//", "file:"]
        .iter()
        .any(|scheme| normalized.contains(scheme))
}

fn keep_offline_attr(element: &scraper::node::Element, name: &str, value: &str) -> bool {
    if matches!(name, "ping" | "attributionsrc" | "base") || contains_external_url(value) {
        return false;
    }
    if matches!(name, "srcset" | "imagesrcset") {
        // A comma can separate candidates or belong to a data URL. Keep
        // only single local resource attributes and omit source sets.
        return false;
    }
    if resource_attr(name) {
        return local_resource(value);
    }
    if matches!(name, "values" | "from" | "to" | "by")
        && [
            "set",
            "animate",
            "animateColor",
            "animateTransform",
            "animateMotion",
        ]
        .iter()
        .any(|tag| tag.eq_ignore_ascii_case(element.name()))
        && element.attr("attributeName").is_some_and(|target| {
            let target = target.to_ascii_lowercase();
            resource_attr(&target) || target == "style"
        })
    {
        return value.split(';').all(local_resource);
    }
    if value.contains('(') {
        let css = strip_css_comments(value);
        let mut input = ParserInput::new(&css);
        let mut resources = Vec::new();
        css_resources(&mut Parser::new(&mut input), &css, 0, false, &mut resources);
        return resources.into_iter().all(|(_, resource)| match resource {
            CssResource::Url(url) | CssResource::ImageString(url) => local_resource(&url),
            _ => false,
        });
    }
    true
}

fn subtree_text(node: ego_tree::NodeRef<'_, scraper::node::Node>) -> String {
    let mut text = String::new();
    for descendant in node.descendants() {
        if let scraper::node::Node::Text(value) = descendant.value() {
            text.push_str(value.deref());
        }
    }
    text
}

fn keep_attr(tag: &str, name: &str, value: &str, allow_remote_images: bool) -> bool {
    let name_l = name.to_ascii_lowercase();
    if name_l.starts_with("on") || name_l == "srcdoc" || name_l == "formaction" {
        return false;
    }
    if matches!(
        name_l.as_str(),
        "href" | "src" | "srcset" | "poster" | "background" | "lowsrc" | "dynsrc" | "xlink:href"
    ) {
        let normalized = normalize_resource_url(value).to_ascii_lowercase();
        if normalized.starts_with("javascript:") || normalized.starts_with("vbscript:") {
            return false;
        }
    }
    if image_attr_is_blocked(tag, &name_l, value, allow_remote_images) {
        return false;
    }
    allow_remote_images || !image_attr_is_remote(tag, &name_l, value)
}

fn rewrite_attr(tag: &str, name: &str, value: &str, allow_remote_images: bool) -> String {
    if name.eq_ignore_ascii_case("style") {
        return strip_remote_css_urls(value);
    }
    if name.eq_ignore_ascii_case("srcset") {
        return value
            .split(',')
            .filter(|part| !image_attr_is_blocked(tag, "srcset", part, allow_remote_images))
            .collect::<Vec<_>>()
            .join(",");
    }
    value.to_string()
}

/// `src` on any element, plus the other attributes that load an image.
/// Anchor `href` is a link, not an image, so it stays.
fn image_attr_is_remote(tag: &str, name: &str, value: &str) -> bool {
    match name {
        "src" | "poster" | "background" | "lowsrc" | "dynsrc" => is_remote_url(value),
        "srcset" => srcset_is_remote(value),
        // HTML parses `<image>` as `<img>`, so a remote href on either is an image.
        "href" | "xlink:href" if image_href_tag(tag) => is_remote_url(value),
        _ => false,
    }
}

fn image_href_tag(tag: &str) -> bool {
    ["img", "image", "use", "feimage"]
        .iter()
        .any(|name| tag.eq_ignore_ascii_case(name))
}

fn srcset_is_remote(value: &str) -> bool {
    value.split(',').any(is_remote_url)
}

/// Normalize an HTTP(S) image source as it appears in the sanitized Web page.
pub fn remote_image_url(value: &str) -> Option<String> {
    let value = value.trim();
    if value.len() > 4096 {
        return None;
    }
    let url = if value.starts_with("//") {
        url::Url::parse(&format!("https:{value}")).ok()?
    } else {
        url::Url::parse(value).ok()?
    };
    (matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && !targets_private_network(url.as_str()))
    .then(|| url.into())
}

/// Identify one canonical image source in a renderer handoff without putting
/// the original URL into the captured document.
pub fn remote_image_key(source: &str) -> String {
    let mut hash = DefaultHasher::new();
    source.hash(&mut hash);
    format!("{:016x}", hash.finish())
}

fn is_remote_url(value: &str) -> bool {
    let value = normalize_resource_url(value).to_ascii_lowercase();
    value.starts_with("http:")
        || value.starts_with("https:")
        || value.starts_with("//")
        || value.starts_with("file:")
}

/// URL parsers drop newlines and tabs, and CSS hex escapes decode before that.
/// `ht&#10;tps://` and `url(\68 ttp://...)` are both `http://` after this.
fn normalize_resource_url(value: &str) -> String {
    let decoded = decode_html_character_references(value);
    let unescaped = decode_css_escapes(&decoded);
    unescaped
        .chars()
        .filter(|ch| !is_ignorable_url_ws(*ch))
        .collect()
}

fn is_ignorable_url_ws(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n' | '\r' | '\u{000c}' | '\u{000b}')
}

fn decode_html_character_references(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let (ch, consumed) = decode_character_reference(&rest[start..]).unwrap_or(('&', 1));
        out.push(ch);
        rest = &rest[start + consumed..];
    }
    out.push_str(rest);
    out
}

fn decode_character_reference(input: &str) -> Option<(char, usize)> {
    let bytes = input.as_bytes();
    if bytes.first() != Some(&b'&') {
        return None;
    }
    if bytes.get(1) == Some(&b'#') {
        let (hex, digit_at) = if matches!(bytes.get(2), Some(b'x' | b'X')) {
            (true, 3)
        } else {
            (false, 2)
        };
        let mut end = digit_at;
        while end < bytes.len() && end - digit_at < 8 {
            let digit = bytes[end];
            let ok = if hex {
                digit.is_ascii_hexdigit()
            } else {
                digit.is_ascii_digit()
            };
            if !ok {
                break;
            }
            end += 1;
        }
        if end == digit_at {
            return None;
        }
        let digits = std::str::from_utf8(&bytes[digit_at..end]).ok()?;
        let code = if hex {
            u32::from_str_radix(digits, 16).ok()?
        } else {
            digits.parse().ok()?
        };
        if bytes.get(end) == Some(&b';') {
            end += 1;
        }
        let ch = match code {
            0 => '\u{FFFD}',
            value => char::from_u32(value).unwrap_or('\u{FFFD}'),
        };
        return Some((ch, end));
    }
    let mut end = 1;
    while end < bytes.len() && bytes[end].is_ascii_alphabetic() && end < 32 {
        end += 1;
    }
    if bytes.get(end) != Some(&b';') {
        return None;
    }
    let name = std::str::from_utf8(&bytes[1..end]).ok()?;
    let ch = match name.to_ascii_lowercase().as_str() {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{00A0}',
        "newline" => '\n',
        "tab" => '\t',
        _ => return None,
    };
    Some((ch, end + 1))
}

fn decode_css_escapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let Some(next) = chars.peek().copied() else {
            out.push('\\');
            break;
        };
        if next == '\n' || next == '\u{000c}' {
            chars.next();
            continue;
        }
        if next == '\r' {
            chars.next();
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            continue;
        }
        if next.is_ascii_hexdigit() {
            let mut hex = String::new();
            while hex.len() < 6 {
                let Some(digit) = chars.peek().copied() else {
                    break;
                };
                if !digit.is_ascii_hexdigit() {
                    break;
                }
                hex.push(digit);
                chars.next();
            }
            if let Some(whitespace) = chars.peek().copied()
                && is_css_whitespace(whitespace)
            {
                chars.next();
                if whitespace == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
            }
            let code = u32::from_str_radix(&hex, 16).unwrap_or(0);
            out.push(match code {
                0 => '\u{FFFD}',
                value => char::from_u32(value).unwrap_or('\u{FFFD}'),
            });
            continue;
        }
        out.push(chars.next().expect("peeked"));
    }
    out
}

fn is_css_whitespace(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n' | '\r' | '\u{000c}')
}

pub fn strip_remote_css_urls(css: &str) -> String {
    let mut out = String::new();
    serialize_css(css, &mut out, None, str::to_owned);
    out
}

fn strip_css_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut chars = css.chars().peekable();
    let mut quote = None;
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (_, '\\') => {
                out.push(ch);
                out.extend(chars.next());
                continue;
            }
            (None, '"' | '\'') => quote = Some(ch),
            (Some(open), ch) if ch == open => quote = None,
            (None, '/') if chars.next_if_eq(&'*').is_some() => {
                while let Some(ch) = chars.next() {
                    if ch == '*' && chars.next_if_eq(&'/').is_some() {
                        break;
                    }
                }
                continue;
            }
            _ => {}
        }
        out.push(ch);
    }
    out
}

enum CssResource {
    Remove,
    Url(String),
    ImageString(String),
    VariableCandidate,
    FluidWidth,
}

fn css_resources(
    css: &mut Parser<'_, '_>,
    source: &str,
    depth: usize,
    image_strings: bool,
    resources: &mut Vec<(Range<usize>, CssResource)>,
) {
    loop {
        let start = css.position().byte_index();
        let resource = match css.next_including_whitespace_and_comments() {
            Ok(Token::Dimension { value, unit, .. })
                if unit.eq_ignore_ascii_case("px")
                    && *value >= WEB_SNAPSHOT_WIDTH_LIMIT as f32
                    && css_width_property(source, start) =>
            {
                CssResource::FluidWidth
            }
            Ok(Token::Percentage { unit_value, .. })
                if *unit_value > 1. && css_width_property(source, start) =>
            {
                CssResource::FluidWidth
            }
            Ok(Token::AtKeyword(name)) if name.eq_ignore_ascii_case("import") => {
                let _ = css.parse_until_after(Delimiter::Semicolon, |rule| {
                    while rule.next().is_ok() {}
                    Ok::<_, ParseError<'_, ()>>(())
                });
                CssResource::Remove
            }
            Ok(Token::UnquotedUrl(url)) => CssResource::Url(url.to_string()),
            Ok(Token::Function(name)) if name.eq_ignore_ascii_case("url") => css
                .parse_nested_block(|args| {
                    Ok::<_, ParseError<'_, ()>>(args.expect_string()?.to_string())
                })
                .map_or(CssResource::Remove, CssResource::Url),
            Ok(Token::QuotedString(value)) if image_strings => {
                CssResource::ImageString(value.to_string())
            }
            // A standalone URL string can also become an image source via var().
            Ok(Token::QuotedString(value)) if contains_external_url(value) => {
                CssResource::VariableCandidate
            }
            Ok(Token::BadString(_)) if image_strings => CssResource::Remove,
            Ok(Token::BadUrl(_)) => CssResource::Remove,
            Ok(
                token @ (Token::Function(_)
                | Token::ParenthesisBlock
                | Token::SquareBracketBlock
                | Token::CurlyBracketBlock),
            ) => {
                let nested_images = match token {
                    Token::Function(name) => {
                        [
                            "image-set",
                            "-webkit-image-set",
                            "image",
                            "cross-fade",
                            "-webkit-cross-fade",
                        ]
                        .iter()
                        .any(|function| name.eq_ignore_ascii_case(function))
                            || image_strings && name.eq_ignore_ascii_case("var")
                    }
                    _ => false,
                };
                let _ = css.parse_nested_block(|nested| {
                    if depth < 64 {
                        css_resources(nested, source, depth + 1, nested_images, resources);
                    }
                    Ok::<_, ParseError<'_, ()>>(())
                });
                if depth < 64 {
                    continue;
                }
                CssResource::Remove
            }
            Ok(_) => continue,
            Err(_) => break,
        };
        resources.push((start..css.position().byte_index(), resource));
    }
}

fn css_declaration(css: &str, start: usize) -> Option<&str> {
    css[..start]
        .rsplit([';', '{', '}'])
        .next()?
        .split_once(':')
        .map(|(name, _)| name.trim())
}

fn css_width_property(css: &str, start: usize) -> bool {
    let Some((name, preceding)) = css[..start]
        .rsplit([';', '{', '}'])
        .next()
        .and_then(|part| part.split_once(':'))
    else {
        return false;
    };
    preceding.trim().is_empty()
        && (name.trim().eq_ignore_ascii_case("width")
            || name.trim().eq_ignore_ascii_case("min-width"))
}

fn serialize_css(
    css: &str,
    out: &mut String,
    images: Option<&mut Vec<(usize, Slot)>>,
    escape: impl Fn(&str) -> String,
) {
    serialize_css_with_property(css, None, out, images, escape);
}

fn serialize_css_with_property(
    css: &str,
    property: Option<&str>,
    out: &mut String,
    mut images: Option<&mut Vec<(usize, Slot)>>,
    escape: impl Fn(&str) -> String,
) {
    // Classify comment-split spellings before tokenizing. The tokenizer also
    // handles CSS escapes and keeps semicolons and parentheses inside strings.
    let css = strip_css_comments(css);
    let mut input = ParserInput::new(&css);
    let mut resources = Vec::new();
    css_resources(&mut Parser::new(&mut input), &css, 0, false, &mut resources);
    let mut from = 0;
    for (range, resource) in resources {
        let name = property.or_else(|| css_declaration(&css, range.start));
        if matches!(resource, CssResource::FluidWidth) && images.is_none() {
            continue;
        }
        if images.is_none()
            && matches!(resource, CssResource::VariableCandidate)
            && !name.is_some_and(|name| name.starts_with("--"))
        {
            continue;
        }
        if let CssResource::Url(value) | CssResource::ImageString(value) = &resource
            && (value.is_empty()
                || normalize_resource_url(value)
                    .to_ascii_lowercase()
                    .starts_with("data:image/"))
        {
            continue;
        }
        out.push_str(&escape(&css[from..range.start]));
        let quoted = matches!(resource, CssResource::ImageString(_));
        if let CssResource::Url(value) | CssResource::ImageString(value) = resource {
            let slot = images.as_deref_mut().filter(|slots| slots.len() < 48);
            if let Some(slots) = slot
                && name.is_some_and(|name| {
                    (quoted && name.starts_with("--"))
                        || matches!(
                            name.to_ascii_lowercase().as_str(),
                            "background"
                                | "background-image"
                                | "border-image"
                                | "border-image-source"
                                | "list-style-image"
                        )
                })
                && let Some(url) = remote_image_url(&value)
            {
                out.push_str(&escape(if quoted { "\"" } else { "url(\"" }));
                slots.push((out.len(), Slot::Image(url)));
                out.push_str(&escape(if quoted { "\"" } else { "\")" }));
            } else if quoted {
                out.push_str(&escape("\"\""));
            } else {
                out.push_str(" none ");
            }
        } else if matches!(resource, CssResource::FluidWidth) {
            out.push_str("100%");
        } else {
            out.push(' ');
        }
        from = range.end;
    }
    out.push_str(&escape(&css[from..]));
}

fn image_attr_is_blocked(tag: &str, name: &str, value: &str, allow_remote_images: bool) -> bool {
    match name {
        "src" | "poster" | "background" | "lowsrc" | "dynsrc" => {
            resource_is_disallowed(value, allow_remote_images)
        }
        "srcset" => value
            .split(',')
            .any(|part| resource_is_disallowed(part, allow_remote_images)),
        "href" | "xlink:href" if image_href_tag(tag) => {
            resource_is_disallowed(value, allow_remote_images)
        }
        _ => false,
    }
}

/// A remote image the reader has not allowed, or any loopback, private, or
/// link-local host. The web view is never given the latter.
fn resource_is_disallowed(value: &str, allow_remote_images: bool) -> bool {
    if targets_private_network(value) {
        return true;
    }
    !allow_remote_images && is_remote_url(value)
}

#[cfg(test)]
pub fn request_is_blocked_with(uri: &str, resolve: impl Fn(&str) -> Vec<IpAddr>) -> bool {
    let Ok(url) = url::Url::parse(uri) else {
        return false;
    };
    if url.scheme() != "http" && url.scheme() != "https" {
        return false;
    }
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ipv4_is_blocked(ip),
        Some(url::Host::Ipv6(ip)) => ipv6_is_blocked(ip),
        Some(url::Host::Domain(name)) => {
            let addresses = resolve(name);
            addresses.is_empty() || addresses.into_iter().any(address_is_blocked)
        }
        None => false,
    }
}

pub fn address_is_blocked(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ipv4_is_blocked(ip),
        IpAddr::V6(ip) => ipv6_is_blocked(ip),
    }
}

fn ipv4_is_blocked(ip: Ipv4Addr) -> bool {
    // IANA special-purpose address blocks, plus multicast. Sub-allocations
    // with global reachability still have protocol-specific purposes.
    matches!(
        ip.octets(),
        [0 | 10 | 127 | 224..=255, ..]
            | [100, 64..=127, ..]
            | [169, 254, ..]
            | [172, 16..=31, ..]
            | [192, 0, 0 | 2, _]
            | [192, 31, 196, _]
            | [192, 52, 193, _]
            | [192, 88, 99, _]
            | [192, 168, ..]
            | [192, 175, 48, _]
            | [198, 18 | 19, ..]
            | [198, 51, 100, _]
            | [203, 0, 113, _]
    )
}

fn ipv6_is_blocked(ip: Ipv6Addr) -> bool {
    // Require global unicast. This rules out mapped and compatible IPv4,
    // translation prefixes, loopback, ULA, link-local and multicast.
    !matches!(ip.segments()[0], 0x2000..=0x3fff)
        || matches!(
            ip.segments(),
            [0x2001, 0x0000..=0x01ff | 0x0db8, ..]
                | [0x2002, ..]
                | [0x2620, 0x004f, 0x8000, ..]
                | [0x3fff, 0x0000..=0x0fff, ..]
        )
}

pub fn targets_private_network(value: &str) -> bool {
    let Some(host) = resource_host(value) else {
        return false;
    };
    host_is_private(&host)
}

fn resource_host(value: &str) -> Option<String> {
    let normalized = normalize_resource_url(value).to_ascii_lowercase();
    let rest = normalized
        .strip_prefix("https://")
        .or_else(|| normalized.strip_prefix("http://"))
        .or_else(|| normalized.strip_prefix("//"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(rest) = hostport.strip_prefix('[') {
        rest.split(']').next()?.to_string()
    } else {
        hostport.split(':').next()?.to_string()
    };
    let host = host.trim_end_matches('.').to_string();
    (!host.is_empty()).then_some(host)
}

fn host_is_private(host: &str) -> bool {
    let host = percent_decode(host);
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    if let Some(octets) = parse_ipv4_url(&host) {
        return ipv4_is_blocked(Ipv4Addr::from(octets));
    }
    if host.contains(':')
        && let Some(groups) = parse_ipv6(&host)
    {
        return ipv6_is_blocked(Ipv6Addr::from(groups));
    }
    false
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && bytes[index + 1].is_ascii_hexdigit()
            && bytes[index + 2].is_ascii_hexdigit()
        {
            let hex = &bytes[index + 1..index + 3];
            let value =
                u8::from_str_radix(std::str::from_utf8(hex).unwrap_or("00"), 16).unwrap_or(0);
            out.push(value);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// [IPv4 parser](https://url.spec.whatwg.org/#concept-ipv4-parser): one to four
/// parts, a trailing dot ignored, `0x` hex, and the last part filling the rest.
fn parse_ipv4_url(host: &str) -> Option<[u8; 4]> {
    let mut parts: Vec<&str> = host.split('.').collect();
    if parts.last() == Some(&"") {
        parts.pop();
    }
    if parts.is_empty() || parts.len() > 4 || parts.iter().any(|part| part.is_empty()) {
        return None;
    }
    let mut numbers = Vec::with_capacity(parts.len());
    for part in &parts {
        numbers.push(parse_ipv4_number(part)?);
    }
    let len = numbers.len();
    if numbers[..len - 1].iter().any(|number| *number > 255) {
        return None;
    }
    let limit = 256u64.pow(u32::try_from(5 - len).unwrap_or(4));
    if numbers[len - 1] >= limit {
        return None;
    }
    let mut ipv4 = numbers[len - 1];
    for (counter, number) in numbers[..len - 1].iter().enumerate() {
        let shift = u32::try_from(3 - counter).unwrap_or(0);
        ipv4 += number * 256u64.pow(shift);
    }
    Some([
        ((ipv4 >> 24) & 0xff) as u8,
        ((ipv4 >> 16) & 0xff) as u8,
        ((ipv4 >> 8) & 0xff) as u8,
        (ipv4 & 0xff) as u8,
    ])
}

fn parse_ipv4_number(input: &str) -> Option<u64> {
    if input.is_empty() {
        return None;
    }
    let (radix, digits) = if input.len() >= 2
        && (input.as_bytes()[0] == b'0')
        && (input.as_bytes()[1] == b'x' || input.as_bytes()[1] == b'X')
    {
        (16, &input[2..])
    } else {
        (10, input)
    };
    if digits.is_empty() || !digits.chars().all(|ch| ch.is_digit(radix)) {
        return None;
    }
    u64::from_str_radix(digits, radix).ok()
}

fn parse_ipv6(host: &str) -> Option<[u16; 8]> {
    if host.matches("::").count() > 1 {
        return None;
    }
    let (left, right) = if let Some((left, right)) = host.split_once("::") {
        (left, Some(right))
    } else {
        (host, None)
    };
    let left_groups = ipv6_pieces(left)?;
    let right_groups = if let Some(right) = right {
        ipv6_pieces(right)?
    } else {
        Vec::new()
    };
    if right.is_none() {
        if left_groups.len() != 8 {
            return None;
        }
        let mut groups = [0u16; 8];
        groups.copy_from_slice(&left_groups);
        return Some(groups);
    }
    if left_groups.len() + right_groups.len() > 8 {
        return None;
    }
    let zeros = 8 - left_groups.len() - right_groups.len();
    let mut groups = [0u16; 8];
    for (index, group) in left_groups.iter().enumerate() {
        groups[index] = *group;
    }
    for (index, group) in right_groups.iter().enumerate() {
        groups[left_groups.len() + zeros + index] = *group;
    }
    Some(groups)
}

fn ipv6_pieces(part: &str) -> Option<Vec<u16>> {
    if part.is_empty() {
        return Some(Vec::new());
    }
    let mut pieces: Vec<&str> = part.split(':').collect();
    let mut groups = Vec::new();
    if pieces.last().is_some_and(|piece| piece.contains('.')) {
        let ipv4 = parse_ipv4_url(pieces.pop()?)?;
        for piece in &pieces {
            groups.push(hextet(piece)?);
        }
        groups.push(u16::from(ipv4[0]) << 8 | u16::from(ipv4[1]));
        groups.push(u16::from(ipv4[2]) << 8 | u16::from(ipv4[3]));
        return Some(groups);
    }
    for piece in pieces {
        groups.push(hextet(piece)?);
    }
    Some(groups)
}

fn hextet(piece: &str) -> Option<u16> {
    if piece.is_empty() || piece.len() > 4 {
        return None;
    }
    u16::from_str_radix(piece, 16).ok()
}

/// `<` would close the style element. A CSS escape keeps the stylesheet and
/// cannot smuggle `</STYLE>` or an `<img>` into the document.
fn escape_style(css: &str) -> String {
    css.replace('<', "\\3C ")
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn escape_attr(text: &str) -> String {
    escape(text).replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stripped_siblings_do_not_keep_reader_spacers() {
        let html = "<p>One</p><script></script><input><p id='spacer'>&nbsp;</p><p>Two</p>";
        let page = html::parse_html(&WebMail::prepare(html).page("light", |_| None));
        let selector = scraper::Selector::parse("#spacer").unwrap();
        let spacer = page.select(&selector).next().unwrap();
        assert_eq!(spacer.attr("data-fell-reader-spacer"), Some("hidden"));
    }

    #[test]
    fn only_trailing_spacing_is_folded_beside_visible_empty_nodes() {
        let html = concat!(
            "<div>Meet you there.</div><div id='interior'><br></div>",
            "<div><a id='link' href='https://harbor.test/map'><img id='image' src='cid:map'></a></div>",
            "<hr id='rule'><svg id='drawing'></svg><video id='movie'></video><canvas id='canvas'></canvas>",
            "<br id='break'><div id='spacer'><br></div><p id='paragraph'></p><span id='space'>&nbsp;</span>",
            "<div class='gmail_quote'><div>On Monday, Jo wrote:</div>",
            "<blockquote><p>Could you share the pier map?</p></blockquote></div>",
        );
        let folded = crate::fold_history(crate::html_to_document(html), "Re: Pier map");
        let mail = WebMail::prepare_with_history(html, &folded);
        assert!(mail.mapped_history());
        let page = html::parse_html(&mail.page("light", |_| None));
        for (id, expect_folded) in [
            ("interior", false),
            ("link", false),
            ("image", false),
            ("rule", false),
            ("drawing", false),
            ("movie", false),
            ("canvas", false),
            ("break", true),
            ("spacer", true),
            ("paragraph", true),
            ("space", true),
        ] {
            let element = page
                .root_element()
                .descendants()
                .filter_map(scraper::ElementRef::wrap)
                .find(|element| element.attr("id") == Some(id))
                .unwrap_or_else(|| panic!("missing {id}"));
            assert_eq!(
                element.attr("data-fell-folded").is_some(),
                expect_folded,
                "{id}"
            );
        }
    }

    #[test]
    fn a_leading_nontext_sibling_keeps_the_quote_wrapper_open() {
        let media =
            "<a id='link' href='https://harbor.test/map'><img src='cid:map'></a><hr id='rule'>";
        let quote = "<div class='gmail_quote' id='quote'><div>On Monday, Jo wrote:</div><blockquote>Could you share the pier map?</blockquote></div>";
        let style = WebTextStyle {
            family: None,
            size: 15.,
            foreground: 0,
            link: 0,
            border: 0x414868,
            inset: false,
        };
        for (contents, wrapper_folds) in [
            (format!("{media}{quote}"), false),
            (format!("<div>{media}{quote}</div>"), false),
            (format!("{quote}{media}"), true),
        ] {
            let html =
                format!("<div>Thursday works for me.</div><div id='wrapper'>{contents}</div>");
            let folded = crate::fold_history(crate::html_to_document(&html), "Re: Pier map");
            let mail = WebMail::prepare_with_history(&html, &folded);
            assert!(mail.mapped_history(), "{html}");
            let page = html::parse_html(&mail.page_with_style("light", Some(&style), |_| None));
            for (id, hidden) in [
                ("wrapper", wrapper_folds),
                ("quote", true),
                ("link", wrapper_folds),
                ("rule", wrapper_folds),
            ] {
                let selector = scraper::Selector::parse(&format!("#{id}")).unwrap();
                let element = page.select(&selector).next().unwrap();
                assert_eq!(
                    std::iter::once(element)
                        .chain(element.ancestors().filter_map(scraper::ElementRef::wrap))
                        .any(|node| node.attr("data-fell-folded").is_some()),
                    hidden,
                    "{id}: {html}"
                );
            }
        }
    }

    #[test]
    fn fold_styles_override_mail_on_elements_and_reader_spans() {
        let style = WebTextStyle {
            family: None,
            size: 15.,
            foreground: 0,
            link: 0,
            border: 0x414868,
            inset: false,
        };
        for (html, selector, original) in [
            (
                "<div>Thursday works.</div><blockquote style='display:block !important'>Could you share the pier map?</blockquote>",
                "blockquote",
                "display:block !important",
            ),
            (
                r#"<div>Thursday works.</div><blockquote style="display:block !important;x:'">Could you share the pier map?</blockquote>"#,
                "blockquote",
                "display:block !important;x:'",
            ),
            (
                r#"<div>Thursday works.</div><blockquote style="display:block !important;x:'\">Could you share the pier map?</blockquote>"#,
                "blockquote",
                "display:block !important;x:'\\",
            ),
            (
                "<div>Thursday works.</div><style>span[data-fell-folded] {display:block !important}</style>-- <br>Jo<br>Harbor office<br>harbor.test<div class='gmail_quote'>On Monday, Lee wrote:<blockquote>Could you share the pier map?</blockquote></div>",
                "span[data-fell-folded]",
                "",
            ),
        ] {
            let folded = crate::fold_history(crate::html_to_document(html), "Re: Pier map");
            let mail = WebMail::prepare_with_history(html, &folded);
            assert!(mail.mapped_history(), "{html}");
            let selector = scraper::Selector::parse(selector).unwrap();
            let closed = html::parse_html(&mail.page_with_style("light", Some(&style), |_| None));
            let open = html::parse_html(&mail.page("light", |_| None));
            let closed = closed.select(&selector).next().unwrap();
            let open = open.select(&selector).next().unwrap();
            assert!(closed.attr("data-fell-folded").is_some());
            assert_eq!(closed.attr("style"), Some("display:none !important"));
            assert_eq!(open.attr("style"), Some(original));
        }
    }

    #[test]
    fn the_rule_above_the_outlook_header_folds_with_its_quote() {
        let source = concat!(
            "<p>Thursday works.</p><hr id='authored'><hr id='outlook' style='display:inline-block;width:98%'>",
            "<div id='divRplyFwdMsg'><b>From:</b> Jo &lt;jo@example.test&gt;<br>",
            "<b>Sent:</b> Tuesday, November 17, 2026 14:31<br>",
            "<b>To:</b> Tessa &lt;tessa@example.test&gt;<br><b>Subject:</b> Pier map</div>",
            "<p>Could you share the pier map?</p>",
        );
        let folded = crate::fold_history(crate::html_to_document(source), "Re: Pier map");
        let mail = WebMail::prepare_with_history(source, &folded);
        assert!(mail.mapped_history());
        let page = html::parse_html(&mail.page("light", |_| None));
        let style = |id: &str| {
            page.select(&scraper::Selector::parse(id).unwrap())
                .next()
                .unwrap()
                .attr("data-fell-folded")
                .is_some()
        };
        assert!(style("#outlook"));
        assert!(!style("#authored"));
    }

    #[test]
    fn author_colors_use_light_paper_in_dark_mode() {
        for html in [
            "<body bgcolor='#fff'>Story</body>",
            "<body style='color:#555'>Story</body>",
            "<table bgcolor='#fff'><tr><td>Story</td></tr></table>",
            "<p style='background:#fff'>Story</p>",
            "<style>@media (max-width:600px){p, a:hover {color: #555}}</style><p>Story</p>",
            "<font color='#555'>Story</font>",
            "<body style='background-image:linear-gradient(#fff,#fff)'>Story</body>",
            "<body style='background-image:url(https://example.test/paper.png)'>Story</body>",
            "<p style='background-image:linear-gradient(#fff,#fff)'>Story</p>",
            "<style>p {background-image:linear-gradient(#fff,#fff)}</style><p>Story</p>",
            "<table background='https://example.test/paper.png'><tr><td>Story</td></tr></table>",
            "<body background='data:image/png;base64,AAAA'>Story</body>",
            "<p style='box-shadow:inset 0 0 0 1000px #fff'>Story</p>",
            "<style>p {box-shadow:inset 0 0 0 1000px #fff}</style><p>Story</p>",
            "<p style='-webkit-box-shadow:inset 0 0 0 1000px #fff'>Story</p>",
            "<style>p {border-image:linear-gradient(#fff,#fff) 1}</style><p>Story</p>",
            "<p style='border-image-source:linear-gradient(#fff,#fff)'>Story</p>",
            "<p style='background-image:url(https://example.test/paper.png)'>Story</p>",
        ] {
            let mail = WebMail::prepare(html);
            assert_eq!(
                mail.appearance("dark", 0x24283b),
                ("light", 0xffffff),
                "{html}"
            );
            let page = mail.page("dark", |_| None);
            assert!(
                page.contains(r#"name="color-scheme" content="light""#),
                "{html}"
            );
            assert!(page.contains("padding: 12px 14px"));
        }
    }

    #[test]
    fn no_paint_backgrounds_keep_the_theme() {
        for html in [
            "<body background=''>Story</body>",
            "<p style='background-image:none; box-shadow:none; background-color:transparent'>Story</p>",
            "<style>p{background-image:initial;box-shadow:unset}</style><p>Story</p>",
            "<p style='border-image:none;border-image-source:none;-webkit-box-shadow:transparent'>Story</p>",
        ] {
            assert!(!WebMail::prepare(html).has_author_colors(), "{html}");
        }
    }

    #[test]
    fn body_backgrounds_use_consent_slots_and_preserve_payload_case() {
        let mail = WebMail::prepare(concat!(
            "<body background='https://example.test/Paper.png' ",
            "style='background-image:url(data:image/png;base64,aBcD), ",
            "url(https://example.test/Texture.png); color: #FaFafa'>",
            "<table background='https://example.test/Table.png'><tr><td>Story</td></tr></table>",
        ));
        assert!(mail.has_remote_images());
        let blocked = mail.page("light", |_| None);
        assert!(!blocked.contains("example.test"));
        assert!(blocked.contains("data:image/png;base64,aBcD"));
        let mut urls = Vec::new();
        let allowed = mail.page("light", |url| {
            urls.push(url.to_owned());
            Some("data:image/png;base64,AbCd".into())
        });
        assert_eq!(
            urls,
            [
                "https://example.test/Paper.png",
                "https://example.test/Texture.png",
                "https://example.test/Table.png"
            ],
        );
        assert_eq!(allowed.matches("data:image/png;base64,AbCd").count(), 3);
    }

    #[test]
    fn over_budget_width_has_no_web_height_to_reserve() {
        let text = "A letter with several sentences and enough words to wrap at the pane width. "
            .repeat(80);
        for html in [
            "<table width='8180'><tr><td>Table</td></tr></table>".to_owned(),
            "<table><tr><td style='min-width:5000px'>Left</td><td style='min-width:5000px'>Right</td></tr></table>".to_owned(),
            "<table style='width:600em'><tr><td>Table</td></tr></table>".to_owned(),
            format!("<table width='8180'><tr><td>{text}</td></tr></table>"),
        ] {
            assert_eq!(WebMail::prepare(&html).estimated_height_with_style(440., None), None);
        }
    }

    #[test]
    fn a_tall_document_reserves_web_height_only_where_its_width_fits() {
        let tall = WebMail::prepare("<div style='width:600px;height:9000px'>Newsletter</div>");
        assert_eq!(
            tall.snapshot_height(432., None),
            Err(WebHeightLimit::ClippedWidth)
        );
        assert_eq!(tall.snapshot_height(680., None), Ok(8192.));
    }

    #[test]
    fn a_short_page_reserves_height_at_the_frame_width() {
        let mail = WebMail::prepare("<div style='width:600px;height:1800px'>Letter</div>");
        let style = WebTextStyle {
            family: None,
            size: 15.,
            foreground: 0,
            link: 0,
            border: 0x414868,
            inset: false,
        };
        assert_eq!(mail.estimated_height_with_style(400., Some(&style)), None);
        assert_eq!(
            mail.estimated_height_with_style(600., Some(&style)),
            Some(1820.)
        );
    }

    #[test]
    fn reading_rhythm_scales_with_ui_text() {
        for (size, pitch, paragraph_gap, list_gap) in [
            (13., 20.8, 13., 3.25),
            (15., 24., 15., 3.75),
            (18., 28.8, 18., 4.5),
        ] {
            assert!((ReaderText::Body.line_height(size) - pitch).abs() < 0.001);
            assert_eq!(reader_paragraph_gap(size), paragraph_gap);
            assert_eq!(reader_list_gap(size), list_gap);
        }
    }

    #[test]
    fn colorless_mail_uses_the_ui_font_and_respects_author_insets() {
        let plain = WebMail::prepare("<div>Booked.</div>");
        let style = WebTextStyle {
            family: Some("Inter".into()),
            size: 15.,
            foreground: 0xa9b1d6,
            link: 0x7aa2f7,
            border: 0x414868,
            inset: true,
        };
        let page = plain.page_with_style("dark", Some(&style), |_| None);
        assert!(
            plain
                .page("dark", |_| None)
                .contains("font-size: 15px; line-height: 1.6;")
        );
        assert_eq!(plain.appearance("dark", 0x24283b), ("dark", 0x24283b));
        assert!(page.contains(r#"font-family: "Inter", system-ui, sans-serif"#));
        assert!(page.contains("font-size: 15px; line-height: 1.6; color: #a9b1d6"));
        assert!(page.contains("a:any-link { color: #7aa2f7; }"));
        let bigger = WebTextStyle {
            size: 20.,
            ..style.clone()
        };
        let estimated = |style| {
            plain
                .estimated_height_with_style(440., Some(style))
                .unwrap()
        };
        assert!((estimated(&bigger) - estimated(&style) - 8.).abs() < 0.001);
        let flush = WebTextStyle {
            inset: false,
            ..style.clone()
        };
        assert!(
            !plain
                .page_with_style("dark", Some(&flush), |_| None)
                .contains("padding: 12px 14px")
        );
        assert_eq!(plain.estimated_height(440.), estimated(&style));
        assert_eq!(
            plain.estimated_height(440.) - estimated(&flush),
            2. * layout::BODY_PAD_Y - layout::READER_BOTTOM_PAD,
        );
        assert!(page.contains("padding: 12px 14px"));
        for html in [
            "<body style='padding-top:6px'><div>Booked.</div></body>",
            "<style>.note, td {padding-top:6px}</style><body class='note'><div>Booked.</div></body>",
            "<body style='margin-top:6px'><div>Booked.</div></body>",
            "<style>body {margin-top:6px}</style><body><div>Booked.</div></body>",
        ] {
            let mail = WebMail::prepare(html);
            assert!(!mail.page("dark", |_| None).contains("padding: 12px 14px"));
            assert_eq!(
                plain.estimated_height(440.) - mail.estimated_height(440.),
                18.
            );
        }
    }

    #[test]
    fn colorless_headings_take_a_pitch_from_their_own_size() {
        let style = WebTextStyle {
            family: None,
            size: 15.,
            foreground: 0,
            link: 0,
            border: 0,
            inset: false,
        };
        let page =
            WebMail::prepare("<h1>Harbour</h1>").page_with_style("light", Some(&style), |_| None);
        assert!(page.contains(":where(h1, h2, h3, h4, h5, h6) { line-height: 1.25; }"));
        // The native reader's heading sizes, whatever the UI size.
        assert!(page.contains(
            ":where(h1) { font-size: 20px; } :where(h2) { font-size: 18px; } \
             :where(h3, h4, h5, h6) { font-size: 16px; }"
        ));
        let words = "Saturday harbour walk route tide times and what to bring ".repeat(3);
        let estimate = |html: &str, size: f32| {
            WebMail::prepare(html)
                .estimated_height_with_style(
                    240.,
                    Some(&WebTextStyle {
                        size,
                        ..style.clone()
                    }),
                )
                .unwrap()
        };
        for size in [15., 20.] {
            // A heading measures as text at the native reader's size with a
            // unitless 1.25, whatever the UI size.
            for (tag, px) in ["h1", "h2", "h3", "h4", "h5", "h6"]
                .into_iter()
                .zip(READER_HEADING_SIZES)
            {
                assert_eq!(
                    estimate(&format!("<{tag} style='margin:0'>{words}</{tag}>"), size),
                    estimate(
                        &format!("<div style='font-size:{px}px;line-height:1.25'>{words}</div>"),
                        size,
                    ),
                    "{tag} at {size}px",
                );
            }
            // A heading in a zero-size wrapper still takes the reader's size,
            // as WebKit paints it.
            assert_eq!(
                estimate(
                    &format!("<div style='font-size:0'><h2 style='margin:0'>{words}</h2></div>"),
                    size
                ),
                estimate(
                    &format!("<div style='font-size:18px;line-height:1.25'>{words}</div>"),
                    size,
                ),
                "zero-size wrapper at {size}px",
            );
            // A sender's size the estimate can't read is never taken for the
            // reader's: `inherit` from a 30 px parent reserves at least that.
            assert!(
                estimate(
                    &format!(
                        "<div style='font-size:30px'><h2 style='margin:0;font-size:inherit'>{words}</h2></div>"
                    ),
                    size
                ) >= estimate(
                    &format!("<div style='font-size:30px;line-height:1.25'>{words}</div>"),
                    size,
                ),
                "inherit at {size}px",
            );
            // The sender's own heading size still wins.
            assert_eq!(
                estimate(
                    &format!("<style>h2 {{ margin: 0; font-size: 2em }}</style><h2>{words}</h2>"),
                    size
                ),
                estimate(
                    &format!("<div style='font-size:2em;line-height:1.25'>{words}</div>"),
                    size,
                ),
                "authored h2 at {size}px",
            );
            // A larger run in prose follows the unitless body line height.
            assert_eq!(
                estimate(&format!("<div style='font-size:2em'>{words}</div>"), size),
                estimate(
                    &format!("<div style='font-size:2em;line-height:1.6'>{words}</div>"),
                    size
                ),
            );
        }
        // The sender's own heading line height still wins.
        assert_eq!(
            estimate(
                &format!("<style>h1 {{ margin: 0; line-height: 20px }}</style><h1>{words}</h1>"),
                15.
            ),
            estimate(
                &format!("<div style='font-size:20px;line-height:20px'>{words}</div>"),
                15.
            ),
        );
        // So does a keyword: `inherit` keeps the body's unitless 1.6, and
        // `revert` falls back to the user agent, which inherits it too.
        for keyword in ["inherit", "unset", "revert", "revert-layer"] {
            assert!(
                estimate(
                    &format!(
                        "<style>h1 {{ margin: 0; line-height: {keyword} }}</style><h1>{words}</h1>"
                    ),
                    15.,
                ) >= estimate(
                    &format!("<div style='font-size:20px;line-height:1.6'>{words}</div>"),
                    15.
                ),
                "{keyword}",
            );
        }
        // Mail with its own colours gets no reader stylesheet.
        let authored = WebMail::prepare("<h1 style='color:#123456'>Harbour</h1>");
        assert!(authored.has_author_colors());
        assert!(
            !authored
                .page_with_style("light", Some(&style), |_| None)
                .contains("line-height: 1.25")
        );
    }

    #[test]
    fn colorless_headings_take_the_native_gaps() {
        let style = WebTextStyle {
            family: None,
            size: 15.,
            foreground: 0,
            link: 0,
            border: 0,
            inset: false,
        };
        let page =
            WebMail::prepare("<h2>Harbour</h2>").page_with_style("light", Some(&style), |_| None);
        assert!(page.contains(":where(h1, h2, h3, h4, h5, h6) { margin-block: 15px 5.25px; }"));
        assert!(page.contains(":where(:is(p, ul, ol, h1, h2, h3, h4, h5, h6):last-child)"));
        for size in [15., 20.] {
            let estimate = |html: &str| {
                WebMail::prepare(html)
                    .estimated_height_with_style(
                        600.,
                        Some(&WebTextStyle {
                            size,
                            ..style.clone()
                        }),
                    )
                    .unwrap()
            };
            let gap = reader_paragraph_gap(size);
            let below = size * READER_HEADING_GAP_BELOW;
            let prose = "<p>Plans for the weekend.</p>";
            let flat = "<div style='font-size:18px;line-height:1.25'>Harbour walk</div>";
            // One paragraph gap above a heading and 0.35 em under it, as
            // the native reader spaces them.
            let between = estimate(&format!("{prose}<h2>Harbour walk</h2>{prose}"));
            let stacked = estimate(&format!("{prose}{flat}{prose}"));
            assert!(
                (between - stacked - below).abs() < 0.01,
                "{size}px: {between} vs {stacked}"
            );
            // A last heading keeps nothing under it.
            assert!(
                (estimate(&format!("{prose}<h2>Harbour walk</h2>"))
                    - estimate(&format!("{prose}{flat}")))
                .abs()
                    < 0.01
            );
            // Above it, the gap collapses with the paragraph's own.
            assert!(
                (estimate("<div>Plans</div><h2>Harbour walk</h2>")
                    - estimate(&format!("<div>Plans</div>{flat}"))
                    - gap)
                    .abs()
                    < 0.01
            );
        }
        // A heading that opens the mail starts at the top, as the native
        // reader's first block does: `body > :first-child` has no margin.
        let estimate = |html: &str| {
            WebMail::prepare(html)
                .estimated_height_with_style(600., Some(&style))
                .unwrap()
        };
        let flat = "<div style='font-size:18px;line-height:1.25'>Harbour walk</div>";
        assert!(
            (estimate("<h2>Harbour walk</h2><p>Plans.</p>")
                - estimate(&format!("{flat}<p>Plans.</p>"))
                - 15. * READER_HEADING_GAP_BELOW)
                .abs()
                < 0.01
        );
        // So does one inside the wrappers Gmail writes around a message.
        for wrap in [
            "<div dir='ltr'>{}</div>",
            "<div><div dir='ltr'>{}</div></div>",
        ] {
            let wrapped = |inner: &str| wrap.replace("{}", inner);
            assert!(
                (estimate(&wrapped("<h2>Harbour walk</h2><p>Plans.</p>"))
                    - estimate(&wrapped(&format!("{flat}<p>Plans.</p>")))
                    - 15. * READER_HEADING_GAP_BELOW)
                    .abs()
                    < 0.01,
                "{wrap}"
            );
        }
        let page =
            |html: &str| WebMail::prepare(html).page_with_style("light", Some(&style), |_| None);
        assert!(page("<h2>Harbour</h2>").contains(":where([data-fell-reader-opening])"));
        assert!(
            page("<div dir='ltr'><h2>Harbour</h2></div>").contains("<h2 data-fell-reader-opening")
        );
        // Text before it, even bare in the wrapper, keeps the gap above.
        for html in [
            "<div dir='ltr'>Plans.<h2>Harbour</h2></div>",
            "Plans.<h2>Harbour</h2>",
            "Plans.<div><h2>Harbour</h2></div>",
            "<div><span>Plans.</span><h2>Harbour</h2></div>",
        ] {
            assert!(!page(html).contains("data-fell-reader-opening>"), "{html}");
            assert!(
                !page(html).contains("<h2 data-fell-reader-opening"),
                "{html}"
            );
        }
        assert!(
            (estimate("<div dir='ltr'>Plans.<h2>Harbour walk</h2></div>")
                - estimate(&format!("<div dir='ltr'>Plans.{flat}</div>"))
                - 15.)
                .abs()
                < 0.01
        );
        assert!(
            (estimate("Plans.<h2>Harbour walk</h2>") - estimate(&format!("Plans.{flat}")) - 15.)
                .abs()
                < 0.01
        );
        // The serializer unwraps a form, so it is not a wrapper.
        assert!(
            page("<form><div><div><h2>Harbour</h2></div></div></form>")
                .contains("<h2 data-fell-reader-opening")
        );
        // A quote that opens the mail starts at the top too.
        assert!(
            (estimate("<blockquote><h2>Harbour walk</h2><p>Plans.</p></blockquote>")
                - estimate(&format!("<blockquote>{flat}<p>Plans.</p></blockquote>"))
                - 15. * READER_HEADING_GAP_BELOW)
                .abs()
                < 0.01
        );
        // A heading after text in another wrapper keeps its gap.
        assert!(
            (estimate("<div>Plans.</div><div><h2>Harbour walk</h2></div>")
                - estimate(&format!("<div>Plans.</div><div>{flat}</div>"))
                - 15.)
                .abs()
                < 0.01
        );
        // Above folded history, a heading ends the visible mail and keeps
        // nothing under it, as a paragraph does.
        let quote = concat!(
            "<div class='gmail_quote'><div>On Monday, Jo wrote:</div>",
            "<blockquote><p>Could you share the pier map?</p></blockquote></div>",
        );
        let collapsed = |heading: &str| {
            let html = format!("<p>Plans for the weekend.</p>{heading}{quote}");
            let folded = crate::fold_history(crate::html_to_document(&html), "Re: Pier map");
            let mail = WebMail::prepare_with_history(&html, &folded);
            assert!(mail.mapped_history());
            let page = mail.page_with_style("light", Some(&style), |_| None);
            assert!(page.contains(
                ":is(p, ul, ol, h1, h2, h3, h4, h5, h6):nth-last-child(1 of :not([data-fell-folded]))"
            ));
            mail.estimated_height_with_style(600., Some(&style))
                .unwrap()
        };
        // The paragraph's gap is above both; nothing is under either.
        let [heading, plain] = [collapsed("<h2>Harbour walk</h2>"), collapsed(flat)];
        assert!((heading - plain).abs() < 0.01, "{heading} vs {plain}");
        // The sender's own heading margins still win.
        let authored =
            "<style>h2 { margin: 0 }</style><p>Plans.</p><h2>Harbour walk</h2><p>Plans.</p>";
        let flat = "<p>Plans.</p><div style='font-size:18px;line-height:1.25'>Harbour walk</div><p>Plans.</p>";
        let estimate = |html: &str| {
            WebMail::prepare(html)
                .estimated_height_with_style(600., Some(&style))
                .unwrap()
        };
        assert!((estimate(authored) - estimate(flat)).abs() < 0.01);
    }

    #[test]
    fn the_reader_measures_the_same_gap_with_a_newline_separated_spacer() {
        let html = include_str!("../fixtures/web-newline-spacers.html");
        let plain = "<p>Bring the tide chart.</p><p>Meet at the harbor office.</p>";
        let style = WebTextStyle {
            family: None,
            size: 15.,
            foreground: 0,
            link: 0,
            border: 0,
            inset: false,
        };
        let with_spacer = WebMail::prepare(html);
        assert!(
            with_spacer
                .page_with_style("light", Some(&style), |_| None)
                .contains("<p data-fell-reader-spacer=\"hidden\">")
        );
        assert_eq!(
            with_spacer.estimated_height_with_style(432., Some(&style)),
            WebMail::prepare(plain).estimated_height_with_style(432., Some(&style)),
        );
    }

    #[test]
    fn the_reader_reserves_the_list_gap_and_wraps_items_inside_the_indent() {
        let style = WebTextStyle {
            family: None,
            size: 15.,
            foreground: 0,
            link: 0,
            border: 0,
            inset: false,
        };
        let estimate = |html| {
            WebMail::prepare(html)
                .estimated_height_with_style(120., Some(&style))
                .unwrap()
        };
        let list = "<ul><li>aaaa aaaa aaaa</li></ul>";
        let intro = format!("<div>Intro</div>{list}");
        let hidden = format!("<div hidden>Intro</div>{list}");
        let reset = format!("<style>* {{ margin: 0 }}</style>{intro}");
        let flush = intro.replace("<ul>", "<ul style='padding-inline-start:0'>");
        assert_eq!(estimate(&intro) - estimate(list), 24. + 15.);
        assert_eq!(estimate(&intro) - estimate(&flush), 24.);
        assert_eq!(estimate(&hidden), estimate(list));
        // The reset sets both the list's top margin and the body's spacing.
        assert_eq!(
            estimate(&intro) - estimate(&reset),
            15. + layout::READER_BOTTOM_PAD
        );
    }

    #[test]
    fn simple_root_list_bullets_use_the_reader_marker_without_overriding_author_styles() {
        let html = "<ul><li>One<ul><li>Nested</li></ul></li></ul>";
        let page = WebMail::prepare(html).page("dark", |_| None);
        assert_eq!(page.matches(" data-fell-reader-bullet").count(), 1);
        assert!(page.contains("<ul data-fell-reader-compact-list data-fell-reader-bullet"));
        for html in [
            "<style>ul { list-style: square }</style><ul><li>One</li></ul>",
            "<div style='list-style-type:square'><ul><li>One</li></ul></div>",
            "<ul><li style='position:absolute'>One</li></ul>",
            "<ul><li><span style='font-size:28px'>One</span></li></ul>",
            "<ul><li><h3>Heading</h3></li></ul>",
            "<ul data-fell-reader-bullet style='list-style:square'><li>One</li></ul>",
        ] {
            let page = WebMail::prepare(html).page("dark", |_| None);
            assert!(!page.contains(" data-fell-reader-bullet"), "{page}");
        }
    }

    #[test]
    fn an_inherited_author_list_style_keeps_its_own_markers() {
        let html = "<div style='list-style-type:lower-alpha'><ol><li>One</li></ol></div>";
        assert!(!WebMail::prepare(html).has_reader_decimal_lists());
        assert!(WebMail::prepare("<ol><li>One</li></ol>").has_reader_decimal_lists());
    }

    #[test]
    fn webview_html_strips_script_and_remote_images() {
        let html = r#"<p onclick="alert(1)">Hi</p><script>alert(1)</script><img src="https://cdn.example/a.png" alt="hero"><img src="data:image/png;base64,aaaa" alt="dot"><a href="javascript:alert(1)">x</a>"#;
        let clean = sanitize_html(html, false);
        assert!(!clean.to_ascii_lowercase().contains("<script"));
        assert!(!clean.contains("onclick"));
        assert!(!clean.contains("https://cdn.example"));
        assert!(!clean.contains("javascript:"));
        assert!(clean.contains("data:image/png"));
        assert!(clean.contains("hero"));
        let wrapped = WebMail::prepare(html).page("dark", |_| None);
        assert!(wrapped.contains("script-src 'none'"));
        assert!(!wrapped.contains("fell-chrome"));
        assert!(!wrapped.contains("<title>"));
        let unwrapped = sanitize_html(
            "<form><p>Hello</p><input><button>Go</button><textarea>x</textarea></form><noscript><p>Fallback</p></noscript>",
            false,
        );
        assert!(unwrapped.contains("Hello"));
        assert!(unwrapped.contains("<p>Fallback</p>"), "{unwrapped}");
        assert!(!unwrapped.contains("&lt;p&gt;"), "{unwrapped}");
        assert!(!unwrapped.contains("<form"));
        assert!(!unwrapped.contains("<input"));
        assert!(!unwrapped.contains("<button"));
        assert!(!unwrapped.contains("<textarea"));
        let fallback = sanitize_html(
            r#"<iframe src="https://example.com/x"><p>Thursday at 3pm</p></iframe><object data="https://example.com/y"><p>Friday at 4</p></object>"#,
            true,
        );
        assert!(fallback.contains("<p>Thursday at 3pm</p>"), "{fallback}");
        assert!(fallback.contains("<p>Friday at 4</p>"), "{fallback}");
        assert!(!fallback.contains("<iframe"), "{fallback}");
        assert!(!fallback.contains("<object"), "{fallback}");
        assert!(!fallback.contains("example.com"), "{fallback}");
    }

    #[test]
    fn only_image_locations_enter_the_explicit_fetch_path() {
        let mail = WebMail::prepare(
            r#"
           <style>@import url(https://example.test/style);
             @font-face { font-family: test; src: url(https://example.test/font); }
             p { background: url(https://example.test/background); }</style>
           <link rel=prefetch href=https://example.test/prefetch>
           <p><img src=https://example.test/hero><a href=https://example.test/link>Link</a></p>
        "#,
        );
        assert!(mail.has_remote_images());
        let blocked = mail.page("light", |_| None);
        assert!(!blocked.contains("example.test/hero"));
        assert!(!blocked.contains("example.test/background"));
        let mut urls = Vec::new();
        let allowed = mail.page("light", |url| {
            urls.push(url.to_owned());
            Some("data:image/png;base64,AAAA".into())
        });
        assert_eq!(
            urls,
            [
                "https://example.test/background",
                "https://example.test/hero"
            ]
        );
        assert_eq!(allowed.matches("data:image/png").count(), 2);
        assert!(allowed.contains("img-src data: cid:"));
    }

    #[test]
    fn quoted_css_images_are_empty_until_consented() {
        for declaration in [
            r#"background: image-set("https://cdn.example.test/a" 1x)"#,
            r#"background: -webkit-image-set(url("") 1x, "https://cdn.example.test/a" 2x)"#,
            r#"background: image("https://cdn.example.test/a")"#,
            r#"background: cross-fade("https://cdn.example.test/a", red)"#,
            r#"--y: image-set("https://cdn.example.test/a" 1x); background: var(--y)"#,
            r#"background: IMAGE-SET(var(--y, "https://cdn.example.test/a") 1x)"#,
        ] {
            for html in [
                format!("<style>p {{ {declaration} }}</style><p>Body</p>"),
                format!("<p style='{declaration}'>Body</p>"),
            ] {
                let mail = WebMail::prepare(&html);
                let blocked = mail.page("light", |_| None);
                assert!(!blocked.contains("https://"), "{blocked}");
                assert!(mail.has_remote_images(), "{html}");
                let allowed = mail.page("light", |url| {
                    assert_eq!(url, "https://cdn.example.test/a");
                    Some("data:image/png;base64,AAAA".into())
                });
                assert!(allowed.contains("data:image/png;base64,AAAA"), "{allowed}");
            }
        }
        let page = WebMail::prepare(
            r#"<style>p {--y: "https://cdn.example.test/a"; background: image-set(var(--y) 1x, "data:image/png;base64,AAAA" type("image/png") 2x);}</style>"#,
        )
        .page("light", |_| None);
        assert!(!page.contains("https://"), "{page}");
        assert!(page.contains(r#""data:image/png;base64,AAAA" type("image/png")"#));
    }

    #[test]
    fn blocked_images_keep_layout_hints() {
        let mail = WebMail::prepare(
            r#"<img src="https://cdn.example.test/hero" width="420" height="240" style="max-width: 90%" alt="Harbor &amp; &quot;Pier&quot; &lt;map&gt;"><img src="https://cdn.example.test/card" width="240">"#,
        );
        let page = mail.page("light", |_| None);
        let dom = crate::html::parse_html(&page);
        assert!(!page.contains("<img"));
        let images: Vec<_> = dom
            .select(&scraper::Selector::parse("span[role=img]").unwrap())
            .collect();
        assert_eq!(images.len(), 2);
        assert_eq!(
            images[0].attr("aria-label"),
            Some("Image blocked · Harbor & \"Pier\" <map>")
        );
        assert_eq!(
            images[0].attr("data-fell-image-caption"),
            Some("Harbor & \"Pier\" <map>")
        );
        assert_eq!(images[0].attr("width"), Some("420"));
        assert_eq!(images[0].attr("height"), Some("240"));
        assert_eq!(images[0].attr("style"), Some("max-width: 90%"));
        assert_eq!(images[1].attr("aria-label"), Some("Image blocked"));
        assert_eq!(images[1].attr("width"), Some("240"));
        let allowed = mail.page("light", |_| Some("data:image/png;base64,AAAA".into()));
        assert_eq!(
            allowed
                .matches("<img src=\"data:image/png;base64,AAAA\"")
                .count(),
            2
        );
        assert!(allowed.contains("alt=\"Harbor &amp; &quot;Pier&quot; &lt;map&gt;\""));
        assert!(!allowed.contains("<span data-fell-image-tile"));
        assert_eq!(allowed.matches("data-fell-remote-raster=").count(), 2);
        assert!(!allowed.contains("https://"));
    }

    #[test]
    fn image_tiles_leave_no_text_after_the_closing_tag() {
        let remote = WebMail::prepare(
            "<p>Before<img src='https://cdn.example.test/map' width='100%'>After</p>",
        );
        let cid = WebMail::prepare("<p>Before<img src='cid:map' width='100%'>After</p>");
        for (label, page) in [
            ("blocked remote", remote.page("light", |_| None)),
            (
                "unresolved CID",
                cid.page("light", |_| panic!("CID is local")),
            ),
            (
                "failed download",
                remote.page_with_remote_images("light", None, |url| {
                    assert_eq!(url, "https://cdn.example.test/map");
                    None
                }),
            ),
        ] {
            assert!(page.contains("</span>After</p>"), "{label}\n{page}");
        }
        let failed = remote.page_with_remote_images("light", None, |_| None);
        assert!(failed.contains("aria-label=\"Image unavailable\""));
        assert!(failed.contains("data-fell-image-caption=\"Image unavailable\""));
    }

    #[test]
    fn unresolved_cid_uses_the_blocked_tile_without_adding_a_fetch() {
        let mail = WebMail::prepare(
            "<img src='CID:map' srcset='cid:other' width='120' height='80' alt='Pier map'>",
        );
        assert!(!mail.has_remote_images());
        let page = html::parse_html(&mail.page("light", |_| panic!("CID is local")));
        let image = page
            .select(&scraper::Selector::parse("span[role=img]").unwrap())
            .next()
            .unwrap();
        assert_eq!(image.attr("src"), None);
        assert_eq!(image.attr("srcset"), None);
        assert_eq!(image.attr("aria-label"), Some("Inline image · Pier map"));
        assert_eq!(image.attr("width"), Some("120"));
        assert_eq!(image.attr("height"), Some("80"));
    }

    #[test]
    fn allowing_images_keeps_https_src() {
        let html = r#"<img src="https://cdn.example/a.png" alt="hero"><table><tr><td background="https://cdn.example/bg.png"></td></tr></table><video poster="https://cdn.example/poster.png"></video>"#;
        let clean = sanitize_html(html, true);
        assert!(clean.contains("https://cdn.example/a.png"));
        assert!(clean.contains("https://cdn.example/bg.png"));
        assert!(clean.contains("https://cdn.example/poster.png"));
        let local = sanitize_html(
            r#"<img src="http://127.0.0.1/x" alt="a"><img src="http://169.254.169.254/latest" alt="b"><img src="http://10.1.2.3/c" alt="c"><img src="http://[::1]/d" alt="d"><style>@import "http://192.168.0.1/e.css"; i { background: \75 rl(http://172.16.0.1/f.png); }</style>"#,
            true,
        );
        assert!(!local.contains("127.0.0.1"), "{local}");
        assert!(!local.contains("169.254.169.254"), "{local}");
        assert!(!local.contains("10.1.2.3"), "{local}");
        assert!(!local.contains("::1"), "{local}");
        assert!(!local.contains("192.168.0.1"), "{local}");
        assert!(!local.contains("172.16.0.1"), "{local}");
    }

    #[test]
    fn remote_image_urls_are_normalized_before_the_check() {
        assert!(is_remote_url("ht\ntps://tracker.example/p.png"));
        assert!(is_remote_url("ht&#10;tps://tracker.example/p.png"));
        assert!(is_remote_url("ht&#x0A;tps://tracker.example/p.png"));
        assert!(is_remote_url("ht&NewLine;tps://tracker.example/p.png"));
        assert!(is_remote_url(r"\68 ttp://tracker.example/p.png"));
        assert!(is_remote_url(r"\000068ttp://tracker.example/p.png"));
        assert!(!is_remote_url("data:image/png;base64,aaaa"));
        assert!(!is_remote_url("notes.png"));

        let html = concat!(
            r#"<img src="ht&#10;tps://tracker.example/a.png" alt="a">"#,
            r#"<img srcset="ht&#10;tps://tracker.example/f.png 1x">"#,
            r#"<table><tr><td background="https://tracker.example/b.png"></td></tr></table>"#,
            r#"<video poster="https://tracker.example/c.png"></video>"#,
            r#"<source src="https://tracker.example/g.png">"#,
            r#"<style>b { background: url(\68 ttp://tracker.example/d.png); }</style>"#,
            r#"<style>@import "https://tracker.example/a.css"; @import url(https://tracker.example/b.css); i { background: \75 rl(https://tracker.example/c.png); }</style>"#,
            r#"<img src="http://127.0.0.1/secret" alt="loop">"#,
            r#"<img src="http://169.254.169.254/latest" alt="meta">"#,
            r#"<p style="background:url(\68 ttp://tracker.example/e.png)">x</p>"#,
            r#"<image href="https://tracker.example/h.png"></image>"#,
            r#"<a href="https://example.com/read">Read</a>"#,
            r#"<a href="java&#10;script:alert(1)">no</a>"#,
            r#"<img src="data:image/png;base64,aaaa" alt="dot">"#,
            r#"<table><tr><td background="notes.png"></td></tr></table>"#,
        );
        let clean = sanitize_html(html, false);
        assert!(!clean.contains("tracker.example"), "{clean}");
        assert!(
            !clean.to_ascii_lowercase().contains("javascript:"),
            "{clean}"
        );
        assert!(clean.contains("https://example.com/read"), "{clean}");
        assert!(clean.contains("data:image/png"), "{clean}");
        assert!(clean.contains("notes.png"), "{clean}");
        let mut nested = String::new();
        for _ in 0..2_000 {
            nested.push_str("<div>");
        }
        nested.push_str("Still here");
        for _ in 0..2_000 {
            nested.push_str("</div>");
        }
        let deep = sanitize_html(&nested, false);
        assert!(deep.contains("Still here"), "{deep}");
        assert!(!deep.contains("&lt;div"), "{deep}");
        assert!(clean.contains(">x<") || clean.contains(">x</p>"), "{clean}");
    }

    #[test]
    fn svg_and_math_keep_their_markup() {
        let svg = sanitize_html(
            r#"<svg viewBox="0 0 10 10"><path d="M0 0"></path><script>alert(1)</script></svg>"#,
            false,
        );
        assert!(svg.contains("<svg"), "{svg}");
        assert!(svg.contains("<path"), "{svg}");
        assert!(!svg.to_ascii_lowercase().contains("<script"), "{svg}");
        let math = sanitize_html("<math><mi>x</mi></math>", false);
        assert!(math.contains("<math"), "{math}");
        assert!(math.contains("<mi"), "{math}");
        assert!(math.contains("</math>"), "{math}");
    }

    #[test]
    fn offline_page_omits_external_svg_and_attribute_resources() {
        let cases = [
            r#"<svg><feImage href="https://probe.invalid/image"/></svg>"#,
            r#"<svg><feImage xlink:href="//probe.invalid/xlink"/></svg>"#,
            r#"<svg><textPath href="HTTP://probe.invalid/path">Text</textPath></svg>"#,
            r#"<svg><linearGradient href="https://probe.invalid/gradient"/></svg>"#,
            r#"<svg><pattern href="file:///probe.png"/></svg>"#,
            r#"<svg><filter href="relative-probe.svg#filter"/></svg>"#,
            r#"<svg><mpath href="https://probe.invalid/motion"/></svg>"#,
            r#"<svg><cursor href="//probe.invalid/cursor"/></svg>"#,
            r#"<svg><font-face-uri href="https://probe.invalid/font"/></svg>"#,
            r#"<svg><path fill="url(https://probe.invalid/fill)"/></svg>"#,
            r#"<svg><path stroke="url(file:///probe.png)"/></svg>"#,
            r#"<svg><path filter="url(//probe.invalid/filter)"/></svg>"#,
            r#"<svg><path mask="url('relative-probe.svg#mask')"/></svg>"#,
            r#"<svg><path clip-path="url(ht&#10;tps://probe.invalid/clip)"/></svg>"#,
            r#"<svg><set attributeName="href" to="relative-probe.svg"/></svg>"#,
            r#"<svg><set to="url(file:///probe.png)"/></svg>"#,
            r##"<svg><animate values="#local;https://probe.invalid/next"/></svg>"##,
            r#"<svg><animate from="//probe.invalid/from"/></svg>"#,
            r#"<svg><animate to="https://probe.invalid/to"/></svg>"#,
            r#"<svg><animate by="url(relative-probe.svg)"/></svg>"#,
            r#"<img srcset="relative-probe.png 2x" src="relative-probe.png">"#,
            r#"<p data-src="photo: //probe.invalid/data" title="see file:///probe.png">Text</p>"#,
            r#"<p style='font-family: "https://probe.invalid/family"'>Text</p>"#,
            r#"<svg><a xlink:href="https://probe.invalid/link">Text</a></svg>"#,
        ];
        for html in cases {
            let mail = WebMail::prepare(html);
            assert!(!mail.has_remote_images(), "{html}");
            let page = mail.page("light", |_| None);
            for forbidden in ["probe.invalid", "file:", "relative-probe"] {
                assert!(!page.contains(forbidden), "{html}: {page}");
            }
        }
        let page = WebMail::prepare(
            r##"<svg><use href="#local" fill="url(#accent)"/></svg><a href="https://example.test">Link</a><img src="cid:logo"><img src="data:image/png;base64,//AA">"##,
        )
        .page("light", |_| None);
        for local in [
            "#local",
            "url(#accent)",
            "https://example.test",
            "aria-label=\"Inline image\"",
            "//AA",
        ] {
            assert!(page.contains(local), "{page}");
        }
    }

    #[test]
    fn sanitized_page_removes_comment_split_imports_and_unapproved_urls() {
        let mail = WebMail::prepare(
            r#"<style>
            @im/*x*/port "https://example.test/import;with-semicolon";
            @import url("data:text/css,body{}");
            @font-face { src: u/*x*/rl("http://example.test/font"); }
            p { background: url/*x*/("https://example.test/slot(a).png"); }
            i { background: url(/*x*/"http://192.0.0.192/metadata"); }
            b { background: url("file:///probe.png"); }
            em { background: url("data:image/png;base64,AAAA"); }
            </style><p style="mask: u/*x*/rl(https://example.test/mask)">Sample</p>"#,
        );
        let blocked = mail.page("light", |_| None);
        let mut slots = Vec::new();
        let allowed = mail.page("light", |url| {
            slots.push(url.to_owned());
            Some("data:image/png;base64,BBBB".into())
        });
        for page in [&blocked, &allowed] {
            assert!(!page.contains("example.test"), "{page}");
            assert!(!page.contains("192.0.0.192"), "{page}");
            assert!(!page.contains("file:"), "{page}");
            assert!(!page.contains("@import"), "{page}");
            assert!(!page.contains("/*x*/"), "{page}");
            assert!(page.contains("data:image/png;base64,AAAA"), "{page}");
        }
        assert_eq!(slots, ["https://example.test/slot(a).png"]);
        assert!(allowed.contains("data:image/png;base64,BBBB"));
    }

    #[test]
    fn special_purpose_addresses_are_blocked_before_connect() {
        for ip in [
            "192.0.0.192",
            "192.0.2.1",
            "192.31.196.1",
            "192.52.193.1",
            "192.88.99.2",
            "192.175.48.1",
            "198.19.255.255",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::ffff:1.1.1.1",
            "64:ff9b:1::1",
            "100::1",
            "2001:2::1",
            "2001:db8::1",
            "2620:4f:8000::1",
            "3fff:fff::1",
            "5f00::1",
            "fc00::1",
            "fe80::1",
            "ff02::1",
        ] {
            let address = ip.parse().unwrap();
            assert!(address_is_blocked(address), "{ip}");
            assert!(
                request_is_blocked_with("https://cdn.example/image", |_| vec![address]),
                "{ip}"
            );
        }
        for ip in ["192.0.1.1", "223.255.255.254", "2606:4700:4700::1111"] {
            assert!(!address_is_blocked(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn cgnat_and_transition_addresses_are_blocked() {
        for uri in [
            "http://100.64.0.1/",
            "http://100.127.255.1/",
            "http://[::192.0.2.1]/",
            "http://[64:ff9b::192.0.2.1]/",
            "http://[2002:c000:201::]/",
            "http://[::ffff:10.1.2.3]/",
        ] {
            assert!(super::request_is_blocked_with(uri, |_| Vec::new()), "{uri}");
        }
        assert!(!super::request_is_blocked_with(
            "http://100.63.0.1/",
            |_| Vec::new()
        ));
        assert!(!super::request_is_blocked_with("http://1.1.1.1/", |_| {
            Vec::new()
        }));
    }

    #[test]
    fn redirect_to_a_private_ip_is_denied() {
        assert!(super::request_is_blocked_with(
            "http://10.0.0.5/latest",
            |_| Vec::new()
        ));
        assert!(super::request_is_blocked_with(
            "https://cdn.example/img.png",
            |_| vec![std::net::IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 5))]
        ));
        assert!(!super::request_is_blocked_with(
            "https://cdn.example/img.png",
            |_| vec![std::net::IpAddr::V4(std::net::Ipv4Addr::new(
                93, 184, 216, 34
            ))]
        ));
        assert!(!super::request_is_blocked_with(
            "about:blank",
            |_| Vec::new()
        ));
    }

    #[test]
    fn private_loopback_forms_are_rejected() {
        for url in [
            "http://127.1/",
            "http://2130706433/",
            "http://0x7f000001/",
            "http://127%2e0%2e0%2e1/",
            "http://[::ffff:7f00:1]/",
        ] {
            assert!(targets_private_network(url), "{url}");
            let clean = sanitize_html(&format!(r#"<img src="{url}" alt="x">"#), true);
            assert!(
                !clean.contains("127.1")
                    && !clean.contains("2130706433")
                    && !clean.contains("0x7f000001")
                    && !clean.contains("127%2e")
                    && !clean.contains("7f00"),
                "{url} -> {clean}"
            );
        }
    }

    #[test]
    fn style_inside_svg_cannot_smuggle_markup() {
        for html in [
            r#"<svg><style>x</STYLE><img src="https://tracker.example/p.png"></style></svg>"#,
            r#"<math><style>x</STYLE><img src="https://tracker.example/p.png"></style></math>"#,
        ] {
            let clean = sanitize_html(html, false);
            assert!(
                !clean.to_ascii_lowercase().contains("tracker.example"),
                "{html} -> {clean}"
            );
            assert!(!clean.contains("<style"), "{clean}");
            assert!(
                !clean.contains("src="),
                "remote image must not keep a url: {clean}"
            );
        }
        let broken = sanitize_html(
            "<style>a</STYLE><img src=https://tracker.example/p.png></style>",
            false,
        );
        assert!(
            !broken.to_ascii_lowercase().contains("tracker.example"),
            "{broken}"
        );
        assert!(!broken.contains("</STYLE>"), "{broken}");
        let kept = sanitize_html("<style>p { color: red }</style><p>Hi</p>", false);
        assert!(kept.contains("<style>"), "{kept}");
        assert!(kept.contains("color: red"), "{kept}");
        assert!(kept.contains("<p>Hi</p>"), "{kept}");
    }
}
