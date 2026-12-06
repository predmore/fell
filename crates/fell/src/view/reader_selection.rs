//! Copying reader text: `Ctrl-c` and `Ctrl-Shift-c`, `Esc` to let go of a
//! selection, the right-click menu, and keyboard visual mode (`v`). The
//! selection itself lives in [`crate::render::ReaderSelection`].

use gpui::{
    ClipboardItem, Context, DispatchPhase, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Window, anchored, deferred, div, prelude::*, px, rgb,
};

use super::{Inbox, Overlay, Pane, key_from};
use crate::keymap::{self, Action, KeyId, SeqMatch};
use crate::render::{
    CopyTarget, SelectionFind, SelectionMove as Move, SelectionObject, SelectionOnScreen,
    VisualKind, VisualStart,
};

/// Space kept between the visual head's line and the reader's edges.
const REVEAL_MARGIN_PX: f32 = 48.;

/// The most half pages a count moves at once.
const MAX_VISUAL_PAGES: usize = 50;

/// Pixels the menu rises through as it fades in.
const MENU_RISE_PX: f32 = 3.;

/// Observe the pointer before the reader and overlays handle it.
pub(super) fn trace_pointer(
    reader_focused: bool,
    reader_visible: bool,
    overlay: bool,
) -> impl IntoElement {
    gpui::canvas(
        |_, _, _| (),
        move |_, (), window, _| {
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, _| {
                if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                    eprintln!(
                        "fell-selection window down position={:?} clicks={} shift={} first_mouse={} active={} reader_focused={reader_focused} reader_visible={reader_visible} overlay={overlay}",
                        event.position, event.click_count, event.modifiers.shift, event.first_mouse,
                        window.is_window_active(),
                    );
                }
            });
            window.on_mouse_event(|event: &MouseMoveEvent, phase, _, _| {
                if phase == DispatchPhase::Capture && event.pressed_button == Some(MouseButton::Left) {
                    eprintln!("fell-selection window drag position={:?}", event.position);
                }
            });
            window.on_mouse_event(|event: &MouseUpEvent, phase, _, _| {
                if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                    eprintln!("fell-selection window up position={:?}", event.position);
                }
            });
        },
    )
    .absolute()
    .size_0()
}

impl Inbox {
    /// Copy and `Esc` while text is selected in the reader. Returns whether
    /// the key was used.
    pub(super) fn reader_selection_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.session.overlay != Overlay::None || !self.session.chord.is_empty() {
            return false;
        }
        let stroke = &event.keystroke;
        let modifiers = stroke.modifiers;
        if stroke.key == "c" && modifiers.control && !modifiers.alt && !modifiers.platform {
            // A count or prefix waiting in visual mode goes with it.
            self.reader_visual_input = VisualInput::default();
            cx.notify();
            self.reader_selection.refresh_block(window);
            return self.copy_reader_selection(cx);
        }
        if !self.session.agent_focused
            && self.reader_selection.visual().is_some()
            && self.session.pane == Pane::Conversation
        {
            return self.reader_visual_key(event, window, cx);
        }
        // Esc in the list lets go of a selection kept in the reader first;
        // the next Esc acts in the list, one layer at a time. With one pane
        // at a time the reader is out of sight, so the same Esc acts on the
        // list too.
        if stroke.key == "escape"
            && !modifiers.modified()
            && self.session.pane == Pane::List
            && self.reader_selection.is_active()
        {
            self.reader_selection.clear();
            cx.notify();
            return f32::from(window.viewport_size().width) >= crate::present::NARROW_WIDTH;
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
        let copied = self.copy_selection(&self.reader_selection.clone(), cx);
        if crate::render::selection_trace_enabled() {
            eprintln!("fell-selection reader copy has_text={copied}");
        }
        copied
    }

    fn copy_selection(
        &mut self,
        selection: &crate::render::ReaderSelection,
        cx: &mut Context<Self>,
    ) -> bool {
        selection.close_menu();
        let Some(text) = selection.text() else {
            return false;
        };
        self.copy_reader_text(text, cx);
        true
    }

    fn copy_reader_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.copy_text(text, "Copied", cx);
    }

    /// Put `text` on the clipboard and the primary selection, and say so in
    /// the status bar on the same frame.
    pub(super) fn copy_text(
        &mut self,
        text: String,
        notice: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_primary(ClipboardItem::new_string(text.clone()));
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.session.show_toast(notice, false);
        self.expire_action_notice(cx);
        cx.notify();
    }

    /// `Space y y` or `Ctrl-c` with nothing selected: say so, with the key
    /// that starts a selection.
    pub(super) fn nothing_selected(&mut self, cx: &mut Context<Self>) {
        let keymap = &self.session.keymap;
        let key = keymap
            .bindings_for(Action::ReaderVisual)
            .into_iter()
            .find_map(|binding| match binding.keys.as_slice() {
                [key] => Some(keymap::key_label(*key, &keymap.leader_name)),
                _ => None,
            });
        let notice = match key {
            Some(key) => format!("No text selected · {key}"),
            None => "No text selected".to_owned(),
        };
        self.nothing_to_copy(notice, cx);
    }

    /// Say why a copy command found nothing to copy.
    pub(super) fn nothing_to_copy(&mut self, notice: impl Into<String>, cx: &mut Context<Self>) {
        self.session.show_toast(notice, false);
        self.expire_action_notice(cx);
        cx.notify();
    }

    /// Copy the address of the message being read (or the thread's
    /// latest, from the list), including when the address is clipped in the header.
    pub(super) fn copy_sender_address(&mut self, cx: &mut Context<Self>) {
        let Some((email, notice)) = self
            .reader_copy_target()
            .and_then(|message| crate::present::address_copy(&message.email))
        else {
            self.nothing_to_copy("No message to copy an address from", cx);
            return;
        };
        self.copy_text(email, notice, cx);
    }

    /// The message a copy command reads: the one under the reader's cursor,
    /// or the thread's latest from the list. Drafts count, unlike for a
    /// reply.
    fn reader_copy_target(&self) -> Option<&crate::present::ConvMessage> {
        // After a row move, the reader can still be showing the previous thread.
        let loaded = self.open_thread.is_some() && self.open_thread == self.session.cursor_id;
        if !loaded {
            return None;
        }
        match self.session.pane {
            Pane::Conversation => self.session.message_at_row(self.session.message_cursor),
            Pane::List => self.session.messages.last(),
        }
    }

    /// `Space y r`: everyone the message went to openly, To and Cc. A Bcc
    /// is left out, and the notice says so: pasted into another message it
    /// would show who was blind-copied. The button, the menu and `Space y p`
    /// still copy that person on purpose.
    pub(super) fn copy_recipients(&mut self, cx: &mut Context<Self>) {
        let groups = self
            .reader_copy_target()
            .and_then(|message| message.recipients.as_ref())
            .map_or(&[][..], |line| line.groups.as_slice());
        let (blind, open): (Vec<_>, Vec<_>) = groups.iter().partition(|group| group.label == "bcc");
        let addresses: Vec<_> = open
            .iter()
            .flat_map(|group| &group.addresses)
            .map(|address| {
                crate::present::name_and_address(address.name.as_deref(), &address.email)
            })
            .filter(|address| !address.is_empty())
            .collect();
        let left_out = blind.iter().any(|group| !group.addresses.is_empty());
        let copied = match addresses.len() {
            0 if left_out => {
                return self.nothing_to_copy("No To or Cc recipients · bcc left out", cx);
            }
            0 => return self.nothing_to_copy("No recipients to copy", cx),
            1 => "Copied 1 address".to_owned(),
            count => format!("Copied {count} addresses"),
        };
        let notice = if left_out {
            format!("{copied} · bcc left out")
        } else {
            copied
        };
        self.copy_text(addresses.join(", "), notice, cx);
    }

    pub(super) fn copy_subject(&mut self, cx: &mut Context<Self>) {
        // The same text the subject's copy button and menu copy.
        let subject = self
            .reader_copy_target()
            .map(|_| CopyTarget::subject(&self.shown_subject()));
        match subject.filter(|subject| !subject.text().trim().is_empty()) {
            Some(subject) => self.copy_text(subject.text(), subject.notice(), cx),
            None => self.nothing_to_copy("No subject to copy", cx),
        }
    }

    /// The reply key, when it will answer the same message as the menu.
    fn selection_reply_key(&self, group: &str, note_visible: bool) -> Option<KeyId> {
        if self.session.overlay != Overlay::None
            || !self.session.chord.is_empty()
            || !self.search_conversation_live()
            || self.open_thread.is_none()
            || self.open_thread != self.session.cursor_id
        {
            return None;
        }
        let keymap = &self.session.keymap;
        keymap
            .bindings_for(Action::Reply)
            .into_iter()
            .find_map(|binding| {
                let [key] = binding.keys.as_slice() else {
                    return None;
                };
                let resolved = keymap.first_chord_key(*key);
                if keymap::match_seq(keymap, &[resolved]) != SeqMatch::Action(Action::Reply)
                    || self.session.note_takes_key(*key, note_visible)
                {
                    return None;
                }
                self.session
                    .reply_target_at(self.message_cursor_for_key(*key))
                    .filter(|target| target.id == group)
                    .map(|_| *key)
            })
    }

    /// The right-click menu over a selection or link.
    pub(super) fn reader_selection_menu(
        &mut self,
        reader_shown: bool,
        note_visible: bool,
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
        let (target, alpha, live) = match (frame.open, frame.leaving) {
            (Some((target, alpha)), _) => (target, alpha, true),
            (None, Some((target, alpha))) => (target, alpha, false),
            (None, None) => return None,
        };
        let theme = &self.theme;
        let surface = theme.recipient_surface;
        let hovered_row = self.reader_selection.menu_hovered().filter(|_| live);
        if live && target.has_text && self.session.note().is_some() {
            // Wheel and layout changes can alter what the note's next
            // prepaint finds, even with a settled menu on screen.
            let inbox = cx.weak_entity();
            window.defer(cx, move |_, cx| {
                let _ = inbox.update(cx, |inbox, cx| {
                    if inbox.note_in_view() != note_visible {
                        cx.notify();
                    }
                });
            });
        }
        let reply_key = self
            .reader_selection
            .group()
            .and_then(|group| self.selection_reply_key(group.as_ref(), note_visible))
            .map(|key| keymap::key_label(key, &self.session.keymap.leader_name));
        // Teach the key where there is one: the sender of the message being
        // read, and the subject.
        let copy_key = |action| {
            self.session
                .chord
                .is_empty()
                .then(|| keymap::binding_text(&self.session.keymap, action))
                .filter(|keys| !keys.is_empty())
        };
        let sender = self
            .reader_copy_target()
            .map(|message| message.email.trim());
        let mut copy_rows = target
            .copy
            .as_ref()
            .map_or_else(Vec::new, copy_rows)
            .into_iter()
            .map(|(name, item)| {
                let key = match (&target.copy, name) {
                    (Some(CopyTarget::Person { email, .. }), "Copy address")
                        if sender.is_some_and(|sender| sender.eq_ignore_ascii_case(email)) =>
                    {
                        copy_key(Action::CopySenderAddress)
                    }
                    (Some(CopyTarget::Subject(_)), _) => copy_key(Action::CopySubject),
                    _ => None,
                };
                (name, key, item)
            });
        let rows = [
            target.has_text.then(|| {
                (
                    "Copy",
                    self.session
                        .chord
                        .is_empty()
                        .then(|| keymap::key_label(KeyId::Ctrl('c'), "")),
                    MenuItem::Copy,
                )
            }),
            copy_rows.next(),
            copy_rows.next(),
            target
                .link
                .map(|link| ("Copy link", None, MenuItem::CopyLink(link))),
            target
                .has_text
                .then_some(("Reply with quote", reply_key, MenuItem::Reply)),
        ];
        let rows = rows
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(index, (name, key, item))| {
                // Hover is tracked here, not left to a style: the row's text
                // takes colours readable on the fill it is painted on.
                let hovered = hovered_row == Some(index);
                let (label, key_color) = menu_text(theme, hovered);
                div()
                    .id(("reader-selection-row", index))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(24.))
                    .px(px(10.))
                    .py(px(4.))
                    .rounded(px(4.))
                    .text_color(rgb(label))
                    .child(name)
                    .when_some(key, |row, key| {
                        row.child(div().text_color(rgb(key_color)).child(key))
                    })
                    .when(hovered, |row| row.bg(rgb(theme.recipient_selection)))
                    .when(live, |row| {
                        row.on_hover(cx.listener(move |inbox, hovered: &bool, _, cx| {
                            inbox.reader_selection.set_menu_hovered(index, *hovered);
                            cx.notify();
                        }))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(
                            move |inbox, _, window, cx| {
                                inbox.reader_selection.refresh_block(window);
                                inbox.menu_item(&item, cx);
                                cx.stop_propagation();
                            },
                        ))
                    })
            })
            .collect::<Vec<_>>();
        let menu = div()
            .id("reader-selection-menu")
            .mt(px(MENU_RISE_PX * (1. - alpha)))
            .p(px(4.))
            .min_w(px(140.))
            .border_1()
            .border_color(rgb(crate::theme::strong_border(theme)))
            .bg(rgb(surface))
            .map(|card| crate::elevation::panel(card, theme))
            .text_size(px(theme.ui_px - 1.))
            .opacity(alpha)
            .when(live, |menu| {
                menu.occlude()
                    .on_mouse_down_out(cx.listener(|inbox, _, _, cx| {
                        inbox.reader_selection.close_menu();
                        cx.notify();
                    }))
            })
            .children(rows);
        let at = target.at + gpui::point(px(2.), px(2.));
        Some(deferred(anchored().position(at).snap_to_window().child(menu)).with_priority(2))
    }
}

/// What the menu offers for a person or the subject under the pointer: a
/// person's address alone or with their name, as a To line takes it; the
/// subject whole.
pub(super) fn copy_rows(target: &CopyTarget) -> Vec<(&'static str, MenuItem)> {
    if target.is_empty() {
        return Vec::new();
    }
    match target {
        CopyTarget::Person { name, email } => {
            let Some((address, notice)) = crate::present::address_copy(email) else {
                return Vec::new();
            };
            let both = crate::present::name_and_address(name.as_deref(), &address);
            vec![
                ("Copy address", MenuItem::CopyText(address, notice)),
                (
                    "Copy name and address",
                    MenuItem::CopyText(both.clone(), format!("Copied {both}")),
                ),
            ]
        }
        CopyTarget::Subject(_) => vec![(
            "Copy subject",
            MenuItem::CopyText(target.text(), target.notice()),
        )],
    }
}

/// A row of the right-click menu.
#[derive(Debug, PartialEq)]
pub(super) enum MenuItem {
    Copy,
    CopyLink(std::sync::Arc<str>),
    /// A person or the subject whole: the text, and the notice.
    CopyText(String, String),
    Reply,
}

impl Inbox {
    pub(super) fn menu_item(&mut self, item: &MenuItem, cx: &mut Context<Self>) {
        match item {
            MenuItem::Copy => {
                self.copy_reader_selection(cx);
            }
            MenuItem::CopyText(text, notice) => {
                self.reader_selection.close_menu();
                self.copy_text(text.clone(), notice.clone(), cx);
            }
            MenuItem::CopyLink(link) => {
                self.reader_selection.close_menu();
                cx.write_to_clipboard(ClipboardItem::new_string(link.to_string()));
                self.session.show_toast("Copied link", false);
                self.expire_action_notice(cx);
                cx.notify();
            }
            MenuItem::Reply => {
                self.reader_selection.close_menu();
                // Reply to the message the text is in, quoting just it. A
                // menu left from another thread has no selection here, and
                // does nothing.
                let Some(index) = self.reader_selection.group().and_then(|group| {
                    self.session
                        .messages
                        .iter()
                        .position(|message| message.id == group.as_ref())
                }) else {
                    cx.notify();
                    return;
                };
                self.focus_message(index);
                self.start_reply(fell_core::compose::ReplyKind::Reply, None, cx);
                cx.notify();
            }
        }
    }

    /// The selected text to quote in a reply to message `id`: only when
    /// the selection is in that message.
    pub(super) fn reply_excerpt(
        &self,
        id: &str,
    ) -> Option<(
        Vec<fell_core::compose::QuoteLine>,
        Vec<fell_core::compose::QuoteBlock>,
    )> {
        self.reader_selection
            .group()
            .filter(|group| group.as_ref() == id)
            .and_then(|_| self.reader_selection.reply_excerpt())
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

/// The one character a key typed, as the layout and Caps Lock give it, for
/// a find's target or an object's name.
fn typed_char(event: &KeyDownEvent) -> Option<char> {
    let modifiers = event.keystroke.modifiers;
    if modifiers.control || modifiers.platform {
        return None;
    }
    let typed = event.keystroke.key_char.as_deref()?;
    let mut chars = typed.chars();
    chars
        .next()
        .filter(|ch| chars.next().is_none() && !ch.is_control())
}

/// The count and prefix of an unfinished visual command in one pane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct VisualInput {
    pub count: usize,
    pub pending: VisualPending,
}

/// A prefix typed in visual mode, waiting for the key that completes it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum VisualPending {
    #[default]
    None,
    /// `g`: `gg`, `gj`, `gk`, `g0`, `g$`, `g_`, `ge`, `gE` and `gv`.
    G,
    /// `f`, `F`, `t` or `T`, waiting for its character.
    Find { forward: bool, till: bool },
    /// `i` or `a`, waiting for the object.
    Object { around: bool },
    /// `Ctrl-w`, waiting for a pane key.
    Window,
}

impl VisualPending {
    /// The prefix as the status bar shows it while it waits.
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::None => "",
            Self::G => "g",
            Self::Object { around: false } => "i",
            Self::Object { around: true } => "a",
            Self::Window => "^W",
            Self::Find {
                forward: true,
                till: false,
            } => "f",
            Self::Find {
                forward: false,
                till: false,
            } => "F",
            Self::Find {
                forward: true,
                till: true,
            } => "t",
            Self::Find {
                forward: false,
                till: true,
            } => "T",
        }
    }
}

/// How many keys typed during a visual start's wait are kept for it.
pub(super) const QUEUED_VISUAL_KEYS: usize = 32;

impl Inbox {
    /// `v`, `V` or `gv`: select text in the focused message from the
    /// keyboard.
    pub(super) fn start_reader_visual(&mut self, start: VisualStart, cx: &mut Context<Self>) {
        // Selecting text ends a range of conversations as soon as it is
        // asked for, while it may still wait for the reader: one visual mode
        // at a time, so `e` during the wait cannot act on a range left
        // armed. A start that then finds no text has lost the range too;
        // that is the safer trade.
        self.session.visual = false;
        self.reader_visual_input = VisualInput::default();
        self.pending_visual = None;
        self.visual_start_thread = self.session.cursor_id.clone();
        // From the list the reader is still opening: start once it shows
        // this thread's message.
        let message = self
            .session
            .messages
            .get(self.session.message_cursor)
            .filter(|_| self.open_thread.is_some() && self.open_thread == self.session.cursor_id);
        let Some(message) = message else {
            self.pending_visual = self.session.cursor_id.clone().map(|id| (id, start));
            cx.notify();
            return;
        };
        let viewport = self.conv_scroll.bounds();
        let started = self
            .reader_selection
            .start_visual_as(&message.id, viewport, start);
        // A line the viewport cuts into, or a message scrolled out of view:
        // glide the start into view.
        if started && let Some(line) = self.reader_selection.head_line() {
            self.reveal_reader_line(line);
        }
        if !started {
            let toast = self.visual_miss_toast(start);
            self.session.set_toast(toast);
            self.expire_action_notice(cx);
        }
        cx.notify();
    }

    /// The `v`, `V` or `gv` that waits for its message's text while the
    /// reader has the keys: the reader is still opening the thread, or has
    /// not drawn the message yet.
    pub(super) fn visual_start_waiting(&self) -> Option<VisualStart> {
        if self.session.agent_focused
            || self.session.pane != Pane::Conversation
            || self.session.overlay != Overlay::None
        {
            return None;
        }
        self.pending_visual
            .as_ref()
            .map(|(_, start)| *start)
            .or_else(|| self.reader_selection.visual_requested())
    }

    /// Forget a waiting start, at both of its stages, and the keys held
    /// for it.
    fn cancel_visual_start(&mut self) {
        self.pending_visual = None;
        self.reader_selection.cancel_visual_request();
        self.visual_start_thread = None;
        self.held_visual_keys.clear();
    }

    /// A key typed while a visual start waits: hold it for visual mode, as
    /// Vim reads keys typed after `v` (#576), so a fast `vj`, `vgg` or
    /// `viw` from the list selects once the text lands instead of acting on
    /// the list. At most [`QUEUED_VISUAL_KEYS`] are held; a held-down key
    /// stops repeating there. `Esc` and `Ctrl-[` cancel the start, and a
    /// pane move cancels it and moves. Keys held for a start that has
    /// landed are typed first, all at once, and the new key then acts as
    /// usual: nothing is held once visual mode is on. Returns whether the
    /// key was taken.
    pub(super) fn queue_visual_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.visual_start_waiting().is_none() {
            self.type_held_visual_keys(window, cx);
            // A held key may have asked for another start.
            if self.visual_start_waiting().is_none() {
                return false;
            }
        }
        let stroke = &event.keystroke;
        let modifiers = stroke.modifiers;
        let key = key_from(stroke);
        let escape = key == Some(KeyId::Escape)
            || (stroke.key == "[" && modifiers.control && !modifiers.alt && !modifiers.platform);
        // A pane move, `Alt-h` or Vim's `Ctrl-w h`, leaves the wait and
        // moves; the usual dispatch finishes the `Ctrl-w` chord.
        let window_prefix = key == Some(KeyId::Ctrl('w'))
            && keymap::match_seq(&self.session.keymap, &[KeyId::Ctrl('w')]) == SeqMatch::Prefix;
        if window_prefix || key.is_some_and(|key| self.session.pane_move_key(key)) {
            self.cancel_visual_start();
            return false;
        }
        if escape {
            self.cancel_visual_start();
        } else if self.held_visual_keys.len() < QUEUED_VISUAL_KEYS {
            self.held_visual_keys.push_back(event.clone());
        }
        cx.notify();
        true
    }

    /// Drop the keys still held for a visual start; the start itself
    /// still lands.
    pub(super) fn drop_held_visual_keys(&mut self) {
        self.held_visual_keys.clear();
    }

    /// Once the start has landed, type every held key in order, through
    /// the usual dispatch, before anything else happens: the next frame
    /// shows them all, and none is left to act after the keys went up. A
    /// start that missed drops them.
    fn type_held_visual_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.held_visual_keys.is_empty() || self.visual_start_waiting().is_some() {
            return;
        }
        let keys = std::mem::take(&mut self.held_visual_keys);
        if self.session.agent_focused || self.reader_selection.visual().is_none() {
            return;
        }
        for key in &keys {
            // A held key may ask for another start: the rest wait for it.
            if self.visual_start_waiting().is_some() {
                self.held_visual_keys.push_back(key.clone());
            } else {
                self.on_key_down(key, window, cx);
            }
        }
        cx.notify();
    }

    /// After a draw: start a `v` that waited for the reader to open, or
    /// leave visual mode once the conversation no longer has the keys.
    /// Keys held for a start that landed are typed right after this draw.
    pub(super) fn update_reader_visual(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.conv_drawn_y = f32::from(self.conv_scroll.offset().y);
        self.update_pending_visual(cx);
        if self.held_visual_keys.is_empty() || self.visual_start_waiting().is_some() {
            return;
        }
        if self.reader_selection.visual().is_none() {
            self.held_visual_keys.clear();
            return;
        }
        cx.defer_in(window, |inbox, window, cx| {
            inbox.type_held_visual_keys(window, cx)
        });
    }

    fn update_pending_visual(&mut self, cx: &mut Context<Self>) {
        // A `v` that waited for its text started on the last frame: glide
        // its line into view, as a motion does.
        if self.reader_selection.take_visual_reveal() && !self.session.agent_focused {
            if let Some(line) = self.reader_selection.head_line() {
                self.reveal_reader_line(line);
            }
            cx.notify();
        }
        let reader_has_keys = !self.session.agent_focused
            && self.session.pane == Pane::Conversation
            && self.session.overlay == Overlay::None;
        // Focus moving to another pane, or to a message's files, leaves
        // visual mode but keeps the selection, to copy or quote later.
        if (self.session.pane != Pane::Conversation || self.session.focused_attachment().is_some())
            && self.reader_selection.visual().is_some()
        {
            self.reader_selection.leave_visual();
            // One visual mode at a time, as Back leaves it.
            self.session.visual = false;
            cx.notify();
        }
        // A start waits only while the reader has the keys: a click on
        // the list, or another thread, drops it at both stages.
        if !reader_has_keys {
            self.cancel_visual_start();
            return;
        }
        // Another thread under the cursor drops a start at either stage:
        // waiting for the thread to open, or for its message to be drawn.
        if self.visual_start_waiting().is_some()
            && self.visual_start_thread != self.session.cursor_id
        {
            self.cancel_visual_start();
            return;
        }
        let Some((thread, start)) = self.pending_visual.clone() else {
            return;
        };
        let ready = self.open_thread.as_ref() == Some(&thread)
            && self.search_conversation_live()
            && self
                .session
                .messages
                .get(self.session.message_cursor)
                .is_some_and(|message| self.body_settled(message));
        if ready {
            self.start_reader_visual(start, cx);
        }
    }

    /// Why a start found nothing to select: a message in the web view
    /// selects in the native view (`w`); otherwise it has no text, or `gv`
    /// has no earlier selection.
    fn visual_miss_toast(&self, start: VisualStart) -> crate::model::Toast {
        if start == VisualStart::Reselect {
            return crate::model::Toast::plain("No earlier selection in this conversation", false);
        }
        // A selection is there but runs into web view text, which visual
        // mode can't walk: it stays, and the notice says why.
        if self.reader_selection.is_active() {
            return crate::model::Toast::plain(
                "Visual mode can't extend a selection in Web view text",
                false,
            );
        }
        let web = self
            .session
            .messages
            .get(self.session.message_cursor)
            .is_some_and(|message| self.web_mail.prefers_message_web(message));
        if web {
            // The first key is enough to say how.
            let keys = crate::keymap::binding_text(
                &self.session.keymap,
                crate::keymap::Action::ToggleWebView,
            );
            let key = keys.split(" · ").next().unwrap_or(&keys).to_owned();
            crate::model::Toast::with_hint("Visual mode needs the native view", key, " to switch")
        } else {
            crate::model::Toast::plain("No text to select in this message", false)
        }
    }

    /// Say so when a start found nothing to select once its message was
    /// drawn.
    pub(super) fn report_visual_miss(&mut self, cx: &mut Context<Self>) {
        if let Some(start) = self.reader_selection.take_visual_missed() {
            let toast = self.visual_miss_toast(start);
            self.session.set_toast(toast);
            self.expire_action_notice(cx);
            cx.notify();
        }
    }

    /// Keys while visual mode is on, in Vim's grammar: an optional count,
    /// then a motion (some after a `g`), `o`, `v` and `V`, `gv`, `y` or `Y`
    /// to copy, and `Esc` or `Ctrl-[` to leave. Reply keys, the leader, the
    /// palette and paging keep working; anything else is held so a stray
    /// key cannot act on the conversation.
    pub(super) fn reader_visual_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let selection = self.visual_key_selection().clone();
        // A prefix waits for one more key; any key completes or drops it.
        let pending = std::mem::take(&mut self.visual_input_mut().pending);
        let stroke = &event.keystroke;
        let modifiers = stroke.modifiers;
        let key = if stroke.key == "[" && modifiers.control && !modifiers.alt && !modifiers.platform
        {
            Some(KeyId::Escape)
        } else {
            key_from(stroke)
        };
        let Some(key) = key else {
            // A dead key composing the character a find or an object
            // waits for: keep waiting.
            if matches!(
                pending,
                VisualPending::Find { .. } | VisualPending::Object { .. }
            ) && event.keystroke.key_char.is_none()
            {
                self.visual_input_mut().pending = pending;
                return true;
            }
            self.visual_input_mut().count = 0;
            cx.notify();
            return true;
        };
        // A find takes the next character as typed, before the leader or
        // any binding: `f` then Space finds a space. `Esc` drops it.
        if let VisualPending::Find { forward, till } = pending {
            let count = std::mem::take(&mut self.visual_input_mut().count).max(1);
            let target = typed_char(event).or(match key {
                KeyId::Char(target) => Some(target),
                KeyId::Space => Some(' '),
                _ => None,
            });
            match target {
                Some(target) => {
                    let find = SelectionFind {
                        target,
                        forward,
                        till,
                    };
                    self.visual_motion(Move::Find(find), count, window);
                }
                // A page key drops the find and still pages.
                None if matches!(key, KeyId::Ctrl(_)) => {}
                None => {
                    cx.notify();
                    return true;
                }
            }
            if target.is_some() {
                cx.notify();
                return true;
            }
        }
        // `Ctrl-w` and a pane key move focus as they do outside visual
        // mode, which then ends with the selection kept. `Esc` drops the
        // prefix; any other key drops it and acts as usual.
        if pending == VisualPending::Window {
            if let SeqMatch::Action(action) =
                keymap::match_seq(&self.session.keymap, &[KeyId::Ctrl('w'), key])
            {
                // The mouse has the selection until it lets go.
                if selection.pressed() {
                    cx.notify();
                    return true;
                }
                let before = self.before_step();
                let step = self.session.perform(action, self.page_rows());
                self.apply_step(step, before, cx);
                cx.notify();
                return true;
            }
            if key == KeyId::Escape {
                cx.notify();
                return true;
            }
        }
        // `i` or `a` then the object: `iw`, `a(`, `i"` and the rest.
        if let VisualPending::Object { around } = pending {
            // The leader takes its key first, even one that names an object.
            let object = typed_char(event)
                .or(match key {
                    KeyId::Char(ch) => Some(ch),
                    _ => None,
                })
                .and_then(SelectionObject::from_key)
                .filter(|_| key != self.session.keymap.leader);
            if let Some(object) = object {
                let count = std::mem::take(&mut self.visual_input_mut().count).max(1);
                if let Some(line) = selection.visual_object(object, around, count) {
                    self.reveal_reader_line(line);
                }
                cx.notify();
                return true;
            }
            // The leader, the palette and Ctrl keys (paging) drop the prefix
            // and act as usual; any other key just drops it.
            let passes = key == self.session.keymap.leader
                || matches!(key, KeyId::Char(':') | KeyId::CtrlShiftP | KeyId::Ctrl(_));
            if !passes {
                self.visual_input_mut().count = 0;
                cx.notify();
                return true;
            }
        }
        // The leader opens which-key as usual, whatever key it is.
        if key == self.session.keymap.leader {
            self.visual_input_mut().count = 0;
            return false;
        }
        let typed_count = self.visual_input_mut().count;
        let counted = (typed_count > 0).then_some(typed_count);
        let count = typed_count.max(1);
        if pending == VisualPending::G {
            self.visual_input_mut().count = 0;
            let motion = match key {
                KeyId::Char('g') => {
                    match counted {
                        Some(line) => self.visual_motion(Move::ToLine, line, window),
                        None => self.visual_to_message_start(window),
                    }
                    None
                }
                KeyId::Char('j') | KeyId::Down => Some(Move::ScreenDown),
                KeyId::Char('k') | KeyId::Up => Some(Move::ScreenUp),
                KeyId::Char('0') | KeyId::Home => Some(Move::ScreenLineStart),
                KeyId::Char('$') | KeyId::End => Some(Move::ScreenLineEnd),
                KeyId::Char('_') => Some(Move::LastNonBlank),
                KeyId::Char('e') => Some(Move::WordEndBack),
                KeyId::Char('E') => Some(Move::BigEndBack),
                KeyId::Char('v') => {
                    self.reselect_in_visual(cx);
                    None
                }
                KeyId::Escape => {
                    selection.end_visual();
                    None
                }
                // Another `g` sequence does nothing, as in Vim.
                _ => None,
            };
            if let Some(motion) = motion {
                self.visual_motion(motion, count, window);
            }
            cx.notify();
            return true;
        }
        let prefix = match key {
            // The count waits with it, for `5gg`, `3gj` and `2fe`.
            KeyId::Char('g') => Some(VisualPending::G),
            KeyId::Char(object @ ('i' | 'a')) => Some(VisualPending::Object {
                around: object == 'a',
            }),
            KeyId::Char(find @ ('f' | 'F' | 't' | 'T')) => Some(VisualPending::Find {
                forward: find.is_ascii_lowercase(),
                till: find.eq_ignore_ascii_case(&'t'),
            }),
            // Visual mode holds `Ctrl-w` itself, since `h`, `j`, `k`, `l`
            // and `w` after it would otherwise move the head.
            KeyId::Ctrl('w')
                if keymap::match_seq(&self.session.keymap, &[key]) == SeqMatch::Prefix =>
            {
                Some(VisualPending::Window)
            }
            _ => None,
        };
        // The mouse has the selection until it lets go: no prefix waits,
        // and `Ctrl-w` starts no chord the next key would finish.
        if let Some(prefix) = prefix {
            if !selection.pressed() {
                // A count before `Ctrl-w` picks no pane here: it goes.
                if prefix == VisualPending::Window {
                    self.visual_input_mut().count = 0;
                }
                self.visual_input_mut().pending = prefix;
                cx.notify();
                return true;
            }
            if prefix == VisualPending::Window {
                return true;
            }
        }
        // `H`, `M` and `L`: a line on screen, already in view.
        if let KeyId::Char(place @ ('H' | 'M' | 'L')) = key {
            self.visual_input_mut().count = 0;
            let place = match place {
                'H' => SelectionOnScreen::Top,
                'M' => SelectionOnScreen::Middle,
                _ => SelectionOnScreen::Bottom,
            };
            let viewport = self.visual_viewport();
            selection.visual_on_screen(place, count, viewport);
            cx.notify();
            return true;
        }
        // Half a page, as the reader pages: the head moves that far on
        // screen and the reader scrolls with it, so the head keeps its row.
        if let KeyId::Ctrl(half @ ('d' | 'u')) = key {
            self.visual_input_mut().count = 0;
            let pages = count.min(MAX_VISUAL_PAGES) as f32;
            let viewport = self.visual_viewport();
            let half_page = viewport.size.height / 2. * pages;
            let distance = if half == 'd' { half_page } else { -half_page };
            let from_object = selection.head_is_object();
            if let Some((before, after)) = selection.visual_page(distance, viewport, window) {
                let moved = if selection.head_is_object() {
                    distance
                } else if from_object {
                    after.top() - viewport.top().clamp(before.top(), before.bottom())
                } else {
                    after.top() - before.top()
                };
                self.scroll_reader_with_head(moved, after);
            }
            cx.notify();
            return true;
        }
        // A page less two lines, as Vim scrolls it. A head that scrolls out
        // of view goes to the first line shown whole (`Ctrl-f`) or the last
        // (`Ctrl-b`), on its first character that is not blank, as Vim's
        // default `startofline` puts it.
        if let KeyId::Ctrl(page @ ('f' | 'b')) = key {
            self.visual_input_mut().count = 0;
            let pages = count.min(MAX_VISUAL_PAGES);
            if self.using_agent_visual() {
                let Some(head) = selection.head_line() else {
                    return true;
                };
                let height = self.agent_viewport().size.height;
                let page_height = (height - 2. * head.size.height).max(height / 2.);
                let distance = if page == 'f' {
                    page_height
                } else {
                    -page_height
                } * pages as f32;
                if let Some((_, line)) =
                    selection.visual_page(distance, self.agent_viewport(), window)
                {
                    self.reveal_agent_line(line, distance);
                }
            } else {
                self.page_visual(page == 'f', pages);
            }
            cx.notify();
            return true;
        }
        let motion = match key {
            KeyId::Char(digit @ '1'..='9') => {
                self.visual_input_mut().count = typed_count
                    .saturating_mul(10)
                    .saturating_add(digit.to_digit(10).unwrap_or(0) as usize);
                cx.notify();
                return true;
            }
            KeyId::Char('0') if typed_count > 0 => {
                self.visual_input_mut().count = typed_count.saturating_mul(10);
                cx.notify();
                return true;
            }
            KeyId::Char('h') | KeyId::Left => Some(Move::Left),
            KeyId::Char('l') | KeyId::Right => Some(Move::Right),
            KeyId::Char('w') => Some(Move::WordNext),
            KeyId::Char('b') => Some(Move::WordBack),
            KeyId::Char('e') => Some(Move::WordEnd),
            KeyId::Char('W') => Some(Move::BigNext),
            KeyId::Char('B') => Some(Move::BigBack),
            KeyId::Char('E') => Some(Move::BigEnd),
            KeyId::Char(')') => Some(Move::SentenceNext),
            KeyId::Char('(') => Some(Move::SentenceBack),
            KeyId::Char(';') => Some(Move::RepeatFind { reverse: false }),
            KeyId::Char(',') => Some(Move::RepeatFind { reverse: true }),
            KeyId::Char('%') if counted.is_some() => Some(Move::Percent),
            KeyId::Char('%') => Some(Move::MatchBracket),
            KeyId::Char('j') | KeyId::Down => Some(Move::Down),
            KeyId::Char('k') | KeyId::Up => Some(Move::Up),
            KeyId::Char('0') | KeyId::Home => Some(Move::LineStart),
            KeyId::Char('^') => Some(Move::FirstNonBlank),
            KeyId::Char('$') | KeyId::End => Some(Move::LineEnd),
            KeyId::Char('}') => Some(Move::ParagraphNext),
            KeyId::Char('{') => Some(Move::ParagraphBack),
            KeyId::Char('o') => Some(Move::SwapEnds),
            KeyId::Char('O') => Some(Move::SwapCorners),
            KeyId::Char('G') if counted.is_some() => Some(Move::ToLine),
            KeyId::Char('G') => Some(Move::MessageEnd),
            _ => None,
        };
        self.visual_input_mut().count = 0;
        if let Some(motion) = motion {
            self.visual_motion(motion, count, window);
            cx.notify();
            return true;
        }
        match key {
            // The mouse has the selection until it lets go.
            KeyId::Char('y' | 'Y') if selection.pressed() => {}
            // In a block, `Y` copies the block too, as Vim 9.1's does.
            KeyId::Char('y') | KeyId::Char('Y')
                if key == KeyId::Char('y') || selection.visual() == Some(VisualKind::Block) =>
            {
                selection.refresh_block(window);
                self.copy_selection(&selection, cx);
                selection.end_visual_yanked();
            }
            // `Y` copies the selection's whole lines, as Vim's does.
            KeyId::Char('Y') => {
                let before = selection.visual_snapshot();
                selection.set_visual_kind(VisualKind::Line);
                self.copy_selection(&selection, cx);
                selection.end_visual_yanked();
                // `gv` brings back the selection as it was, as in Vim.
                if let Some(before) = before {
                    selection.set_last_visual(before);
                }
            }
            KeyId::Escape => selection.end_visual(),
            KeyId::Char('v') => match selection.visual() {
                Some(VisualKind::Char) => selection.end_visual(),
                _ => selection.set_visual_kind(VisualKind::Char),
            },
            KeyId::Char('V') => match selection.visual() {
                Some(VisualKind::Line) => selection.end_visual(),
                _ => selection.set_visual_kind(VisualKind::Line),
            },
            KeyId::Ctrl('v') => match selection.visual() {
                Some(VisualKind::Block) => selection.end_visual(),
                _ => selection.set_visual_kind(VisualKind::Block),
            },
            // Replies, the palette, the leader and paging act as usual.
            KeyId::Char('r' | 'R' | ':')
            | KeyId::Ctrl(_)
            | KeyId::Alt(_)
            | KeyId::CtrlShiftP
            | KeyId::Space
            | KeyId::Leader => return false,
            _ => {}
        }
        cx.notify();
        true
    }

    /// `Ctrl-f` and `Ctrl-b`: scroll `pages` pages less two lines, and keep
    /// the head in view.
    fn page_visual(&mut self, forward: bool, pages: usize) {
        // The mouse has the selection until it lets go.
        if self.reader_selection.pressed() {
            return;
        }
        let view = self.conv_scroll.bounds();
        let Some(head) = self.reader_selection.head_line() else {
            return;
        };
        let Some((first_top, last_top)) = self.reader_selection.message_extent(view.size.height)
        else {
            return;
        };
        let object = self.reader_selection.head_is_object();
        let row_height = if object {
            head.size.height.min(px(24.))
        } else {
            head.size.height
        };
        let step = (view.size.height - row_height * 2.).max(view.size.height / 2.);
        // The offset goes on from where a glide is headed; positions are as
        // the last frame drew them, partway along it.
        // A glide under way is drawn partway: page on from where it goes,
        // and glide on from where it is drawn.
        let seen = f32::from(self.conv_scroll.offset().y);
        let offset = self
            .motion
            .conv_glide
            .as_ref()
            .map_or(seen, |glide| glide.to);
        // Lines are where the last frame drew them, at this offset, even
        // when held keys page twice before another frame.
        let drawn = self.conv_drawn_y;
        let max = f32::from(self.conv_scroll.max_offset().height);
        let distance = f32::from(step) * pages as f32;
        // No further than the message's last line at the top, as Vim pages
        // past the end of a file, or its first line at the top, as Vim
        // stops at line 1.
        let target = if forward {
            let limit = (drawn - f32::from(last_top - view.top())).min(offset);
            (offset - distance).max(limit)
        } else {
            let limit = (drawn - f32::from(first_top - view.top())).max(offset);
            (offset + distance).min(limit)
        }
        .clamp(-max, 0.);
        // Where the viewport will be, in the last frame's coordinates.
        let mut shown = gpui::Bounds {
            origin: gpui::point(view.left(), view.top() + px(drawn - target)),
            size: view.size,
        };
        // At the scroll limit, let the head leave the image for any text
        // now visible beyond it in the paging direction.
        if object && target == offset {
            if forward {
                let top = shown.top().max(head.bottom());
                shown.size.height = (shown.bottom() - top).max(px(0.));
                shown.origin.y = top;
            } else {
                shown.size.height = (shown.size.height.min(head.top() - shown.top())).max(px(0.));
            }
        }
        let head_visible = if object {
            crate::render::ReaderSelection::image_on_screen(head, shown)
        } else {
            head.top() >= shown.top() && head.bottom() <= shown.bottom()
        };
        if !head_visible {
            let place = if forward {
                SelectionOnScreen::Top
            } else {
                SelectionOnScreen::Bottom
            };
            // No line of the message on the new page. When an image or
            // another block without text in the head's message fills it,
            // page anyway and keep the head, as Vim pages past a line taller
            // than the window (#594): a later page that shows text takes the
            // head there. When the page cannot move, or lies outside the
            // message (it was scrolled away), bring the head back instead.
            let in_message = shown.top() <= last_top && shown.bottom() > first_top;
            if self
                .reader_selection
                .visual_on_screen(place, 1, shown)
                .is_none()
                && (target == offset || !in_message)
            {
                self.reveal_reader_line(head);
                return;
            }
        }
        if target != offset {
            self.release_landing();
            self.glide_conversation(seen, target);
        }
    }

    /// Move the visual head and glide its line into view.
    fn visual_motion(&mut self, motion: Move, count: usize, window: &mut Window) {
        if let Some(line) = self
            .visual_key_selection()
            .visual_move(motion, count, window)
        {
            self.reveal_reader_line(line);
        }
    }

    /// `gg`: the message's first character, with the card's top in view
    /// too when both fit.
    fn visual_to_message_start(&mut self, window: &mut Window) {
        let Some(line) = self
            .visual_key_selection()
            .visual_move(Move::MessageStart, 1, window)
        else {
            return;
        };
        let card_top = self.reader_selection.group().and_then(|group| {
            let index = self
                .session
                .messages
                .iter()
                .position(|message| message.id == group.as_ref())?;
            self.conv_scroll
                .bounds_for_item(index + self.conv_message_start)
                .map(|card| card.top() + super::clamped_offset(&self.conv_scroll))
        });
        self.reveal_reader_line_with_top(line, card_top);
    }

    /// `gv` in visual mode: swap with the selection visual mode last left.
    fn reselect_in_visual(&mut self, cx: &mut Context<Self>) {
        // The mouse has the selection until it lets go.
        let selection = self.visual_key_selection().clone();
        if selection.pressed() {
            return;
        }
        let Some(group) = selection.group() else {
            return;
        };
        if self.using_agent_visual() && selection.last_visual_group() != Some(group.clone()) {
            return;
        }
        let viewport = self.visual_viewport();
        if !selection.start_visual_as(group.as_ref(), viewport, VisualStart::Reselect) {
            let toast = self.visual_miss_toast(VisualStart::Reselect);
            self.session.set_toast(toast);
            self.expire_action_notice(cx);
            return;
        }
        if let Some(line) = selection.head_line() {
            self.reveal_reader_line(line);
        }
    }

    fn using_agent_visual(&self) -> bool {
        self.session.agent_focused && self.agent.selection.visual().is_some()
    }

    fn visual_input_mut(&mut self) -> &mut VisualInput {
        if self.using_agent_visual() {
            &mut self.agent.visual_input
        } else {
            &mut self.reader_visual_input
        }
    }

    /// Show unfinished input only while its pane is in visual mode or a
    /// visual start is waiting for its text.
    pub(super) fn focused_visual_status(&self) -> (Option<&'static str>, VisualInput) {
        let (selection, waiting, input) = if self.session.agent_focused {
            (
                &self.agent.selection,
                self.agent.selection.visual_requested(),
                self.agent.visual_input,
            )
        } else {
            (
                &self.reader_selection,
                self.visual_start_waiting(),
                self.reader_visual_input,
            )
        };
        let kind = selection.visual().or_else(|| {
            waiting.map(|start| match start {
                VisualStart::Char => VisualKind::Char,
                VisualStart::Line => VisualKind::Line,
                VisualStart::Block => VisualKind::Block,
                VisualStart::Reselect => selection
                    .last_visual_kind()
                    .filter(|_| {
                        self.session.agent_focused
                            || (self.open_thread.is_some()
                                && self.open_thread == self.session.cursor_id)
                    })
                    .unwrap_or(VisualKind::Char),
            })
        });
        match kind {
            Some(kind) => (Some(kind.label()), input),
            None => (None, VisualInput::default()),
        }
    }

    fn visual_key_selection(&self) -> &crate::render::ReaderSelection {
        if self.using_agent_visual() {
            &self.agent.selection
        } else {
            &self.reader_selection
        }
    }

    fn visual_viewport(&self) -> gpui::Bounds<gpui::Pixels> {
        if self.using_agent_visual() {
            self.agent_viewport()
        } else {
            self.conv_scroll.bounds()
        }
    }

    /// Scroll the conversation by `moved`, as far as the head moved, then
    /// enough more to keep its line, `line` before the scroll, in view.
    fn scroll_reader_with_head(&mut self, moved: gpui::Pixels, line: gpui::Bounds<gpui::Pixels>) {
        if self.using_agent_visual() {
            self.reveal_agent_line(line, moved);
            return;
        }
        // The keys move the reader now: a held message landing lets go, as
        // it does when the reader pages.
        if self.reader_selection.head_is_pinned() {
            return;
        }
        self.release_landing();
        let view = self.conv_scroll.bounds();
        let margin = px(REVEAL_MARGIN_PX).min(view.size.height / 4.);
        let offset = f32::from(self.conv_scroll.offset().y);
        let max = f32::from(self.conv_scroll.max_offset().height);
        let mut target = (offset - f32::from(moved)).clamp(-max, 0.);
        let shift = target - offset;
        let (top, bottom) = (
            f32::from(line.top()) + shift,
            f32::from(line.bottom()) + shift,
        );
        let (low, high) = (
            f32::from(view.top() + margin),
            f32::from(view.bottom() - margin),
        );
        if self.reader_selection.head_is_object() && bottom - top > high - low {
            if bottom <= low {
                target += low - bottom;
            } else if top >= high {
                target -= top - high;
            }
        } else if bottom > high {
            target -= bottom - high;
        } else if top < low {
            target += low - top;
        }
        let target = target.clamp(-max, 0.);
        if target != offset {
            self.glide_conversation(offset, target);
        }
    }

    /// Glide the conversation so the visual head's line stays in view.
    fn reveal_reader_line(&mut self, line: gpui::Bounds<gpui::Pixels>) {
        self.reveal_reader_line_with_top(line, None);
    }

    fn reveal_reader_line_with_top(
        &mut self,
        line: gpui::Bounds<gpui::Pixels>,
        card_top: Option<gpui::Pixels>,
    ) {
        if self.using_agent_visual() {
            self.reveal_agent_line(line, px(0.));
            return;
        }
        let pinned = self.reader_selection.head_is_pinned();
        if pinned && card_top.is_none() {
            return;
        }
        self.release_landing();
        let view = self.conv_scroll.bounds();
        let margin = px(REVEAL_MARGIN_PX).min(view.size.height / 4.);
        let mut delta = if self.reader_selection.head_is_object()
            && line.size.height > view.size.height - margin * 2.
        {
            if crate::render::ReaderSelection::image_on_screen(line, view) {
                px(0.)
            } else if line.top() >= view.top() {
                line.top() - view.top() - margin
            } else {
                line.bottom() - view.bottom() + margin
            }
        } else if line.bottom() > view.bottom() - margin {
            line.bottom() - (view.bottom() - margin)
        } else if line.top() < view.top() + margin {
            line.top() - (view.top() + margin)
        } else {
            px(0.)
        };
        if let Some(top) = card_top {
            if pinned {
                delta = if top < view.top() || top >= view.bottom() {
                    top - view.top()
                } else {
                    px(0.)
                };
            } else if line.bottom() - top <= view.size.height {
                delta = delta.clamp(line.bottom() - view.bottom(), top - view.top());
            }
        }
        let offset = f32::from(self.conv_scroll.offset().y);
        let max = f32::from(self.conv_scroll.max_offset().height);
        let target = (offset - f32::from(delta)).clamp(-max, 0.);
        if target != offset {
            self.glide_conversation(offset, target);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CopyTarget, MenuItem, copy_rows};

    #[test]
    fn nothing_safe_to_copy_offers_no_rows() {
        assert!(copy_rows(&CopyTarget::person(Some("Ada"), "\u{202e}")).is_empty());
        assert!(copy_rows(&CopyTarget::subject("\u{202e} \u{2066}")).is_empty());
        assert!(CopyTarget::person(None, "\u{202e}").is_empty());
    }

    #[test]
    fn a_person_offers_their_address_with_and_without_their_name() {
        let rows = copy_rows(&CopyTarget::person(Some("Lovelace, Ada"), "ada@x.test"));
        assert_eq!(
            rows,
            [
                (
                    "Copy address",
                    MenuItem::CopyText("ada@x.test".into(), "Copied ada@x.test".into())
                ),
                (
                    "Copy name and address",
                    MenuItem::CopyText(
                        "\"Lovelace, Ada\" <ada@x.test>".into(),
                        "Copied \"Lovelace, Ada\" <ada@x.test>".into()
                    )
                ),
            ]
        );
        let nameless = copy_rows(&CopyTarget::person(None, "bo@x.test"));
        assert_eq!(
            nameless[1].1,
            MenuItem::CopyText("bo@x.test".into(), "Copied bo@x.test".into())
        );
        assert_eq!(
            copy_rows(&CopyTarget::subject("Tide\n report")),
            [(
                "Copy subject",
                MenuItem::CopyText("Tide report".into(), "Copied subject".into())
            )]
        );
    }
}
