//! Copying reader text: `Ctrl-c` and `Ctrl-Shift-c`, `Esc` to let go of a
//! selection, and the right-click menu. The selection itself lives in
//! [`crate::render::ReaderSelection`].

use gpui::{
    ClipboardItem, Context, KeyDownEvent, MouseButton, Window, anchored, deferred, div, prelude::*,
    px, rgb,
};

use super::{Inbox, Overlay, Pane};

/// Pixels the menu rises through as it fades in.
const MENU_RISE_PX: f32 = 3.;

impl Inbox {
    /// Copy and `Esc` while text is selected in the reader. Returns whether
    /// the key was used.
    pub(super) fn reader_selection_key(
        &mut self,
        event: &KeyDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.session.overlay != Overlay::None || !self.session.chord.is_empty() {
            return false;
        }
        let stroke = &event.keystroke;
        let modifiers = stroke.modifiers;
        if stroke.key == "c" && modifiers.control && !modifiers.alt && !modifiers.platform {
            return self.copy_reader_selection(cx);
        }
        // Esc lets go of a selection while the reader has the keys.
        if stroke.key == "escape"
            && !modifiers.modified()
            && self.session.pane == Pane::Conversation
        {
            if self.reader_selection.menu_open() {
                self.reader_selection.close_menu();
                cx.notify();
                return true;
            }
            if self.reader_selection.is_active() {
                self.reader_selection.clear();
                cx.notify();
                return true;
            }
        }
        false
    }

    /// Put the selected text on the clipboard and the primary selection.
    pub(super) fn copy_reader_selection(&mut self, cx: &mut Context<Self>) -> bool {
        self.reader_selection.close_menu();
        let Some(text) = self.reader_selection.text() else {
            return false;
        };
        cx.write_to_primary(ClipboardItem::new_string(text.clone()));
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.session.show_toast("Copied", false);
        self.expire_action_notice(cx);
        cx.notify();
        true
    }

    /// The right-click menu over a selection.
    pub(super) fn reader_selection_menu(
        &mut self,
        reader_shown: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Deferred> {
        if !reader_shown || self.session.overlay != Overlay::None {
            self.reader_selection.dismiss_menu();
            return None;
        }
        let frame = self
            .reader_selection
            .menu_frame(self.frame_now, self.motion.motion);
        if frame.animating {
            window.request_animation_frame();
        }
        let (at, alpha, live) = match (frame.open, frame.leaving) {
            (Some((at, alpha)), _) => (at, alpha, true),
            (None, Some((at, alpha))) => (at, alpha, false),
            (None, None) => return None,
        };
        let theme = &self.theme;
        let surface = theme.recipient_surface;
        // Hover is tracked here, not left to a style: the row's text takes
        // colours readable on the fill it is painted on.
        let hovered = live && self.reader_selection.menu_hovered();
        let (label, key) = menu_text(theme, hovered);
        let row = div()
            .id("reader-selection-copy")
            .flex()
            .items_center()
            .justify_between()
            .gap(px(24.))
            .px(px(10.))
            .py(px(4.))
            .rounded(px(4.))
            .text_color(rgb(label))
            .child("Copy")
            .child(div().text_color(rgb(key)).child(crate::keymap::key_label(
                crate::keymap::KeyId::Ctrl('c'),
                "",
            )))
            .when(hovered, |row| row.bg(rgb(theme.recipient_selection)))
            .when(live, |row| {
                row.on_hover(cx.listener(|inbox, hovered: &bool, _, cx| {
                    inbox.reader_selection.set_menu_hovered(*hovered);
                    cx.notify();
                }))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|inbox, _, _, cx| {
                    inbox.copy_reader_selection(cx);
                    cx.stop_propagation();
                }))
            });
        let menu = div()
            .id("reader-selection-menu")
            .mt(px(MENU_RISE_PX * (1. - alpha)))
            .p(px(4.))
            .min_w(px(140.))
            .rounded_md()
            .border_1()
            .border_color(rgb(crate::theme::strong_border(theme)))
            .bg(rgb(surface))
            .shadow_lg()
            .text_size(px(theme.ui_px - 1.))
            .opacity(alpha)
            .when(live, |menu| {
                menu.occlude()
                    .on_mouse_down_out(cx.listener(|inbox, _, _, cx| {
                        inbox.reader_selection.close_menu();
                        cx.notify();
                    }))
            })
            .child(row);
        let at = at + gpui::point(px(2.), px(2.));
        Some(deferred(anchored().position(at).snap_to_window().child(menu)).with_priority(2))
    }
}

/// The menu's label and key colours on its own fill, or on the row under
/// the pointer: the app's popup text, kept at AA on that fill.
pub(crate) fn menu_text(theme: &crate::theme::Theme, hovered: bool) -> (u32, u32) {
    let (fill, (label, _)) = if hovered {
        (theme.recipient_selection, theme.recipient_selected_text)
    } else {
        (theme.recipient_surface, theme.recipient_text)
    };
    let readable = |color| crate::theme::ensure_all(color, &[fill], crate::theme::TEXT_CONTRAST);
    // The key starts from the dimmed colour so it stays behind the label.
    (readable(label), readable(theme.dimmed))
}
