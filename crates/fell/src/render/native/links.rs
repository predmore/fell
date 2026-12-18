use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ops::Range,
    process::{Command, Stdio},
    rc::Rc,
    sync::Arc,
};

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, ClipboardItem, CursorStyle, ElementId, FocusHandle,
    MouseButton, Pixels, SharedString, Window, div, point, prelude::*, px, size,
};

use super::{MailText, Mark, SOFT_HYPHEN, paint};
use crate::view::reader_links::{self, LinkPreview, Placement, WidePlacement};

pub(super) fn checked_target(href: &str) -> Option<Arc<str>> {
    type Targets = HashMap<String, Option<Arc<str>>>;
    thread_local! { static TARGETS: RefCell<Targets> = RefCell::default(); }
    if href.len() > 4096 {
        return fell_render::reader_link_target(href).map(Arc::from);
    }
    TARGETS.with_borrow_mut(|cache| {
        if let Some(target) = cache.get(href) {
            return target.clone();
        }
        if cache.len() >= 2048 {
            cache.clear();
        }
        let target = fell_render::reader_link_target(href).map(Arc::from);
        cache.insert(href.into(), target.clone());
        target
    })
}

pub(super) struct LinkSpan {
    pub range: Range<usize>,
    pub target: Arc<str>,
    source: usize,
}

#[derive(Clone)]
pub(super) struct LinkMark {
    pub source: usize,
    pub target: Arc<str>,
}

pub(super) fn link_spans(runs: &[(usize, Mark)]) -> Vec<LinkSpan> {
    let mut links: Vec<LinkSpan> = Vec::new();
    let mut at = 0;
    for (len, mark) in runs {
        let end = at + len;
        if let Some(link) = &mark.link {
            if let Some(last) = links.last_mut()
                && last.range.end == at
                && last.source == link.source
            {
                last.range.end = end;
            } else {
                links.push(LinkSpan {
                    range: at..end,
                    target: link.target.clone(),
                    source: link.source,
                });
            }
        }
        at = end;
    }
    links
}

#[derive(Default)]
pub(super) struct LinkFocus {
    text: SharedString,
    handles: Vec<Option<LinkState>>,
}

#[derive(Default)]
pub(super) struct LinkControls {
    pub elements: Vec<AnyElement>,
    pub focused: Option<Range<usize>>,
}

#[derive(Clone)]
struct LinkState {
    target: Arc<str>,
    handle: FocusHandle,
    place: Rc<Placement>,
}

/// A link keeps its focus handle and line address when its row is offscreen.
#[derive(Clone)]
pub(super) struct CachedLink {
    scope: ElementId,
    index: usize,
    state: LinkState,
    pub top: f32,
    bottom: f32,
}

thread_local! {
    static CAPTURE: RefCell<Option<Vec<CachedLink>>> = const { RefCell::new(None) };
    static CACHED_ROW: RefCell<Option<Rc<[CachedLink]>>> = const { RefCell::new(None) };
}

pub(super) fn capture_links(paint: impl FnOnce()) -> Vec<CachedLink> {
    let previous = CAPTURE.replace(Some(Vec::new()));
    paint();
    CAPTURE.replace(previous).unwrap_or_default()
}

/// Zero-size elements that keep Tab stops for `links` while their rows are
/// not built. Paint them where those rows would paint.
pub(super) fn tab_stops<'a>(links: impl IntoIterator<Item = &'a CachedLink>) -> gpui::AnyElement {
    gpui::div()
        .children(
            links
                .into_iter()
                .map(|link| gpui::div().track_focus(&link.state.handle)),
        )
        .into_any_element()
}

pub(super) fn with_cached_links<T>(links: Rc<[CachedLink]>, paint: impl FnOnce() -> T) -> T {
    let previous = CACHED_ROW.replace(Some(links));
    let result = paint();
    CACHED_ROW.replace(previous);
    result
}

impl CachedLink {
    pub fn make_relative(&mut self, row_top: f32) {
        self.top -= row_top;
        self.bottom -= row_top;
    }

    pub fn locate(&self, row_top: f32) {
        self.state
            .place
            .line
            .set((self.top + row_top, self.bottom + row_top));
        self.state.place.visible.set(false);
    }

    pub fn focused(&self, window: &Window) -> bool {
        self.state.handle.is_focused(window)
    }

    #[cfg(test)]
    pub(super) fn placement(&self) -> &Placement {
        &self.state.place
    }
}

fn link_preview(label: &str, target: &str) -> Option<LinkPreview> {
    if label == target {
        return None;
    }
    let (_, mismatch) = crate::compose_ui::reader_link_destination(label, target)?;
    let url = url::Url::parse(target).ok()?;
    let (scheme, destination, tail) = match url.scheme() {
        "mailto" => (
            "mailto:",
            url.path().to_owned().into(),
            url[url::Position::AfterPath..].to_owned().into(),
        ),
        scheme @ ("http" | "https") => (
            if scheme == "http" {
                "http://"
            } else {
                "https://"
            },
            url[url::Position::BeforeHost..url::Position::AfterPort]
                .to_owned()
                .into(),
            url[url::Position::AfterPort..].to_owned().into(),
        ),
        _ => return None,
    };
    Some(LinkPreview {
        destination,
        scheme,
        tail,
        mismatch,
    })
}

fn outline_span(rect: &Bounds<Pixels>, pad: f32) -> Range<Pixels> {
    rect.left() - px(pad)..rect.right() + px(pad)
}

/// Horizontal edges stop where two successive fragments touch.
fn outline_segments(
    span: Range<Pixels>,
    adjacent: Option<Range<Pixels>>,
) -> impl Iterator<Item = Range<Pixels>> {
    let segments = if let Some(covered) = adjacent {
        [
            span.start..span.end.min(covered.start),
            span.start.max(covered.end)..span.end,
        ]
    } else {
        [span, px(0.)..px(0.)]
    };
    segments.into_iter().filter(|edge| edge.start < edge.end)
}

pub(super) fn link_controls(
    mail: &MailText,
    bounds: Bounds<Pixels>,
    focus: &mut LinkFocus,
    window: &mut Window,
    cx: &mut App,
) -> LinkControls {
    if focus.text != mail.text {
        focus.text = mail.text.clone();
        focus.handles.clear();
    }
    focus.handles.resize_with(mail.links.len(), || None);
    let mut fragments: Vec<Vec<Bounds<Pixels>>> =
        (0..mail.links.len()).map(|_| Vec::new()).collect();
    mail.for_visible_line(bounds, window, None, |line, shaped, origin, _| {
        let layout = &shaped.unwrapped_layout;
        let glyphs = layout.runs.iter().flat_map(|run| &run.glyphs);
        let mut glyphs = glyphs.peekable();
        let source = &mail.text[line.range.clone()];
        let mut soft_hyphens = source.match_indices(SOFT_HYPHEN).peekable();
        let mut skipped = 0;
        let first = mail
            .links
            .partition_point(|link| link.range.end <= line.range.start);
        let last = mail
            .links
            .partition_point(|link| link.range.start < line.range.end);
        if first == last {
            return;
        }
        while let Some(glyph) = glyphs.next() {
            while let Some((_, hyphen)) =
                soft_hyphens.next_if(|(at, _)| *at <= glyph.index + skipped)
            {
                skipped += hyphen.len();
            }
            let byte = line.range.start + glyph.index + skipped;
            let links = &mail.links[first..last];
            let relative = links.partition_point(|link| link.range.end <= byte);
            if links
                .get(relative)
                .is_none_or(|link| !link.range.contains(&byte))
            {
                continue;
            }
            let right = glyphs.peek().map_or(layout.width, |next| next.position.x);
            if right <= glyph.position.x {
                continue;
            }
            let rect = Bounds {
                origin: point(origin.x + glyph.position.x, origin.y),
                size: size(right - glyph.position.x, mail.line_height),
            };
            let rectangles = &mut fragments[first + relative];
            if let Some(previous) = rectangles.last_mut()
                && previous.origin.y == rect.origin.y
                && previous.right() == rect.left()
            {
                previous.size.width = rect.right() - previous.left();
            } else {
                rectangles.push(rect);
            }
        }
    });

    let mut controls = LinkControls::default();
    let scope = mail.id.as_ref().expect("interactive mail text has an ID");
    let wrapped = mail.wrapped.borrow();
    let boxes = wrapped.line_boxes(mail.line_height);
    for (index, (link, rects)) in mail.links.iter().zip(fragments).enumerate() {
        if focus.handles[index].is_none() {
            focus.handles[index] = CACHED_ROW.with_borrow(|cached| {
                cached
                    .as_ref()?
                    .iter()
                    .find(|entry| {
                        entry.scope == *scope
                            && entry.index == index
                            && entry.state.target == link.target
                    })
                    .map(|entry| entry.state.clone())
            });
        }
        let state = link_state(
            &mut focus.handles[index],
            &link.target,
            mail.text[link.range.clone()].trim(),
            window,
            cx,
        );
        let first_line = wrapped
            .lines
            .partition_point(|line| line.range.end <= link.range.start);
        let top = bounds.top() + boxes.top(first_line);
        let bottom = bounds.top() + boxes.top(first_line + 1);
        state.place.line.set((top.into(), bottom.into()));
        if state.handle.is_focused(window) {
            controls.focused = Some(link.range.clone());
        }
        CAPTURE.with_borrow_mut(|capture| {
            if let Some(capture) = capture {
                capture.push(CachedLink {
                    scope: scope.clone(),
                    index,
                    state: state.clone(),
                    top: top.into(),
                    bottom: bottom.into(),
                });
            }
        });
        let mut control = positioned_link(
            (scope, index),
            state,
            &rects,
            bounds,
            Some(mail.palette.accent),
            window,
        );
        control.layout_as_root(
            size(AvailableSpace::MaxContent, AvailableSpace::MaxContent),
            window,
            cx,
        );
        control.prepaint_at(bounds.origin, window, cx);
        controls.elements.push(control);
    }
    controls
}

fn link_state<'a>(
    slot: &'a mut Option<LinkState>,
    target: &Arc<str>,
    label: &str,
    window: &Window,
    cx: &mut App,
) -> &'a LinkState {
    if slot.as_ref().is_some_and(|state| &state.target != target) {
        *slot = None;
    }
    slot.get_or_insert_with(|| {
        let handle = cx.focus_handle().tab_stop(true);
        let place = Rc::new(Placement {
            line: Cell::default(),
            visible: Cell::default(),
            group: super::select::active_group(),
            target: Some(target.clone()),
            preview: link_preview(label, target),
            wide: RefCell::default(),
        });
        reader_links::register(window, cx, &handle, &place);
        LinkState {
            target: target.clone(),
            handle,
            place,
        }
    })
}

fn positioned_link(
    (scope, index): (&ElementId, usize),
    state: &LinkState,
    rects: &[Bounds<Pixels>],
    bounds: Bounds<Pixels>,
    accent: Option<u32>,
    window: &mut Window,
) -> AnyElement {
    let mask = window.content_mask().bounds;
    let clip = mask.intersect(&bounds);
    super::select::register_link(&state.target, rects, clip, window);
    let visible = |rect: &Bounds<Pixels>| !rect.intersect(&clip).is_empty();
    state.place.visible.set(rects.iter().any(visible));
    let handle = &state.handle;
    let focused = handle.is_focused(window);
    let target = state.target.clone();
    let id = ElementId::from((scope.clone(), format!("mail-link-{index}")));
    div()
        .relative()
        .size_0()
        .id(id.clone())
        .track_focus(handle)
        .on_key_down(move |event, window, cx| {
            if event.is_held || event.keystroke.modifiers != gpui::Modifiers::default() {
                return;
            }
            match event.keystroke.key.as_str() {
                "enter" | "return" | "o" => open(target.clone(), window, cx),
                "y" => {
                    cx.write_to_clipboard(ClipboardItem::new_string(target.to_string()));
                    reader_links::notice(window, cx, "Copied link", false);
                }
                _ => return,
            }
            cx.stop_propagation();
        })
        .children(
            rects
                .iter()
                .enumerate()
                .filter(|(_, rect)| visible(rect))
                .map(|(at, rect)| {
                    let target = state.target.clone();
                    let handle = handle.clone();
                    let hover = handle.clone();
                    div()
                        .absolute()
                        .left(rect.left() - bounds.left())
                        .top(rect.top() - bounds.top())
                        .w(rect.size.width)
                        .h(rect.size.height)
                        .id(ElementId::from((id.clone(), format!("link-fragment-{at}"))))
                        .cursor(CursorStyle::PointingHand)
                        .when(focused, |hit| {
                            let clip = mask.left()..mask.right();
                            if let Some(accent) = accent {
                                hit.child(fragment_outline(
                                    rects,
                                    at,
                                    clip,
                                    paint(accent),
                                    (2., 0., 1.),
                                ))
                            } else {
                                // Either stroke remains distinct over authored paper.
                                hit.child(fragment_outline(
                                    rects,
                                    at,
                                    clip.clone(),
                                    paint(0xffffff),
                                    (4., 3., 1.),
                                ))
                                .child(fragment_outline(
                                    rects,
                                    at,
                                    clip,
                                    paint(0x15161e),
                                    (3., 2., 2.),
                                ))
                            }
                        })
                        .on_hover(move |hovered, window, cx| {
                            reader_links::hover(window, cx, &hover, *hovered)
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |event, window, cx| {
                            // A drag that started on the link selected text.
                            if super::select::swallows_click(event.click_count()) {
                                cx.stop_propagation();
                                return;
                            }
                            reader_links::clicked(window, cx, &handle);
                            window.focus(&handle, cx);
                            open(target.clone(), window, cx);
                            cx.stop_propagation();
                        })
                }),
        )
        .into_any_element()
}

/// Focusable links and selectable text over the raster WebKit painted.
pub(crate) struct SnapshotOverlay {
    pub id: ElementId,
    pub links: Arc<[crate::render::webview::WebLink]>,
    pub text: Option<Arc<crate::render::webview::SnapshotText>>,
    pub accent: u32,
    pub width: f32,
    pub height: f32,
    pub drawn_width: f32,
    pub wide_document: Option<(Arc<str>, f32)>,
}

pub(crate) struct SnapshotControls {
    links: Vec<AnyElement>,
    selection: Option<SnapshotSelection>,
}

struct SnapshotSelection {
    leaf: usize,
    layout: super::select::SnapshotLayout,
    cursor_hitboxes: Vec<gpui::Hitbox>,
}

impl gpui::Element for SnapshotOverlay {
    type RequestLayoutState = ();
    type PrepaintState = SnapshotControls;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (gpui::LayoutId, ()) {
        let style = gpui::Style {
            position: gpui::Position::Absolute,
            inset: gpui::Edges::all(px(0.).into()),
            size: size(px(self.drawn_width).into(), px(self.height).into()),
            ..Default::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        id: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> SnapshotControls {
        let scale = f32::from(bounds.size.width) / self.width;
        let id = id.expect("the snapshot overlay has an ID");
        let selection = self.text.as_ref().and_then(|text| {
            if !scale.is_finite() || scale <= 0. {
                return None;
            }
            let layout = super::select::SnapshotLayout::new(text.clone(), bounds, scale, window);
            let leaf = super::select::register_snapshot(id, layout.clone(), window)?;
            let cursor_hitboxes = layout.cursor_hitboxes(window);
            Some(SnapshotSelection {
                leaf,
                layout,
                cursor_hitboxes,
            })
        });
        let links = window.with_element_state(id, |state, window| {
            let mut states: Vec<Option<LinkState>> = state.unwrap_or_default();
            states.resize_with(self.links.len(), || None);
            let controls = self
                .links
                .iter()
                .zip(&mut states)
                .enumerate()
                .filter_map(|(index, (link, slot))| {
                    let rects: Vec<_> = link
                        .rects
                        .iter()
                        .map(|&[x, y, w, h]| {
                            Bounds {
                                origin: bounds.origin + point(px(x * scale), px(y * scale)),
                                size: size(px(w * scale), px(h * scale)),
                            }
                            .intersect(&bounds)
                        })
                        .filter(|rect| !rect.is_empty())
                        .collect();
                    let first = rects.first()?;
                    let target = checked_target(&link.href)?;
                    let state = link_state(slot, &target, &link.label, window, cx);
                    state
                        .place
                        .line
                        .set((first.top().into(), first.bottom().into()));
                    *state.place.wide.borrow_mut() =
                        self.wide_document.as_ref().map(|(id, width)| {
                            let scale = width / self.drawn_width;
                            let (left, right) = rects.iter().fold(
                                (first.left(), first.right()),
                                |(left, right), rect| {
                                    (left.min(rect.left()), right.max(rect.right()))
                                },
                            );
                            WidePlacement {
                                message: id.clone(),
                                span: (
                                    f32::from(left - bounds.left()) * scale,
                                    f32::from(right - bounds.left()) * scale,
                                ),
                            }
                        });
                    let mut control =
                        positioned_link((&self.id, index), state, &rects, bounds, None, window);
                    control.layout_as_root(
                        size(AvailableSpace::MaxContent, AvailableSpace::MaxContent),
                        window,
                        cx,
                    );
                    control.prepaint_at(bounds.origin, window, cx);
                    Some(control)
                })
                .collect();
            (controls, states)
        });
        SnapshotControls { links, selection }
    }

    fn paint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        controls: &mut SnapshotControls,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(selection) = &controls.selection {
            for hitbox in &selection.cursor_hitboxes {
                window.set_cursor_style(CursorStyle::IBeam, hitbox);
            }
            if let Some(highlight) =
                super::select::Highlight::for_leaf(Some(selection.leaf), px(0.))
            {
                selection.layout.paint(&highlight, self.accent, window);
            }
        }
        for control in &mut controls.links {
            control.paint(window, cx);
        }
    }
}

fn fragment_outline(
    rects: &[Bounds<Pixels>],
    at: usize,
    mask: Range<Pixels>,
    accent: gpui::Rgba,
    (inline, block, stroke): (f32, f32, f32),
) -> gpui::Div {
    let rect = &rects[at];
    let visible_span = |rect| {
        let span = outline_span(rect, inline);
        span.start.max(mask.start)..span.end.min(mask.end)
    };
    let span = visible_span(rect);
    let successive = |upper: &Bounds<Pixels>, lower: &Bounds<Pixels>| {
        f32::from(lower.top() - upper.bottom()).abs() < 0.01
    };
    let prev = at
        .checked_sub(1)
        .and_then(|at| rects.get(at))
        .filter(|prev| successive(prev, rect));
    let next = rects.get(at + 1).filter(|next| successive(rect, next));
    let single_line = prev.is_none() && next.is_none();
    let block_padding = if single_line { block.max(1.) } else { block };
    let edges = div()
        .absolute()
        .top(px(-block_padding))
        .bottom(px(-block_padding))
        .left(span.start - rect.left())
        .w(span.end - span.start);
    if single_line {
        return edges
            .border(px(stroke))
            .border_color(accent)
            .rounded(px(2. + block));
    }
    let rule = |edge: Range<Pixels>| {
        // Meet the next vertical stroke at each inside corner.
        let start = if edge.start > span.start {
            edge.start - px(stroke)
        } else {
            edge.start
        };
        let end = if edge.end < span.end {
            edge.end + px(stroke)
        } else {
            edge.end
        };
        div()
            .absolute()
            .left(start - span.start)
            .w(end - start)
            .h(px(stroke))
            .bg(accent)
    };
    let prev = prev.map(visible_span);
    let next = next.map(visible_span);
    let side = |x| {
        let inset = |adjacent: &Option<Range<Pixels>>| {
            if adjacent
                .as_ref()
                .is_some_and(|edge| edge.start <= x && x <= edge.end)
            {
                px(block)
            } else {
                px(0.)
            }
        };
        div()
            .absolute()
            .top(inset(&prev))
            .bottom(inset(&next))
            .w(px(stroke))
            .bg(accent)
    };
    edges
        .child(side(span.start).left_0())
        .child(side(span.end).right_0())
        .children(outline_segments(span.clone(), prev.clone()).map(|edge| rule(edge).top_0()))
        .children(outline_segments(span.clone(), next.clone()).map(|edge| rule(edge).bottom_0()))
}

fn open_command(target: &str) -> Command {
    let mut command = Command::new("xdg-open");
    command
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn open(target: Arc<str>, window: &Window, cx: &mut App) {
    #[cfg(test)]
    if cx.has_global::<tests::OpenedLinks>() {
        cx.global_mut::<tests::OpenedLinks>().0.push(target);
        return;
    }
    let task = cx.background_executor().spawn(async move {
        open_command(&target)
            .status()
            .is_ok_and(|status| status.success())
    });
    window
        .spawn(cx, async move |cx| {
            if !task.await {
                fell_core::diagnostic!(WARN, "Could not open link");
                let _ = cx.update(|window, cx| {
                    reader_links::notice(window, cx, reader_links::OPEN_FAILED, true)
                });
            }
        })
        .detach();
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::text_render::PlainText;
    use fell_render::{Block, Inline, html_to_document};

    #[derive(Default)]
    pub(in crate::render::native) struct OpenedLinks(pub Vec<Arc<str>>);

    impl gpui::Global for OpenedLinks {}

    #[test]
    fn plain_link_focus_uses_the_compact_blank_rows() {
        struct Preview(PlainText);

        impl gpui::Render for Preview {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                let palette = crate::render::ThemeKind::Light.palette();
                div()
                    .text_size(px(15.))
                    .line_height(px(24.))
                    .child(crate::render::plain_text(
                        &self.0,
                        palette,
                        (0, Default::default()),
                        true,
                    ))
            }
        }

        let mut app = gpui::TestAppContext::single();
        let preview = app.add_window(|_, _| {
            Preview(PlainText::from("One\n\nTwo\n\nhttps://example.test/three"))
        });
        let mut window = gpui::VisualTestContext::from_window(preview.into(), &app);
        let links = window.update(|window, cx| capture_links(|| window.draw(cx).clear(cx)));
        let [link] = links.as_slice() else {
            panic!("expected one tab stop for the plain-text URL");
        };
        assert_eq!(link.placement().line.get(), (78., 102.));
        assert_eq!((link.top, link.bottom), (78., 102.));
    }

    #[test]
    fn snapshot_links_keep_their_targets_across_cards_and_over_native_links() {
        const FIRST: &str = "https://example.test/first";
        const SECOND: &str = "https://example.test/second";
        const NATIVE: &str = "https://example.test/native";

        fn snapshot(href: &str) -> crate::render::webview::Snapshot {
            crate::render::webview::Snapshot {
                image: Arc::new(gpui::RenderImage::new(smallvec::smallvec![
                    image::Frame::new(image::RgbaImage::new(3, 1),)
                ])),
                width: 240.,
                height: 80.,
                css_width: 240.,
                wide: false,
                clipped: false,
                document_height: 80.,
                resume_heading: None,
                last_row_color: None,
                links: Arc::new([crate::render::webview::WebLink {
                    href: href.into(),
                    label: "Harbour office".into(),
                    rects: vec![[0., 0., 130., 22.]],
                }]),
                text: None,
                fallback_links: Arc::new([]),
                remote_rasters: Arc::default(),
                scroll_anchors: Arc::default(),
            }
        }

        struct Preview {
            first: crate::render::webview::Snapshot,
            second: crate::render::webview::Snapshot,
            fade: bool,
        }

        impl gpui::Render for Preview {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                let palette = crate::render::ThemeKind::Light.palette();
                let card = |picture, id| {
                    crate::render::web_snapshot(
                        picture,
                        240.,
                        palette.surface,
                        palette.dimmed,
                        Some((id, 0x2244cc)),
                        None,
                        (0., None),
                    )
                };
                div()
                    .flex()
                    .flex_col()
                    .w(px(240.))
                    .child(
                        div()
                            .h(px(80.))
                            .flex_shrink_0()
                            .child(card(&self.first, "first")),
                    )
                    .child(
                        div()
                            .relative()
                            .when(self.fade, |card| {
                                card.child(
                                    div().id("native-body-second").absolute().inset_0().child(
                                        crate::render::plain_text(
                                            &PlainText::from(NATIVE),
                                            palette,
                                            (0, crate::render::TextCtx::default()),
                                            true,
                                        ),
                                    ),
                                )
                            })
                            .child(card(&self.second, "second")),
                    )
            }
        }

        for fade in [false, true] {
            let mut app = gpui::TestAppContext::single();
            let preview = app.add_window(|_, cx| {
                cx.set_global(OpenedLinks::default());
                Preview {
                    first: snapshot(FIRST),
                    second: snapshot(SECOND),
                    fade,
                }
            });
            let mut window = gpui::VisualTestContext::from_window(preview.into(), &app);
            window.update(|window, cx| {
                window.draw(cx).clear(cx);
                window.focus_next(cx);
            });
            window.simulate_keystrokes("enter");
            let point = point(px(12.), px(88.));
            window.simulate_mouse_move(point, None, gpui::Modifiers::default());
            window.simulate_click(point, gpui::Modifiers::default());
            window.simulate_keystrokes("enter y");
            assert_eq!(
                app.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some(SECOND),
            );
            window.update(|_, cx| {
                let opened: Vec<_> = cx
                    .global::<OpenedLinks>()
                    .0
                    .iter()
                    .map(AsRef::as_ref)
                    .collect();
                assert_eq!(opened, [FIRST, SECOND, SECOND], "fade: {fade}");
            });
        }
    }

    #[test]
    fn mailto_status_bar_and_opener_use_the_same_canonical_target() {
        let raw = "mailto:ada@example.com, bea@example.com?Subject=Hi&body=Text&priority=high";
        let canonical = "mailto:ada@example.com,bea@example.com?subject=Hi&body=Text";
        let check = |label: &str, target: &str| {
            let preview = link_preview(label, target).unwrap();
            assert!(!preview.mismatch);
            let command = open_command(target);
            assert_eq!(command.get_program(), "xdg-open");
            assert!(command.get_args().eq([std::ffi::OsStr::new(canonical)]));
            assert_eq!(
                format!("{}{}{}", preview.scheme, preview.destination, preview.tail),
                canonical
            );
        };

        let plain = PlainText::from(raw);
        let [link] = plain.links.as_ref() else {
            panic!("{plain:?}");
        };
        assert_eq!(&plain[link.range.clone()], raw);
        check(&plain[link.range.clone()], &link.target);
        assert!(
            link_preview(
                "mailto:ada@example.com, cyd@example.com?Subject=Hi",
                canonical
            )
            .unwrap()
            .mismatch
        );

        let html = html_to_document(&format!(
            "<a href=\"{}\">Write to us</a>",
            raw.replace('&', "&amp;")
        ));
        let [Block::Paragraph { inlines }] = html.blocks.as_slice() else {
            panic!("{html:?}");
        };
        let [Inline::Link { href, .. }] = inlines.as_slice() else {
            panic!("{inlines:?}");
        };
        check("Write to us", &checked_target(href).unwrap());
    }

    #[test]
    fn mailto_preview_matches_path_recipients_and_flags_other_destinations() {
        for (raw, target, destination, mismatch) in [
            (
                "mailto:ada@example.com?subject=Hi&reply-to=evil@attacker.com",
                "mailto:ada@example.com?subject=Hi",
                "ada@example.com",
                true,
            ),
            (
                "mailto:ada@example.com?subject=See https://user:pass@evil.test",
                "mailto:ada@example.com?subject=See%20https%3A%2F%2Fuser%3Apass%40evil.test",
                "ada@example.com",
                true,
            ),
            (
                "mailto:ada@example.com?subject=https://evil.test",
                "mailto:ada@example.com?subject=https%3A%2F%2Fevil.test",
                "ada@example.com",
                true,
            ),
            (
                "mailto:ada@example.com, bea@example.com?Subject=Hi",
                "mailto:ada@example.com,bea@example.com?subject=Hi",
                "ada@example.com,bea@example.com",
                false,
            ),
            (
                "mailto:ada+tag@example.com,bea@example.com?Subject=Hi",
                "mailto:ada%2Btag@example.com,bea@example.com?subject=Hi",
                "ada%2Btag@example.com,bea@example.com",
                false,
            ),
        ] {
            let html = html_to_document(&format!(
                "<a href=\"{source}\">{source}</a>",
                source = raw.replace('&', "&amp;"),
            ));
            let [Block::Paragraph { inlines }] = html.blocks.as_slice() else {
                panic!("{html:?}");
            };
            let [Inline::Link { href, children }] = inlines.as_slice() else {
                panic!("{inlines:?}");
            };
            let [Inline::Text(text)] = children.as_slice() else {
                panic!("{children:?}");
            };
            let target_link = checked_target(href).unwrap();
            assert_eq!(target_link.as_ref(), target);
            let preview = link_preview(text, &target_link).unwrap();
            assert_eq!(preview.destination.as_str(), destination);
            assert_eq!(preview.mismatch, mismatch, "{raw}");
        }

        let target = "mailto:ada@example.com,bea@example.com?subject=Hi";
        let preview = link_preview("ada@example.com", target).unwrap();
        assert_eq!(
            preview.destination.as_str(),
            "ada@example.com,bea@example.com"
        );
        assert!(!preview.mismatch);
        assert!(
            link_preview("Write here? &evil.test", target)
                .unwrap()
                .mismatch
        );
    }

    #[test]
    fn wrapped_outlines_only_draw_exposed_horizontal_segments() {
        let fragment = |left, width| Bounds {
            origin: point(px(left), px(0.)),
            size: size(px(width), px(20.)),
        };
        let segments = |rect: &Bounds<Pixels>, neighbor: Option<&Bounds<Pixels>>| {
            outline_segments(
                outline_span(rect, 2.),
                neighbor.map(|rect| outline_span(rect, 2.)),
            )
            .collect::<Vec<_>>()
        };
        let long = fragment(0., 100.);
        let short = fragment(0., 60.);
        let full = px(-2.)..px(102.);
        let overhang = px(62.)..px(102.);

        // Longer first: the first row closes only its overhang at the seam.
        assert_eq!(segments(&long, None), std::slice::from_ref(&full));
        assert_eq!(
            segments(&long, Some(&short)),
            std::slice::from_ref(&overhang)
        );
        assert!(segments(&short, Some(&long)).is_empty());
        assert_eq!(segments(&short, None), [px(-2.)..px(62.)]);

        // Shorter first: the same overhang belongs to the second row's top.
        assert_eq!(segments(&short, None), [px(-2.)..px(62.)]);
        assert!(segments(&short, Some(&long)).is_empty());
        assert_eq!(segments(&long, Some(&short)), [overhang]);
        assert_eq!(segments(&long, None), [full]);

        // Equal widths leave the whole seam open.
        assert!(segments(&long, Some(&long)).is_empty());

        let inset = fragment(20., 60.);
        assert_eq!(
            segments(&long, Some(&inset)),
            [px(-2.)..px(18.), px(82.)..px(102.)]
        );
    }
}
