//! Shared layout and fade-through for conversation disclosures.

use std::{cell::Cell, rc::Rc};

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, ContentMask, Edges, Element, ElementId,
    GlobalElementId, InspectorElementId, IntoElement, LayoutId, ParentElement, Pixels,
    ScrollHandle, Size, Style, Styled, Window, div, fill, linear_color_stop, linear_gradient,
    point, prelude::FluentBuilder, px, rgb, size,
};

use crate::motion;

pub(super) fn follow_scroll_end(scroll: &ScrollHandle) {
    let end = scroll.max_offset().height;
    if end > px(0.) && crate::scroll_anchor::clamped_offset(scroll) <= -end + px(0.5) {
        scroll.scroll_to_bottom();
    }
}

/// Reserve the current height in the thread stack and clip the full card
/// to it while the newly arrived body grows into view.
pub(super) struct GrowingMessage {
    pub inner: AnyElement,
    pub width: Pixels,
    pub from: f32,
    pub progress: f32,
    pub gap: Pixels,
}

impl IntoElement for GrowingMessage {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for GrowingMessage {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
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
        let space = size(
            AvailableSpace::Definite(self.width),
            AvailableSpace::MaxContent,
        );
        let full = self.inner.layout_as_root(space, window, cx).height;
        let height = motion::lerp(self.from, f32::from(full), self.progress);
        let style = Style {
            size: Size {
                height: px(motion::snap(height, window.scale_factor())).into(),
                ..Size::auto()
            },
            margin: Edges {
                bottom: self.gap.into(),
                ..Edges::default()
            },
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            self.inner.prepaint_at(bounds.origin, window, cx);
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            self.inner.paint(window, cx);
        });
    }
}

pub(super) fn disclosure(
    width: f32,
    open: bool,
    reveal: Option<f32>,
    minimum_opacity: f32,
    summary: impl FnOnce() -> AnyElement,
    details: impl FnOnce() -> AnyElement,
) -> AnyElement {
    let shown = reveal.unwrap_or(if open { 1.0 } else { 0.0 });
    if shown <= 0.0 {
        return summary();
    }
    if shown >= 1.0 {
        return details();
    }

    let (summary_alpha, details_alpha) = disclosure_opacities(shown, minimum_opacity);
    layered(
        width,
        [summary(), details()],
        [summary_alpha, details_alpha],
        shown,
        [false, true],
    )
}

/// Keep the message stack at the measured height on the first frame, then
/// reveal the new row inside its growing or shrinking slot.
pub(super) fn message_row(
    width: f32,
    from_height: f32,
    progress: f32,
    layers: [Option<AnyElement>; 2],
) -> AnyElement {
    let alpha = match (layers[0].is_some(), layers[1].is_some()) {
        (false, _) => [0., progress],
        (_, false) => [1. - progress, 0.],
        (true, true) => {
            let (from, to) = disclosure_opacities(progress, 0.65);
            [from, to]
        }
    };
    let layers = layers.map(|layer| layer.unwrap_or_else(|| div().into_any_element()));
    let mut row = layer_pair(width, layers, alpha, [progress; 2], [true; 2], true);
    row.from_height = Some(from_height);
    row.into_any_element()
}

/// Swap at a common top edge without overprinting the two sets of glyphs.
/// The opacity floor determines how visible each layer is at the swap.
fn disclosure_opacities(shown: f32, minimum: f32) -> (f32, f32) {
    if shown < 0.5 {
        (motion::lerp(1.0, minimum, 2.0 * shown), 0.0)
    } else {
        (0.0, motion::lerp(minimum, 1.0, 2.0 * shown - 1.0))
    }
}

/// Two separately laid-out measures at one origin. The row below sees an
/// interpolated height while each layer keeps its own line breaks.
pub(crate) fn reflow(
    width: f32,
    frame: motion::ReadingReflow,
    layers: [AnyElement; 2],
) -> AnyElement {
    layer_pair(width, layers, frame.alpha, frame.measure, [true; 2], true).into_any_element()
}

/// The layers fade their own ink over a backing that covers the card edges.
pub(crate) fn table_reflow(
    width: f32,
    frame: motion::ReadingReflow,
    layers: [AnyElement; 2],
    edges: Option<[TableEdgeFade; 2]>,
) -> AnyElement {
    let mut reflow = layer_pair(
        width,
        layers,
        frame.alpha,
        frame.table_height,
        [true; 2],
        false,
    );
    reflow.edge_fade = edges;
    reflow.into_any_element()
}

pub(crate) struct TableEdgeFade {
    pub inset: f32,
    pub width: f32,
    pub background: u32,
}

impl TableEdgeFade {
    fn paint(&self, bounds: Bounds<Pixels>, full_height: f32, window: &mut Window) {
        let hidden = px(full_height) - bounds.size.height;
        if hidden <= px(0.0) {
            return;
        }
        // Fade the last visible line into the card before the moving edge
        // reaches it. At rest the whole table is drawn at full strength.
        let height = (hidden * 2.0).min(px(30.0)).min(bounds.size.height / 3.0);
        let fade = Bounds::new(
            point(bounds.left() + px(self.inset), bounds.bottom() - height),
            size(px(self.width), height),
        );
        let solid = gpui::Hsla::from(rgb(self.background));
        let clear = gpui::Hsla { a: 0.0, ..solid };
        window.paint_quad(fill(
            fade,
            linear_gradient(
                180.0,
                linear_color_stop(clear, 0.0),
                linear_color_stop(solid, 0.8),
            ),
        ));
    }
}

/// Lay out the two mail bodies while their shared slot changes height.
pub(super) fn body_transition(
    width: f32,
    alpha: [f32; 2],
    height_progress: f32,
    from_height: Option<f32>,
    layers: [AnyElement; 2],
    offsets: Option<Rc<Cell<[Pixels; 2]>>>,
    handoff: Option<crate::render::ImageHandoff>,
) -> AnyElement {
    let mut fade = layer_pair(width, layers, alpha, [height_progress; 2], [true; 2], true);
    fade.from_height = from_height;
    fade.offsets = offsets;
    fade.handoff = handoff;
    fade.into_any_element()
}

/// Reveal a measured child at its natural width while its slot grows or closes.
pub(super) fn reveal(width: f32, height: f32, alpha: f32, child: AnyElement) -> AnyElement {
    if height >= 1.0 {
        return div().opacity(alpha).child(child).into_any_element();
    }
    layered(
        width,
        [div().into_any_element(), child],
        [0.0, alpha],
        height,
        [false, true],
    )
}

/// Keep the child's layout width and mask it at the moving padded edge.
pub(crate) fn clip_column(inset: f32, width: f32, right: f32, child: gpui::Div) -> gpui::Div {
    if inset + width <= right {
        return child.ml(px(inset)).w(px(width));
    }
    div()
        .ml(px(inset))
        .w(px((right - inset).max(0.0)))
        .overflow_hidden()
        .child(child.w(px(width)))
}

pub(crate) fn layered(
    width: f32,
    layers: [AnyElement; 2],
    alpha: [f32; 2],
    height: f32,
    clipped: [bool; 2],
) -> AnyElement {
    layer_pair(width, layers, alpha, [height; 2], clipped, true).into_any_element()
}

fn layer_pair(
    width: f32,
    layers: [AnyElement; 2],
    alpha: [f32; 2],
    height: [f32; 2],
    clipped: [bool; 2],
    fade_layers: bool,
) -> Layered {
    let layer = |element, opacity| {
        div()
            .w(px(width))
            .when(fade_layers, |layer| layer.opacity(opacity))
            .child(element)
            .into_any_element()
    };
    let [from, to] = layers;
    Layered {
        layers: [layer(from, alpha[0]), layer(to, alpha[1])],
        alpha,
        height,
        clipped,
        from_height: None,
        edge_fade: None,
        offsets: None,
        handoff: None,
    }
}

struct Layered {
    layers: [AnyElement; 2],
    alpha: [f32; 2],
    height: [f32; 2],
    clipped: [bool; 2],
    from_height: Option<f32>,
    edge_fade: Option<[TableEdgeFade; 2]>,
    offsets: Option<Rc<Cell<[Pixels; 2]>>>,
    handoff: Option<crate::render::ImageHandoff>,
}

impl IntoElement for Layered {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for Layered {
    type RequestLayoutState = [f32; 2];
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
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
    ) -> (LayoutId, Self::RequestLayoutState) {
        let space = size(AvailableSpace::MaxContent, AvailableSpace::MaxContent);
        let natural = self
            .layers
            .each_mut()
            .map(|layer| f32::from(layer.layout_as_root(space, window, cx).height));
        let [from, to] = natural;
        let from = self.from_height.unwrap_or(from);
        let height = motion::lerp(from, to, self.height[usize::from(to > from)]);
        let style = Style {
            size: Size {
                height: px(height).into(),
                ..Size::auto()
            },
            ..Style::default()
        };
        (window.request_layout(style, [], cx), natural)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        for (index, layer) in self.layers.iter_mut().enumerate() {
            if self.alpha[index] > 0.0 || self.handoff.is_some() {
                let mut origin = bounds.origin;
                if let Some(offsets) = &self.offsets {
                    origin.y += offsets.get()[index];
                }
                window.with_content_mask(
                    self.clipped[index].then_some(ContentMask { bounds }),
                    |window| {
                        if self.alpha[index] > 0.0 {
                            layer.prepaint_at(origin, window, cx);
                        } else {
                            crate::render::without_selection_scope(|| {
                                layer.prepaint_at(origin, window, cx);
                            });
                        }
                    },
                );
            }
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        natural: &mut Self::RequestLayoutState,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(handoff) = &self.handoff {
            window.with_content_mask(Some(ContentMask { bounds }), |window| handoff.paint(window));
        }
        for (index, layer) in self.layers.iter_mut().enumerate() {
            if self.alpha[index] > 0.0 {
                window.with_content_mask(
                    self.clipped[index].then_some(ContentMask { bounds }),
                    |window| {
                        layer.paint(window, cx);
                        if let Some(edges) = &self.edge_fade {
                            edges[index].paint(bounds, natural[index], window);
                        }
                    },
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{InteractiveElement, StatefulInteractiveElement};

    #[test]
    fn a_disclosure_fades_through_before_the_other_layer_appears() {
        assert_eq!(disclosure_opacities(0.0, 0.0), (1.0, 0.0));
        assert_eq!(disclosure_opacities(0.25, 0.0), (0.5, 0.0));
        assert_eq!(disclosure_opacities(0.5, 0.0), (0.0, 0.0));
        assert_eq!(disclosure_opacities(0.75, 0.0), (0.0, 0.5));
        assert_eq!(disclosure_opacities(1.0, 0.0), (0.0, 1.0));
    }

    #[test]
    fn recipients_have_one_readable_layer_through_the_handoff() {
        for step in 0..=20 {
            let (summary, details) = disclosure_opacities(step as f32 / 20., 0.75);
            assert!((summary == 0. && details >= 0.75) || (details == 0. && summary >= 0.75));
        }
        assert_eq!(disclosure_opacities(0.5, 0.75), (0.0, 0.75));
    }

    #[test]
    fn a_bottom_scroll_follows_the_height_drawn_on_each_frame_of_a_body_fade() {
        struct BodyFade {
            scroll: ScrollHandle,
            from: f32,
            to: f32,
            time: f32,
        }

        impl gpui::Render for BodyFade {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                div()
                    .id("body-fade-scroll")
                    .w(px(400.))
                    .h(px(320.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(div().h(px(400.)))
                    .child(body_transition(
                        400.,
                        [1., motion::ease_out(self.time)],
                        motion::ease_out_quad(self.time),
                        Some(self.from),
                        [
                            div().h(px(self.from)).into_any_element(),
                            div().h(px(self.to)).into_any_element(),
                        ],
                        None,
                        None,
                    ))
            }
        }

        let mut app = gpui::TestAppContext::single();
        let scroll = ScrollHandle::new();
        let (view, cx) = app.add_window_view(|_, _| BodyFade {
            scroll: scroll.clone(),
            from: 260.,
            to: 86.,
            time: 0.,
        });
        let mut draw = |from, to, time| {
            view.update(cx, |fade, cx| {
                fade.from = from;
                fade.to = to;
                fade.time = time;
                cx.notify();
            });
            cx.run_until_parked();
            f32::from(scroll.offset().y)
        };
        draw(260., 86., 0.);
        scroll.scroll_to_bottom();
        let initial = draw(260., 86., 0.);
        for (from, to) in [(260., 86.), (86., 260.)] {
            let mut previous = f32::from(scroll.offset().y);
            for frame in 0..=12 {
                let time = frame as f32 / 12.;
                follow_scroll_end(&scroll);
                let offset = draw(from, to, time);
                let expected = 320. - 400. - motion::lerp(from, to, motion::ease_out_quad(time));
                assert!(
                    (offset - expected).abs() < 1.,
                    "frame {frame}: {offset} vs {expected}"
                );
                assert!(
                    (offset - previous).abs() < 30.,
                    "frame {frame}: {offset} from {previous}"
                );
                previous = offset;
            }
        }
        assert_eq!(f32::from(scroll.offset().y), initial);
    }
}
