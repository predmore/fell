//! A native image is one keyboard stop. Its alt text is only used when copying.

use super::*;

pub(in super::super) fn visual_object(
    source: usize,
    alt: &str,
    ctx: TextCtx,
    child: AnyElement,
) -> AnyElement {
    // Keep the mouse's occupied-space registration around the keyboard stop.
    non_text(
        Object {
            id: ElementId::NamedInteger("reader-object".into(), source as u64),
            alt: alt.to_owned().into(),
            ctx,
            child,
        }
        .into_any_element(),
    )
}

struct Object {
    id: ElementId,
    alt: SharedString,
    ctx: TextCtx,
    child: AnyElement,
}

impl IntoElement for Object {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for Object {
    type RequestLayoutState = ();
    type PrepaintState = Option<usize>;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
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
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let leaf = id.filter(|_| !bounds.is_empty()).and_then(|id| {
            register(id, || LeafParts {
                // One addressable character, whatever the length of the copy text.
                text: "\u{fffc}".into(),
                ctx: TextCtx {
                    omit_from_quote: true,
                    ..self.ctx
                },
                skip: Vec::new(),
                bounds,
                hitbox: None,
                line_height: bounds.size.height,
                lines: Lines::Object(self.alt.clone()),
            })
        });
        self.child.prepaint(window, cx);
        leaf
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        leaf: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
        if let Some(highlight) = Highlight::for_leaf(*leaf, px(0.)) {
            let (color, alpha) = highlight
                .head
                .as_ref()
                .map_or((highlight.color, highlight.alpha()), |&(_, _, alpha)| {
                    (highlight.head_color, alpha)
                });
            let mut color = gpui::Hsla::from(gpui::rgb(color));
            color.a *= alpha;
            window.paint_quad(gpui::outline(bounds, color, gpui::BorderStyle::Solid));
        }
    }
}
