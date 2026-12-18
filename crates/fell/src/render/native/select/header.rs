//! Selectable reader metadata. Header rows keep their existing layout and
//! supply the shaped line they already use for display.

use super::*;
use gpui::Hsla;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HeaderField {
    Subject,
    From,
    To,
    Cc,
    Bcc,
}

impl HeaderField {
    pub(crate) fn recipient(label: &str) -> Self {
        match label {
            "cc" => Self::Cc,
            "bcc" => Self::Bcc,
            _ => Self::To,
        }
    }

    pub(super) fn is_recipient(self) -> bool {
        matches!(self, Self::To | Self::Cc | Self::Bcc)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Subject => "",
            Self::From => "From:",
            Self::To => "To:",
            Self::Cc => "Cc:",
            Self::Bcc => "Bcc:",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HeaderPart {
    Subject,
    Sender,
    SenderAddress,
    RecipientLabel(HeaderField),
    Recipient(HeaderField),
    RecipientAddress(HeaderField),
    RecipientSummary(HeaderField),
}

impl HeaderPart {
    pub(super) fn field(self) -> HeaderField {
        match self {
            Self::Subject => HeaderField::Subject,
            Self::Sender | Self::SenderAddress => HeaderField::From,
            Self::RecipientLabel(field)
            | Self::Recipient(field)
            | Self::RecipientAddress(field)
            | Self::RecipientSummary(field) => field,
        }
    }

    pub(crate) fn context(self) -> TextCtx {
        TextCtx {
            lead: Lead::Line,
            omit_from_quote: true,
            header: Some(self),
            ..TextCtx::default()
        }
    }

    pub(super) fn append(
        self,
        out: &mut String,
        text: &str,
        range: &Range<usize>,
        len: usize,
        same_field: bool,
    ) {
        match self {
            Self::Sender if range.start == 0 => out.push_str("From: "),
            Self::SenderAddress if same_field => {
                if range == &(0..len) && out.strip_prefix("From: ") == Some(text) {
                    return;
                }
                out.push_str(" <");
                out.push_str(text);
                // Close an address only when the selection reaches its end.
                if range.end == len {
                    out.push('>');
                }
                return;
            }
            Self::SenderAddress if range.start == 0 => out.push_str("From: "),
            Self::RecipientLabel(field) if range == &(0..len) => {
                out.push_str(field.label());
                return;
            }
            Self::RecipientSummary(field) if range.start == 0 => {
                if let Some((_, names)) = text.split_once(' ') {
                    out.push_str(field.label());
                    out.push(' ');
                    out.push_str(names);
                    return;
                }
            }
            Self::Recipient(_) if same_field => out.push(' '),
            _ => {}
        }
        out.push_str(text);
    }
}

/// Fractional line positions can leave a hairline between consecutive
/// wraps of the same recipient field. Bridge only the overlapping ink.
pub(super) fn paint_wrapped_joins(
    state: &State,
    covered: Range<usize>,
    ((first, from), (last, to)): Span,
    color: gpui::Hsla,
    window: &mut Window,
) {
    let group = &state.leaves[first].group;
    let mut rows: SmallVec<[(HeaderField, Bounds<Pixels>); 4]> = SmallVec::new();
    for at in covered {
        let leaf = &state.leaves[at];
        let Some(field) = leaf.ctx.header.map(HeaderPart::field) else {
            continue;
        };
        let Lines::Header { layout, .. } = &leaf.lines else {
            continue;
        };
        if &leaf.group != group {
            continue;
        }
        let start = if at == first { from } else { 0 };
        let end = if at == last { to } else { leaf.text.len() };
        let bounds = if start == 0 && end == leaf.text.len() {
            Bounds {
                origin: leaf.bounds.origin,
                size: size(layout.width, leaf.bounds.size.height),
            }
        } else {
            // A partial bidirectional line can have disjoint highlights.
            let rects = line_rects(
                layout,
                &leaf.text,
                leaf.bounds.origin,
                leaf.line_height,
                (start, end),
            );
            let [rect] = rects.as_slice() else {
                continue;
            };
            *rect
        };
        if let Some((current, row)) = rows.last_mut()
            && *current == field
            && row.top() == bounds.top()
        {
            *row = row.union(&bounds);
        } else {
            rows.push((field, bounds));
        }
    }
    for pair in rows.windows(2) {
        let [(field, above), (next, below)] = pair else {
            continue;
        };
        let gap = below.top() - above.bottom();
        let left = above.left().max(below.left());
        let right = above.right().min(below.right());
        if field == next && gap > px(0.) && gap <= px(1.) && left < right {
            window.paint_quad(gpui::fill(
                Bounds {
                    origin: point(left, above.bottom()),
                    size: size(right - left, gap),
                },
                color,
            ));
        }
    }
}

/// `color` is the one color `line` was shaped with. Selected and inherited
/// text repaint the same glyphs in another color.
pub(crate) fn header_line(line: gpui::ShapedLine, color: Hsla, height: Pixels) -> HeaderText {
    HeaderText {
        line,
        color,
        height,
        part: None,
        full_text: None,
        inherit_style: false,
        round_width: false,
    }
}

pub(crate) struct HeaderText {
    line: gpui::ShapedLine,
    color: Hsla,
    height: Pixels,
    part: Option<(ElementId, HeaderPart)>,
    full_text: Option<SharedString>,
    inherit_style: bool,
    round_width: bool,
}

impl HeaderText {
    pub(crate) fn selectable(mut self, id: ElementId, part: HeaderPart) -> Self {
        self.part = Some((id, part));
        self
    }

    /// Supply the complete value of a field that may display an ellipsis.
    /// Only a selection of the whole field uses it.
    pub(crate) fn full_text(mut self, text: &str) -> Self {
        if self.line.text.as_str() != text {
            self.full_text = Some(SharedString::new(text));
        }
        self
    }

    /// Recipient text inherits hover colors and the usual UI line height.
    pub(crate) fn inherit_style(mut self, round_width: bool) -> Self {
        self.inherit_style = true;
        self.round_width = round_width;
        self
    }
}

impl Element for HeaderText {
    type RequestLayoutState = ();
    type PrepaintState = Option<(usize, Hitbox)>;

    fn id(&self) -> Option<ElementId> {
        self.part.as_ref().map(|(id, _)| id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        if self.inherit_style {
            // Match GPUI's string layout: keep the fractional line height
            // so wrapped recipient rows round only at their drawn edges.
            let style = window.text_style();
            let rem = window.rem_size();
            let font_size = style.font_size.to_pixels(rem);
            self.height = style.line_height.to_pixels(font_size.into(), rem);
        }
        let width = if self.round_width {
            self.line.width.ceil()
        } else {
            self.line.width
        };
        let style = gpui::Style {
            size: size(width.into(), self.height.into()),
            flex_shrink: 0.,
            ..gpui::Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        _: &mut App,
    ) -> Self::PrepaintState {
        let id = id.filter(|_| active())?;
        let (_, part) = self.part.as_ref()?;
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let leaf = register(id, || LeafParts {
            text: self.line.text.clone(),
            ctx: part.context(),
            skip: Vec::new(),
            bounds,
            hitbox: Some(hitbox.clone()),
            line_height: bounds.size.height,
            lines: Lines::Header {
                layout: (*self.line).clone(),
                full_text: self.full_text.clone(),
            },
        })?;
        Some((leaf, hitbox))
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some((_, hitbox)) = prepaint {
            window.set_cursor_style(CursorStyle::IBeam, hitbox);
        }
        let line = &self.line;
        let color = if self.inherit_style {
            window.text_style().color
        } else {
            self.color
        };
        // Repaint the shaped glyphs in one color, without shaping again.
        let height = self.height;
        let paint = |color: Hsla, window: &mut Window, cx: &mut App| {
            let run = gpui::DecorationRun {
                len: line.len() as u32,
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let layout: &LineLayout = line;
            let _ = layout.paint(
                bounds.origin,
                height,
                gpui::TextAlign::Left,
                None,
                &[run],
                window,
                cx,
            );
        };
        let Some(highlight) =
            Highlight::for_leaf(prepaint.as_ref().map(|(leaf, _)| *leaf), line.font_size)
        else {
            paint(color, window, cx);
            return;
        };
        let range = 0..line.text.len();
        let selection_height = bounds.size.height;
        let rtl = super::super::is_right_to_left(&line.text);
        highlight.paint_line(
            &line.text,
            range.clone(),
            Some(line),
            bounds.origin,
            selection_height,
            rtl,
            window,
        );
        let rects = highlight.glyph_rects(
            &line.text,
            range.clone(),
            line,
            bounds.origin,
            selection_height,
        );
        let selected = highlight.readable(color);
        highlight.paint_text(
            &rects,
            (bounds.top(), selection_height),
            window,
            |window, chosen| paint(if chosen { selected } else { color }, window, cx),
        );
        highlight.paint_head(
            &line.text,
            range,
            Some(line),
            bounds.origin,
            selection_height,
            rtl,
            window,
        );
    }
}
