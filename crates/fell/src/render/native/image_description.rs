use std::{cell::Cell, rc::Rc};

use gpui::{
    AnyElement, AnyTooltip, App, AvailableSpace, Bounds, Context, Div, ElementId, FocusHandle,
    Font, MouseButton, Pixels, Render, ScrollHandle, SharedString, Window, div, point, prelude::*,
    px,
};

use super::{Palette, paint};
use crate::ui_scale::space;
use crate::view::reader_links::{self, Placement};

#[cfg(test)]
thread_local! {
    static DESCRIPTION_BOUNDS: Cell<Option<Bounds<Pixels>>> = const { Cell::new(None) };
}

struct Description {
    text: SharedString,
    font: Font,
    palette: Palette,
    scroll: ScrollHandle,
    pointer_offset: bool,
}

impl Render for Description {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let tooltip = div()
            .when(self.pointer_offset, |tooltip| {
                tooltip.pl(px(10.)).pt(px(14.))
            })
            .child(
                div()
                    .id("image-description-text")
                    .max_w(px(320.).min(window.viewport_size().width - px(space::XL)))
                    .max_h(window.viewport_size().height * 0.6)
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(paint(self.palette.border))
                    .bg(paint(self.palette.surface))
                    .text_color(paint(self.palette.foreground))
                    .font(self.font.clone())
                    .text_sm()
                    .whitespace_normal()
                    .child(self.text.clone()),
            );
        #[cfg(test)]
        let tooltip = tooltip.child(
            gpui::canvas(
                |_, _, _| (),
                |bounds, (), _, _| DESCRIPTION_BOUNDS.set(Some(bounds)),
            )
            .absolute()
            .inset_0(),
        );
        tooltip
    }
}

struct DescriptionFocus {
    handle: FocusHandle,
    placement: Rc<Placement>,
    scroll: ScrollHandle,
    hover_anchor: Cell<(Option<Bounds<Pixels>>, usize)>,
}

pub(super) fn with_description(
    placeholder: Div,
    alt: &str,
    label: &SharedString,
    (caption_padding, caption_height): (Pixels, Pixels),
    palette: Palette,
    reader_focus: fn(&Window, &App) -> Option<FocusHandle>,
) -> Div {
    if alt.trim().is_empty() {
        return placeholder;
    }
    let id = ElementId::named_usize("image-description", alt.as_ptr() as usize);
    let text = SharedString::from(alt.to_owned());
    let label = label.clone();
    placeholder.relative().child(
        div().id(id).absolute().inset_0().child(
            gpui::canvas(
                move |bounds, window, cx| {
                    let visible = bounds.intersect(&window.content_mask().bounds);
                    if visible.is_empty() {
                        return None;
                    }
                    // Fully readable captions keep the usual link-only tab order.
                    if bounds.size.height >= caption_height && !label.contains(['\n', '\r']) {
                        let font_size = window.rem_size() * 0.875;
                        let line = window.text_system().layout_line(
                            &label,
                            font_size,
                            &[window.text_style().to_run(label.len())],
                            None,
                        );
                        if line.width + 2. * caption_padding <= bounds.size.width {
                            return None;
                        }
                    }
                    let state = window.use_keyed_state("description-focus", cx, |window, cx| {
                        // The keyed state is released when this overlay leaves
                        // the draw, including when a decoded image replaces it.
                        cx.on_release_in(
                            window,
                            move |state: &mut DescriptionFocus, window, cx| {
                                if state.handle.is_focused(window) {
                                    if let Some(focus) = reader_focus(window, cx) {
                                        window.focus(&focus, cx);
                                    } else {
                                        window.blur(cx);
                                    }
                                }
                            },
                        )
                        .detach();
                        DescriptionFocus {
                            handle: cx.focus_handle().tab_stop(true),
                            placement: Rc::new(Placement {
                                line: Cell::default(),
                                visible: Cell::new(true),
                                group: super::select::active_group(),
                                target: None,
                                preview: None,
                                wide: Default::default(),
                            }),
                            scroll: ScrollHandle::new(),
                            hover_anchor: Cell::default(),
                        }
                    });
                    let DescriptionFocus {
                        handle,
                        placement,
                        scroll,
                        hover_anchor,
                    } = state.read(cx);
                    let (previous, mut hover_id) = hover_anchor.get();
                    if previous != Some(visible) {
                        // GPUI keeps its hover tooltip at the original pointer
                        // position. Retire that hitbox's state when it moves.
                        hover_id = hover_id.wrapping_add(1);
                        hover_anchor.set((Some(visible), hover_id));
                    }
                    let (caption_top, caption_bottom) = if caption_height > px(0.) {
                        let half_line = caption_height.min(bounds.size.height) / 2.;
                        (bounds.center().y - half_line, bounds.center().y + half_line)
                    } else {
                        (bounds.top(), bounds.bottom())
                    };
                    placement
                        .line
                        .set((caption_top.into(), caption_bottom.into()));
                    reader_links::register(window, cx, handle, placement);
                    let handle = handle.clone();
                    let scroll = scroll.clone();
                    let focused = handle.is_focused(window);
                    let tooltip = {
                        let scroll = scroll.clone();
                        let font = window.text_style().font();
                        move |pointer_offset, cx: &mut App| {
                            let text = text.clone();
                            let scroll = scroll.clone();
                            cx.new(|_| Description {
                                text,
                                font: font.clone(),
                                palette,
                                scroll,
                                pointer_offset,
                            })
                            .into()
                        }
                    };
                    if focused {
                        let focus = handle.clone();
                        let state = state.downgrade();
                        let view = tooltip(false, cx);
                        window.set_tooltip(AnyTooltip {
                            view,
                            mouse_position: point(
                                (bounds.left() + caption_padding).max(visible.left()),
                                caption_bottom.clamp(visible.top(), visible.bottom())
                                    + px(space::XS),
                            ),
                            check_visible_and_update: Rc::new(move |_, window, _| {
                                focus.is_focused(window) && state.upgrade().is_some()
                            }),
                        });
                    }
                    let mut control = div()
                        .id(("image-description-target", hover_id))
                        .size_full()
                        .track_focus(&handle)
                        .when(!focused, |control| {
                            control.hoverable_tooltip(move |_, cx| tooltip(true, cx))
                        })
                        .when(focused, |control| {
                            control.border_1().border_color(paint(palette.accent))
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, window, cx| {
                            reader_links::clicked(window, cx, &handle);
                            window.focus(&handle, cx);
                            cx.stop_propagation();
                        })
                        .on_key_down(move |event, window, cx| {
                            let max = scroll.max_offset().y;
                            if max <= px(0.)
                                || event.keystroke.modifiers != gpui::Modifiers::default()
                            {
                                return;
                            }
                            let step = match event.keystroke.key.as_str() {
                                "j" | "down" => -24.,
                                "k" | "up" => 24.,
                                _ => return,
                            };
                            let offset = (scroll.offset().y + px(step)).clamp(-max, px(0.));
                            scroll.set_offset(point(px(0.), offset));
                            window.refresh();
                            cx.stop_propagation();
                        })
                        .into_any_element();
                    control.prepaint_as_root(
                        bounds.origin,
                        bounds.size.map(AvailableSpace::Definite),
                        window,
                        cx,
                    );
                    Some(control)
                },
                |_, control: Option<AnyElement>, window, cx| {
                    if let Some(mut control) = control {
                        control.paint(window, cx);
                    }
                },
            )
            .size_full(),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_stops_only_on_the_placeholder_with_a_clipped_caption() {
        const CLIPPED_ALT: &str = "Clipped caption";

        struct Preview {
            after: FocusHandle,
            clipped_layout: Option<gpui::TextLayout>,
        }

        impl Render for Preview {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let placeholder = |alt: &str, width: f32| {
                    let label = SharedString::from(format!("Image blocked · {alt}"));
                    let text = gpui::StyledText::new(label.clone());
                    let text_layout = text.layout().clone();
                    let tile = with_description(
                        div().w(px(width)).h(px(40.)).relative().child(
                            super::super::image_caption_overlay(
                                div().truncate().text_sm().child(text),
                                true,
                            )
                            .absolute()
                            .inset_0(),
                        ),
                        alt,
                        &label,
                        (px(0.), px(20.)),
                        crate::render::ThemeKind::Light.palette(),
                        |_, _| None,
                    );
                    (tile, text_layout)
                };
                let (clipped, layout) = placeholder(CLIPPED_ALT, 42.);
                self.clipped_layout = Some(layout);
                div()
                    .flex()
                    .flex_col()
                    .child(placeholder("Full caption", 400.).0)
                    .child(clipped)
                    .child(div().id("after-description").track_focus(&self.after))
            }
        }

        let mut app = gpui::TestAppContext::single();
        let preview = app.add_window(|_, cx| Preview {
            after: cx.focus_handle().tab_stop(true),
            clipped_layout: None,
        });
        let after = preview
            .update(&mut app, |preview, _, _| preview.after.clone())
            .unwrap();
        let mut window = gpui::VisualTestContext::from_window(preview.into(), &app);
        window.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.focus_next(cx);
            let description = window.focused(cx).unwrap();
            assert!(description != after);
            window.draw(cx).clear(cx);
            // The second tile starts at 40px. Its caption ends at 70px,
            // with a 4px gutter and GPUI's 1px tooltip offset.
            assert_eq!(DESCRIPTION_BOUNDS.take().unwrap().top(), px(75.));
            window.focus_next(cx);
            assert!(after.is_focused(window));
        });
        preview
            .update(&mut app, |preview, _, _| {
                let clipped = preview
                    .clipped_layout
                    .as_ref()
                    .unwrap()
                    .line_layout_for_index(0)
                    .unwrap();
                assert!(clipped.len() < "Image blocked · Clipped caption".len());
                assert!(clipped.width() <= px(42.));
            })
            .unwrap();
    }

    #[test]
    fn a_retired_description_returns_navigation_to_the_reader() {
        use std::sync::Arc;

        struct Preview {
            focus: FocusHandle,
            scroll: ScrollHandle,
            image: Option<Arc<gpui::RenderImage>>,
        }

        impl Render for Preview {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let width = if window.viewport_size().width < px(600.) {
                    px(42.)
                } else {
                    px(400.)
                };
                let tile = div().w(width).h(px(40.)).flex_none();
                let tile = if let Some(image) = &self.image {
                    tile.child(gpui::img(image.clone()))
                } else {
                    let alt = "The wind on the bay";
                    let label = SharedString::from(format!("Image blocked · {alt}"));
                    with_description(
                        tile.child(label.clone()),
                        alt,
                        &label,
                        (px(0.), px(20.)),
                        crate::render::ThemeKind::Light.palette(),
                        |window, cx| {
                            window
                                .root::<Preview>()
                                .flatten()
                                .map(|preview| preview.read(cx).focus.clone())
                        },
                    )
                };
                div()
                    .id("reader")
                    .track_focus(&self.focus)
                    .on_key_down(cx.listener(|reader, event: &gpui::KeyDownEvent, _, cx| {
                        if event.keystroke.key == "j" {
                            reader
                                .scroll
                                .set_offset(reader.scroll.offset() - point(px(0.), px(20.)));
                            cx.notify();
                        }
                    }))
                    .child(
                        div()
                            .id("reader-scroll")
                            .h(px(90.))
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .flex()
                            .flex_col()
                            .child(tile)
                            .child(div().h(px(300.)).flex_none()),
                    )
            }
        }

        for change in ["scroll", "image arrival", "resize"] {
            let mut app = gpui::TestAppContext::single();
            let preview = app.add_window(|_, cx| Preview {
                focus: cx.focus_handle(),
                scroll: ScrollHandle::new(),
                image: None,
            });
            let (root, scroll) = preview
                .update(&mut app, |preview, _, _| {
                    (preview.focus.clone(), preview.scroll.clone())
                })
                .unwrap();
            let mut window = gpui::VisualTestContext::from_window(preview.into(), &app);
            window.simulate_resize(gpui::size(px(320.), px(240.)));
            window.update(|window, cx| {
                window.focus(&root, cx);
                window.draw(cx).clear(cx);
                window.focus_next(cx);
                window.draw(cx).clear(cx);
            });
            let description = window.update(|window, cx| window.focused(cx).unwrap());
            assert!(description != root, "{change}");
            assert!(DESCRIPTION_BOUNDS.take().is_some(), "{change}");

            match change {
                "scroll" => scroll.set_offset(point(px(0.), px(-80.))),
                "image arrival" => preview
                    .update(&mut app, |preview, _, cx| {
                        preview.image =
                            Some(Arc::new(gpui::RenderImage::new(smallvec::smallvec![
                                image::Frame::new(image::RgbaImage::new(1, 1))
                            ])));
                        cx.notify();
                    })
                    .unwrap(),
                _ => window.simulate_resize(gpui::size(px(800.), px(240.))),
            }
            window.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
            assert!(
                window.update(|window, _| root.is_focused(window)),
                "{change}"
            );
            assert!(DESCRIPTION_BOUNDS.get().is_none(), "{change}");
            let offset = scroll.offset().y;
            window.simulate_keystrokes("j");
            assert_eq!(scroll.offset().y, offset - px(20.), "{change}");
        }
    }
}
