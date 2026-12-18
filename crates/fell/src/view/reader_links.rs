use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::{Rc, Weak},
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    App, Context, ElementId, FocusHandle, Font, FontWeight, Pixels, SharedString, TextStyle, Window,
};

use super::{Inbox, Overlay, Pane, Rich, clip_line, line_px_with_style};
use crate::motion::{self, Motion, Transition};

pub(crate) const OPEN_FAILED: &str = "Couldn't open link";

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct LinkPreview {
    pub destination: SharedString,
    pub scheme: &'static str,
    pub tail: SharedString,
    pub mismatch: bool,
}

struct PreviewText {
    preview: LinkPreview,
    font: Font,
    size: Pixels,
    room: f32,
    text: Option<SharedString>,
}

thread_local! {
    // The status bar redraws every frame of the preview's fade.
    static PREVIEW_TEXT: RefCell<Option<PreviewText>> = const { RefCell::new(None) };
}

impl LinkPreview {
    pub(super) fn fitted_text(
        &self,
        room: f32,
        window: &Window,
        style: &TextStyle,
    ) -> Option<SharedString> {
        let font = style.font();
        let size = style.font_size.to_pixels(window.rem_size());
        PREVIEW_TEXT.with_borrow_mut(|cached| {
            if let Some(cached) = cached.as_ref()
                && cached.preview == *self
                && cached.font == font
                && cached.size == size
                && cached.room == room
            {
                return cached.text.clone();
            }
            let text = self
                .fit(
                    room,
                    |text| line_px_with_style(window, style, text, FontWeight::NORMAL).ceil(),
                    |text| clip_line(window, style, text, room, FontWeight::NORMAL),
                )
                .map(SharedString::from);
            *cached = Some(PreviewText {
                preview: self.clone(),
                font,
                size,
                room,
                text: text.clone(),
            });
            text
        })
    }

    /// Keep the authority whole before spending space on the path. A long
    /// common directory gives way to the last segment so links on the same
    /// host stay distinguishable.
    fn fit(
        &self,
        room: f32,
        measure: impl Fn(&str) -> f32,
        clip: impl Fn(&str) -> String,
    ) -> Option<String> {
        const MISMATCH: &str = "Link mismatch";
        let warning = if self.mismatch {
            "Link mismatch · "
        } else {
            ""
        };
        let fits = |text: &str| measure(text) <= room;
        let full = format!("{warning}{}{}{}", self.scheme, self.destination, self.tail);
        if fits(&full) {
            return Some(full);
        }

        // Keep the explicit scheme when the web destination is insecure.
        let scheme = if self.scheme == "http://" {
            self.scheme
        } else {
            ""
        };
        let head = format!("{warning}{scheme}{}", self.destination);
        let compact = format!("{head}{}", self.tail);
        if fits(&compact) {
            return Some(compact);
        }
        if !fits(&head) {
            let destination = if self.scheme == "mailto:" {
                let clipped = clip(&head);
                (!clipped.is_empty()
                    && clipped.starts_with(warning)
                    && clipped != "…"
                    && fits(&clipped))
                .then_some(clipped)
            } else {
                // A prefix alone can hide the domain that owns the link.
                let host = self
                    .destination
                    .rsplit_once(':')
                    .filter(|(_, port)| port.bytes().all(|byte| byte.is_ascii_digit()))
                    .map_or(self.destination.as_str(), |(host, _)| host);
                let domain = crate::compose_ui::registrable_domain(host);
                let first_domain_label = host.len() - domain.len();
                host.match_indices('.')
                    .map(|(dot, _)| dot + 1)
                    .take_while(|&start| start <= first_domain_label)
                    .map(|start| format!("{warning}{scheme}…{}", &self.destination[start..]))
                    .find(|candidate| fits(candidate))
            };
            return destination
                .or_else(|| (self.mismatch && fits(MISMATCH)).then(|| MISMATCH.into()));
        }

        let path = self.tail.split(['?', '#']).next().unwrap_or_default();
        if !path.is_empty() && path.len() < self.tail.len() {
            let without_query = format!("{head}{path}…");
            if fits(&without_query) {
                return Some(without_query);
            }
        }
        let stem = path.trim_end_matches('/');
        if let Some((parent, leaf)) = stem.rsplit_once('/')
            && !parent.is_empty()
        {
            let abbreviated = format!("{head}/…/{leaf}{}", &self.tail[stem.len()..]);
            if fits(&abbreviated) {
                return Some(abbreviated);
            }
            let clipped = clip(&abbreviated);
            let prefix = format!("{head}/…/");
            if clipped.strip_prefix(&prefix).is_some_and(|tail| {
                tail.chars()
                    .next()
                    .is_some_and(|first| leaf.starts_with(first))
            }) && fits(&clipped)
            {
                return Some(clipped);
            }
        }
        let clipped = clip(&compact);
        Some(if clipped.starts_with(&head) && fits(&clipped) {
            clipped
        } else {
            head
        })
    }
}

pub(crate) struct Placement {
    pub line: Cell<(f32, f32)>,
    pub visible: Cell<bool>,
    pub group: Option<gpui::SharedString>,
    pub target: Option<Arc<str>>,
    pub preview: Option<LinkPreview>,
    pub wide: RefCell<Option<WidePlacement>>,
}

pub(crate) struct WidePlacement {
    pub message: Arc<str>,
    pub span: (f32, f32),
}

#[derive(Default)]
pub(super) struct ReaderLinks {
    placements: RefCell<HashMap<ElementId, Weak<Placement>>>,
    hovered: Option<FocusHandle>,
    pub(super) pending: Option<(String, bool)>,
    pub(super) command_target: Option<Arc<str>>,
    current: Option<LinkPreview>,
    outgoing: Option<(LinkPreview, f32, Transition)>,
    incoming: Option<Transition>,
    slot_fade: Option<(f32, Transition)>,
}

#[derive(Default)]
pub(super) struct PreviewFrame {
    pub(super) visible: Option<(LinkPreview, f32)>,
    pub(super) link_visibility: f32,
}

impl ReaderLinks {
    fn placement(&self, handle: &FocusHandle) -> Option<Rc<Placement>> {
        self.placements.borrow().get(&handle.into())?.upgrade()
    }

    pub(super) fn clear_hover(&mut self) {
        self.hovered = None;
    }

    fn preview_at(&self, now: Instant) -> Option<(LinkPreview, f32)> {
        if let Some((preview, opacity, fade)) = &self.outgoing
            && fade.running(now)
        {
            return Some((preview.clone(), opacity * fade.remaining(now)));
        }
        self.current
            .clone()
            .map(|preview| (preview, motion::progress(self.incoming.as_ref(), now)))
    }

    fn link_visibility(&self, now: Instant) -> f32 {
        let visible = self.current.is_some();
        self.slot_fade
            .as_ref()
            .map_or(if visible { 1.0 } else { 0.0 }, |(from, fade)| {
                if visible {
                    motion::lerp(*from, 1.0, fade.progress(now))
                } else {
                    *from * fade.remaining(now)
                }
            })
    }

    fn animate_preview(
        &mut self,
        next: Option<LinkPreview>,
        motion: Motion,
        now: Instant,
    ) -> (Option<(LinkPreview, f32)>, bool) {
        const SWAP_OUT: Duration = Duration::from_millis(60);
        const SWAP_IN: Duration = Duration::from_millis(100);
        if next != self.current {
            // Only entering or leaving link inspection hands the narrow
            // status cell to sync. Destination swaps keep that cell.
            if next.is_some() != self.current.is_some() {
                let from = self.link_visibility(now);
                self.slot_fade = motion.start(motion::FADE, now).map(|fade| (from, fade));
            }
            let visible = self.preview_at(now).filter(|(_, alpha)| *alpha > 0.0);
            let replacing = next.is_some() && visible.is_some();
            let outgoing = if replacing { SWAP_OUT } else { motion::FADE };
            self.outgoing = visible
                .and_then(|(preview, alpha)| Some((preview, alpha, motion.start(outgoing, now)?)));
            self.incoming = next.as_ref().and_then(|_| {
                if replacing {
                    motion.start(SWAP_IN, now + SWAP_OUT)
                } else {
                    motion.start(motion::FADE, now)
                }
            });
            self.current = next;
        }
        if self.incoming.is_some_and(|fade| !fade.running(now)) {
            self.incoming = None;
        }
        self.outgoing = self
            .outgoing
            .take()
            .filter(|(_, _, fade)| fade.running(now));
        self.slot_fade = self.slot_fade.filter(|(_, fade)| fade.running(now));
        (
            self.preview_at(now),
            self.outgoing.is_some() || self.incoming.is_some() || self.slot_fade.is_some(),
        )
    }

    pub(super) fn frame(
        &mut self,
        root: &FocusHandle,
        show: bool,
        motion: Motion,
        now: Instant,
        window: &Window,
        cx: &App,
    ) -> (PreviewFrame, bool) {
        self.placements
            .borrow_mut()
            .retain(|_, place| place.strong_count() > 0);
        let hovered = self.hovered.as_ref().filter(|h| {
            root.contains(h, window) && self.placement(h).is_some_and(|place| place.visible.get())
        });
        let next = if show {
            hovered
                .cloned()
                .or_else(|| window.focused(cx))
                .filter(|handle| root.contains(handle, window))
                .and_then(|handle| self.placement(&handle)?.preview.clone())
        } else {
            None
        };
        let (visible, animating) = self.animate_preview(next, motion, now);
        (
            PreviewFrame {
                visible,
                link_visibility: self.link_visibility(now),
            },
            animating,
        )
    }
}

pub(crate) fn register(window: &Window, cx: &App, handle: &FocusHandle, place: &Rc<Placement>) {
    if let Some(inbox) = super::accounts::active_inbox(window, cx) {
        inbox
            .read(cx)
            .reader_links
            .placements
            .borrow_mut()
            .insert(handle.into(), Rc::downgrade(place));
    }
}

pub(crate) fn reader_focus(window: &Window, cx: &App) -> Option<FocusHandle> {
    super::accounts::active_inbox(window, cx).map(|inbox| inbox.read(cx).focus.clone())
}

pub(crate) fn hover(window: &mut Window, cx: &mut App, handle: &FocusHandle, hovered: bool) {
    if let Some(inbox) = super::accounts::active_inbox(window, cx) {
        inbox.update(cx, |inbox, cx| {
            if hovered && inbox.reader_links.hovered.as_ref() != Some(handle) {
                inbox.reader_links.hovered = Some(handle.clone());
                cx.notify();
            } else if !hovered && inbox.reader_links.hovered.as_ref() == Some(handle) {
                inbox.reader_links.clear_hover();
                cx.notify();
            }
        });
    }
}

pub(crate) fn clicked(window: &mut Window, cx: &mut App, handle: &FocusHandle) {
    if let Some(inbox) = super::accounts::active_inbox(window, cx) {
        inbox.update(cx, |inbox, cx| {
            if let Some(item) = inbox.agent_link_item(handle) {
                inbox.focus_agent_reply(item);
                cx.notify();
            } else if inbox.session.agent_focused || inbox.session.pane == Pane::List {
                inbox.session.agent_focused = false;
                inbox.focus_message(inbox.session.message_cursor);
                cx.notify();
            }
        });
    }
}

pub(crate) fn notice(window: &mut Window, cx: &mut App, text: &'static str, alert: bool) {
    if let Some(inbox) = super::accounts::active_inbox(window, cx) {
        inbox.update(cx, |inbox, cx| {
            inbox.session.show_toast(text, alert);
            inbox.expire_action_notice(cx);
            cx.notify();
        });
    }
}

impl Inbox {
    pub(super) fn agent_link_item(&self, handle: &FocusHandle) -> Option<usize> {
        let place = self.reader_links.placement(handle)?;
        super::agent_panel::reply_group_item(place.group.as_deref()?)
    }

    pub(super) fn focus_agent_link(
        &mut self,
        item: usize,
        backward: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        self.reader_links.clear_hover();
        let original = window.focused(cx).unwrap_or_else(|| self.focus.clone());
        let mut first = None;
        loop {
            if backward {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
            let Some(handle) = window.focused(cx) else {
                break;
            };
            if first.as_ref() == Some(&handle) {
                break;
            }
            if self.agent_link_item(&handle) == Some(item)
                && let Some(place) = self.reader_links.placement(&handle)
            {
                let (top, bottom) = place.line.get();
                self.reveal_agent_line(
                    gpui::Bounds {
                        origin: gpui::point(self.agent_viewport().left(), gpui::px(top)),
                        size: gpui::size(gpui::px(0.), gpui::px(bottom - top)),
                    },
                    gpui::px(0.),
                );
                return true;
            }
            first.get_or_insert(handle);
        }
        window.focus(&original, cx);
        false
    }

    pub(super) fn remember_focused_link(&mut self, window: &Window, cx: &App) {
        // The first key of a chord or palette command gives focus back to
        // the inbox. Keep the destination from before that handoff.
        self.reader_links.command_target = window
            .focused(cx)
            .filter(|_| self.link_view_current())
            .and_then(|focus| self.reader_links.placement(&focus)?.target.clone());
    }

    pub(super) fn copy_reader_link(&mut self, window: Option<&Window>, cx: &mut Context<Self>) {
        let focused = self.reader_links.command_target.take();
        if self.link_view_current()
            && let Some(target) =
                focused.or_else(|| self.reader_selection.visual_head_link(window?))
        {
            self.copy_text(target.to_string(), "Copied link", cx);
        } else {
            let binding = crate::keymap::binding_text(
                &self.session.keymap,
                crate::keymap::Action::FocusLinks,
            );
            let notice = if binding.is_empty() {
                "No link focused".to_owned()
            } else {
                format!("No link focused · {binding}")
            };
            self.nothing_to_copy(notice, cx);
        }
    }

    pub(super) fn queue_link_focus(&mut self, backward: bool) {
        self.reader_links.pending = self.session.cursor_id.clone().map(|id| (id, backward));
    }

    fn focus_link(
        &mut self,
        backward: bool,
        visible_first: bool,
        preferred: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.reader_links.clear_hover();
        let advance = |window: &mut Window, cx: &mut Context<Self>, backward| {
            let mut first_agent = None;
            loop {
                if backward {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
                let focus = window.focused(cx)?;
                if self.agent_link_item(&focus).is_none() {
                    return self
                        .reader_links
                        .placement(&focus)
                        .map(|place| (focus, place));
                }
                if first_agent.as_ref() == Some(&focus) {
                    window.focus(&self.focus, cx);
                    return None;
                }
                first_agent.get_or_insert(focus);
            }
        };
        let Some((mut focus, mut place)) = advance(window, cx, backward) else {
            if preferred.is_some() {
                window.focus(&self.focus, cx);
            }
            return false;
        };
        if preferred.is_some() || (visible_first && !place.visible.get()) {
            let first = focus.clone();
            let mut next = (focus.clone(), place.clone());
            loop {
                let matches = preferred.map_or_else(
                    || next.1.visible.get(),
                    |target| next.1.target.as_deref() == Some(target),
                );
                if matches {
                    (focus, place) = next;
                    break;
                }
                let Some(candidate) = advance(window, cx, false).filter(|(next, _)| *next != first)
                else {
                    if preferred.is_some() {
                        window.focus(&self.focus, cx);
                        return false;
                    }
                    break;
                };
                next = candidate;
            }
            window.focus(&focus, cx);
        }
        let (top, bottom) = place.line.get();
        if let Some(wide) = place.wide.borrow().as_ref() {
            self.reveal_wide_link(&wide.message, wide.span);
        }
        let view = self.conv_scroll.bounds();
        let offset = f32::from(self.conv_scroll.offset().y);
        let max = f32::from(self.conv_scroll.max_offset().y);
        let margin = 48.0_f32.min((f32::from(view.size.height) - (bottom - top)).max(0.0) / 2.0);
        let safe_top = f32::from(view.top()) + margin;
        let safe_bottom = f32::from(view.bottom()) - margin;
        let delta = if top < safe_top {
            safe_top - top
        } else if bottom > safe_bottom {
            safe_bottom - bottom
        } else {
            0.0
        };
        let target = (offset + delta).clamp(-max, 0.0);
        if (target - offset).abs() > 0.5 {
            self.reader_took_over(false);
            self.glide_conversation(offset, target);
        }
        cx.notify();
        true
    }

    fn link_view_current(&self) -> bool {
        !self.session.agent_focused
            && self.session.pane == Pane::Conversation
            && self.session.overlay == Overlay::None
            && self.open_thread.is_some()
            && self.open_thread == self.session.cursor_id
            && self.search_conversation_live()
    }

    fn link_bodies_settled(&self) -> bool {
        self.body_refresh.is_empty()
            && !self.web_mail.awaiting_snapshot_links()
            && self
                .session
                .messages
                .iter()
                .filter(|message| message.expanded)
                .all(|message| self.body_settled(message))
    }

    /// Whether a message's body is the one the reader will keep showing.
    pub(super) fn body_settled(&self, message: &crate::present::ConvMessage) -> bool {
        match message.rich {
            Rich::Html(_) | Rich::PlainPart(_) => true,
            Rich::Pending | Rich::PendingWeb => false,
            Rich::Plain | Rich::Missing => {
                !self.body_loads.awaiting(&message.id)
                    && !self.reader_bodies.active.as_ref().is_some_and(|request| {
                        request.ids.iter().any(|id| id.as_str() == message.id)
                    })
            }
        }
    }

    fn pending_link_direction(&self) -> Option<bool> {
        let (thread, backward) = self.reader_links.pending.as_ref()?;
        (Some(thread) == self.session.cursor_id.as_ref() && self.link_view_current())
            .then_some(*backward)
    }

    pub(super) fn focus_message_links(
        &mut self,
        backward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.link_view_current() {
            self.queue_link_focus(backward);
            cx.notify();
            return;
        }
        self.reader_links.pending = None;
        if !self.focus_or_notice(backward, window, cx) {
            self.queue_link_focus(backward);
            cx.notify();
        }
    }

    fn focus_or_notice(
        &mut self,
        backward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let first = self.focus.is_focused(window) && !backward;
        if self.focus_link(backward, first, None, window, cx) {
            return true;
        }
        if !self.link_bodies_settled() {
            return false;
        }
        self.session.show_toast("No links", false);
        self.expire_action_notice(cx);
        cx.notify();
        true
    }

    pub(super) fn update_link_focus(
        &mut self,
        body_replaced: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .reader_links
            .pending
            .as_ref()
            .is_some_and(|(thread, _)| Some(thread) != self.session.cursor_id.as_ref())
        {
            self.reader_links.pending = None;
        }
        // Retain the old handle until the new dispatch tree is available.
        let previous = if body_replaced && self.link_view_current() {
            window.focused(cx).and_then(|handle| {
                let target = self.reader_links.placement(&handle)?.target.clone()?;
                Some((handle, target))
            })
        } else {
            None
        };
        if previous.is_none() && self.pending_link_direction().is_none() {
            return;
        }
        let inbox = cx.weak_entity();
        let thread = self.session.cursor_id.clone();
        // The draw registers the new stops. Finish before the next input can
        // be dispatched to a link whose body just left the tree.
        window.defer(cx, move |window, cx| {
            let _ = inbox.update(cx, |inbox, cx| {
                if inbox.session.cursor_id != thread || !inbox.link_view_current() {
                    return;
                }
                if let Some((handle, target)) = previous
                    // The inbox focus-lost listener can already have reset
                    // focus to the reader root during this draw.
                    && (handle.is_focused(window) || inbox.focus.is_focused(window))
                    && !inbox.focus.contains(&handle, window)
                {
                    inbox.reader_links.pending = None;
                    window.focus(&inbox.focus, cx);
                    inbox.focus_link(false, false, Some(&target), window, cx);
                } else if let Some(backward) = inbox.pending_link_direction()
                    && inbox.focus_or_notice(backward, window, cx)
                {
                    inbox.reader_links.pending = None;
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handoff_to_formatted_body(html: &str) -> (gpui::TestAppContext, gpui::WindowHandle<Inbox>) {
        let (mut app, inbox) = super::super::tests::pending_inbox();
        let window_handle: gpui::AnyWindowHandle = inbox.into();
        let draw = |app: &mut gpui::TestAppContext| {
            window_handle
                .update(app, |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        };
        inbox
            .update(&mut app, |inbox, window, cx| {
                cx.on_focus_lost(window, |inbox, window, cx| {
                    window.focus(&inbox.focus, cx);
                })
                .detach();
                let message = inbox.session.messages.last_mut().unwrap();
                message.expanded = true;
                message.body_state = fell_core::BodyState::Stored;
                message.reader_parts = fell_core::ReaderParts::Ready;
                message.rich = Rich::Pending;
                message.body = crate::text_render::render_stored_body(
                    Some("https://example.test/stored"),
                    "",
                    "Release notes",
                );
                inbox
                    .reader_bodies
                    .fallback_since
                    .insert(message.id.clone(), Instant::now());
                window.focus(&inbox.focus, cx);
                let step = inbox.session.on_key(crate::keymap::KeyId::Tab, 10);
                assert_eq!(step.action, Some(crate::keymap::Action::FocusLinks));
                inbox.queue_link_focus(false);
                cx.notify();
            })
            .unwrap();
        draw(&mut app);
        inbox
            .update(&mut app, |inbox, window, cx| {
                assert!(!inbox.focus.is_focused(window));
                assert!(inbox.reader_links.pending.is_none());
                let focused = window.focused(cx).unwrap();
                assert_eq!(
                    inbox
                        .reader_links
                        .placement(&focused)
                        .unwrap()
                        .target
                        .as_deref(),
                    Some("https://example.test/stored")
                );
                let message = inbox.session.messages.last().unwrap();
                inbox.body_refresh.rich.insert(
                    message.id.clone(),
                    Rich::Html(Arc::new(crate::mail_body::prepare_html(
                        html,
                        &message.mail_headers,
                    ))),
                );
                cx.notify();
            })
            .unwrap();
        draw(&mut app);
        (app, inbox)
    }

    #[test]
    fn list_tab_focuses_the_stored_link_and_hands_off_to_the_matching_formatted_link() {
        let (mut app, inbox) = handoff_to_formatted_body(
            r#"<p><a href="https://example.test/other">Another link</a></p>
            <p><a href="https://example.test/stored">Formatted release notes</a></p>"#,
        );
        // Dispatch against the newly drawn tree without waiting for another frame.
        app.simulate_keystrokes(inbox.into(), "y");
        assert_eq!(
            app.read_from_clipboard()
                .and_then(|clipboard| clipboard.text())
                .as_deref(),
            Some("https://example.test/stored"),
        );
    }

    #[test]
    fn the_link_copy_chord_and_palette_keep_the_tab_focused_destination() {
        use super::super::tests::dispatch_reader_keys;

        let target = "https://example.test/stored";
        let html = r#"<p><a href="https://example.test/stored">Release notes</a></p>"#;
        for keys in ["space y l", ": c o p y space l i n k enter"] {
            let (mut app, inbox) = handoff_to_formatted_body(html);
            dispatch_reader_keys(&mut app, inbox, keys);
            assert_eq!(
                app.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some(target),
                "{keys}",
            );
            inbox
                .update(&mut app, |inbox, _, _| {
                    assert_eq!(inbox.session.status_notice().unwrap().text, "Copied link");
                })
                .unwrap();
        }
    }

    #[test]
    fn a_missing_formatted_link_returns_focus_to_the_reader() {
        let (mut app, inbox) = handoff_to_formatted_body(
            r#"<p><a href="https://example.test/other">Another link</a></p>"#,
        );
        inbox
            .update(&mut app, |inbox, window, _| {
                assert!(inbox.focus.is_focused(window));
                assert!(inbox.reader_links.pending.is_none());
                assert!(inbox.session.status_notice().is_none());
            })
            .unwrap();
        app.simulate_keystrokes(inbox.into(), "y");
        assert!(app.read_from_clipboard().is_none());
    }

    #[test]
    fn regrouping_keeps_focus_on_the_retained_message_and_skips_departing_links() {
        const DEPARTING: &str = "https://example.test/departing";
        const RETAINED: &str = "https://example.test/retained";
        let (mut app, inbox) = super::super::tests::pending_inbox();
        let window_handle: gpui::AnyWindowHandle = inbox.into();
        let draw = |app: &mut gpui::TestAppContext| {
            window_handle
                .update(app, |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        };
        inbox
            .update(&mut app, |inbox, window, cx| {
                let mut retained = inbox.session.messages.last().unwrap().clone();
                retained.expanded = true;
                retained.body_state = fell_core::BodyState::Stored;
                retained.reader_parts = fell_core::ReaderParts::Ready;
                retained.rich = Rich::Plain;
                let mut departing = retained.clone();
                departing.id = "departing-message@example.test".into();
                departing.body = crate::text_render::render_stored_body(Some(DEPARTING), "", "");
                retained.body = crate::text_render::render_stored_body(Some(RETAINED), "", "");
                inbox.session.set_messages(vec![departing, retained]);
                window.focus(&inbox.focus, cx);
                inbox.session.on_key(crate::keymap::KeyId::Tab, 10);
                cx.notify();
            })
            .unwrap();
        draw(&mut app);

        let retained_focus = inbox
            .update(&mut app, |inbox, window, cx| {
                assert!(inbox.focus_link(false, false, Some(DEPARTING), window, cx));
                assert!(inbox.focus_link(false, false, Some(RETAINED), window, cx));
                let focused = window.focused(cx).unwrap();
                let retained = inbox.session.messages[1].clone();
                let thread = inbox.session.cursor_id.clone().unwrap();
                inbox.regroup_conversation(vec![retained], &thread, 1);
                let now = inbox.motion.clock.now();
                assert!(
                    inbox
                        .regroup_motion
                        .as_ref()
                        .unwrap()
                        .frame(now)
                        .departing
                        .contains_key(&0)
                );
                cx.notify();
                focused
            })
            .unwrap();
        draw(&mut app);

        inbox
            .update(&mut app, |inbox, window, cx| {
                assert!(retained_focus.is_focused(window));
                assert!(inbox.focus.contains(&retained_focus, window));
                assert!(!inbox.focus_link(false, false, Some(DEPARTING), window, cx));
            })
            .unwrap();
    }

    #[test]
    fn link_preview_preserves_the_host_and_distinguishing_path() {
        let preview = |scheme, tail: &'static str| LinkPreview {
            destination: "email.northpine.example".into(),
            scheme,
            tail: tail.into(),
            mismatch: false,
        };
        let fit = |preview: LinkPreview, room: usize| {
            preview.fit(
                room as f32,
                |text| text.chars().count() as f32,
                |text| {
                    let mut clipped: String = text.chars().take(room.saturating_sub(1)).collect();
                    clipped.push('…');
                    clipped
                },
            )
        };
        assert_eq!(
            fit(preview("https://", "/view/7731"), 34).as_deref(),
            Some("email.northpine.example/view/7731"),
        );
        assert_eq!(
            fit(preview("https://", "/tracking/campaign/jackets"), 35).as_deref(),
            Some("email.northpine.example/…/jackets"),
        );
        assert_eq!(
            fit(preview("http://", "/view/7731"), 42).as_deref(),
            Some("http://email.northpine.example/view/7731"),
        );
        let long_host = LinkPreview {
            destination: "weekly.reports.archive.example.test:8443".into(),
            ..preview("https://", "/today")
        };
        assert_eq!(
            fit(long_host.clone(), 24).as_deref(),
            Some("…example.test:8443"),
        );
        assert_eq!(fit(long_host.clone(), 13), None);
        assert_eq!(
            fit(
                LinkPreview {
                    mismatch: true,
                    ..long_host
                },
                14
            )
            .as_deref(),
            Some("Link mismatch"),
        );
    }

    #[test]
    fn link_previews_take_turns_in_the_status_slot() {
        let preview = |domain: &str| LinkPreview {
            destination: domain.to_owned().into(),
            scheme: "https://",
            tail: "".into(),
            mismatch: false,
        };
        let mut state = ReaderLinks::default();
        let old = preview("hover.example.test");
        let new = preview("focus.example.test");
        let motion = Motion::new(true);
        let start = Instant::now();
        state.animate_preview(Some(old.clone()), motion, start);
        let swap = start + motion::FADE;
        assert!(state.animate_preview(Some(new.clone()), motion, swap).1);
        let frame =
            |state: &ReaderLinks, ms| state.preview_at(swap + Duration::from_millis(ms)).unwrap();
        assert!(frame(&state, 0) == (old.clone(), 1.0));
        assert!(frame(&state, 30) == (old, 0.25));
        assert!(frame(&state, 60) == (new.clone(), 0.0));
        let (entering, alpha) = frame(&state, 90);
        assert!(entering == new && (0.0..1.0).contains(&alpha));
        assert!(frame(&state, 160) == (new.clone(), 1.0));

        let seam = swap + Duration::from_millis(60);
        let retarget = preview("next.example.test");
        assert!(
            state
                .animate_preview(Some(retarget.clone()), motion, seam)
                .1
        );
        assert_eq!(state.link_visibility(seam), 1.0);
        assert!(state.preview_at(seam) == Some((retarget.clone(), 0.0)));
        let settled = seam + motion::FADE;
        assert!(!state.animate_preview(Some(retarget), motion, settled).1);
        assert_eq!(state.link_visibility(settled), 1.0);

        assert!(state.animate_preview(None, motion, settled).1);
        assert_eq!(state.link_visibility(settled), 1.0);
        assert_eq!(state.link_visibility(settled + motion::FADE), 0.0);
    }
}
