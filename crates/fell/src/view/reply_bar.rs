//! The quick reply bar under the open conversation (#875).
//!
//! It names the message `r` answers right now and shows the reply, reply
//! all and forward keys. A click runs the same action as its key, through
//! the same launch path, so quoting, drafts and the send confirmation are
//! the composer's own. Typing never goes into the bar: printable keys,
//! counts and chord prefixes stay Vim's in the reader, so the reply key is
//! the keyboard's way in and the bar is its hint and pointer target.

use std::time::Instant;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, ElementId, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px, rgb,
};

use crate::keymap::{self, Action, Binding, SeqMatch};
use crate::model::{Overlay, Session};
use crate::present::Pane;
use crate::ui_scale::space;

use super::{
    CONVERSATION_PAD_PX, Inbox, Live, MESSAGE_PAD_PX, ReaderColumns, Theme,
    conversation_line_style, line_px_with_style, motion,
};

const FIELD_PAD_PX: f32 = space::MD;
const HINT_GAP_PX: f32 = 14.;
const KEY_GAP_PX: f32 = 5.;

/// What the bar shows this frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct ReplyBar {
    /// The message named in the field, including while its label fades.
    /// A stale or loading preview reserves space with an empty field.
    target: Option<ReplyTarget>,
    on_fold: bool,
    field_fade: Option<(f32, motion::Transition)>,
    keys_active: bool,
    reply_key_claimed: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct ReplyTarget {
    thread: String,
    id: String,
    sender: String,
}

impl ReplyBar {
    fn field_opacity(&self, now: Instant) -> f32 {
        let target = 1. - f32::from(self.on_fold);
        self.field_fade.map_or(target, |(from, fade)| {
            motion::lerp(from, target, fade.progress(now))
        })
    }

    pub(super) fn fading(&self, now: Instant) -> bool {
        self.field_fade.is_some_and(|(_, fade)| fade.running(now))
    }
}

impl Inbox {
    /// The bar under the conversation. Search editing owns the reply keys
    /// and keeps the reader preview passive.
    pub(super) fn reply_bar_frame(&self, preview_current: bool) -> Option<ReplyBar> {
        if self
            .session
            .search
            .as_ref()
            .is_some_and(|search| search.editing)
        {
            return None;
        }
        self.session
            .cursor_thread()
            .filter(|row| row.draft.is_none())?;
        let current = self
            .open_thread
            .as_ref()
            .filter(|thread| preview_current && Some(*thread) == self.session.cursor_id.as_ref());
        let cursor = self.reply_bar_cursor();
        let target = current.and_then(|thread| {
            let message = self.session.reply_target_at(cursor)?;
            Some(ReplyTarget {
                thread: thread.clone(),
                id: message.id.clone(),
                sender: message.sender.clone(),
            })
        });
        // A fold row has no reply target. Keep the viewport height while
        // taking away the field, so it never looks like an empty input.
        let on_fold = current.is_some()
            && self.session.pane == Pane::Conversation
            && target.is_none()
            && self.session.messages.get(cursor).is_some();
        let now = self.frame_now;
        let previous = self
            .painted_reply_bar
            .as_ref()
            .filter(|_| self.motion.motion.enabled());
        let field_fade = previous.and_then(|previous| {
            if previous.on_fold == on_fold {
                return previous.field_fade.filter(|(_, fade)| fade.running(now));
            }
            self.motion
                .motion
                .start(motion::FADE, now)
                .map(|fade| (previous.field_opacity(now), fade))
        });
        let keys_active = target.is_some()
            && self.session.overlay == Overlay::None
            && self.session.chord.is_empty()
            && !self.session.agent_focused
            && !self.session.visual
            && self.session.focused_attachment().is_none()
            && self.reader_selection.visual().is_none();
        // A visible suggestion can claim Reply. Leave the hint off while
        // that suggestion is open, even when it scrolls out of view.
        let reply_key_claimed = keys_active
            && first_binding(&self.session, Action::Reply).is_some_and(|binding| {
                matches!(binding.keys.as_slice(), [key] if self.session.note_takes_key(*key, true))
            });
        let mut bar = ReplyBar {
            target,
            on_fold,
            field_fade,
            keys_active,
            reply_key_claimed,
        };
        if on_fold
            && field_fade.is_some()
            && let Some(previous) = previous
            && let Some(target) = &previous.target
            && current == Some(&target.thread)
        {
            bar.target = Some(target.clone());
            bar.keys_active = previous.keys_active;
            bar.reply_key_claimed = previous.reply_key_claimed;
        }
        Some(bar)
    }

    /// The message `r` would answer: after the reader scrolls by itself,
    /// the one on screen rather than the last one focused.
    fn reply_bar_cursor(&self) -> usize {
        match first_binding(&self.session, Action::Reply).map(|binding| binding.keys.as_slice()) {
            Some([key]) => self.message_cursor_for_key(*key),
            _ => self.session.message_cursor,
        }
    }

    /// A click on the bar: answer the message it named, as its key would.
    /// The reader can have moved on between the paint and the click, so a
    /// message other than the named one is left alone.
    fn reply_from_bar(
        &mut self,
        action: Action,
        (thread, id): (&str, &str),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cursor = self.reply_bar_cursor();
        let still_named = self.search_conversation_live()
            && self.open_thread.as_deref() == Some(thread)
            && self.open_thread == self.session.cursor_id
            && self
                .session
                .reply_target_at(cursor)
                .is_some_and(|message| message.id == id);
        if !still_named || self.session.overlay != Overlay::None {
            cx.notify();
            return;
        }
        self.cancel_pending_keys(cx);
        self.session.message_cursor = cursor;
        let before = self.before_step();
        let step = self.session.perform(action, self.page_rows());
        if action != Action::Forward {
            self.reader_selection.refresh_block(window);
        }
        self.apply_step(step, before, cx);
        cx.notify();
    }
}

fn first_binding(session: &Session, action: Action) -> Option<&Binding> {
    let keymap = &session.keymap;
    keymap.bindings.iter().find(|binding| {
        binding.action == action
            && binding.keys.first() != Some(&keymap.leader)
            && keymap::match_seq(keymap, &binding.keys) == SeqMatch::Action(action)
    })
}

/// The first key bound to `action`, as which-key writes it.
fn first_key(session: &Session, action: Action) -> Option<String> {
    let keymap = &session.keymap;
    first_binding(session, action).map(|binding| {
        keymap::sequence_text(&binding.keys, |key| {
            keymap::key_label(key, &keymap.leader_name)
        })
    })
}

/// "Reply to Ada…", with a generic label on one of your own messages.
fn label(target: &ReplyTarget) -> String {
    if target.sender == "me" {
        "Reply…".into()
    } else {
        format!("Reply to {}…", crate::present::display_safe(&target.sender))
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hints {
    /// "R Reply all  f Forward".
    Words,
    /// "R  f": a narrow field keeps the keys.
    Keys,
    None,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render(
    theme: &Theme,
    session: &Session,
    columns: ReaderColumns,
    bar: &ReplyBar,
    (alpha, now): (f32, Instant),
    live: Live,
    window: &Window,
    cx: &mut Context<Inbox>,
) -> gpui::AnyElement {
    let fill = theme.surface;
    let dim = theme.dimmed;
    let text_px = theme.ui_px - 1.;
    let style = conversation_line_style(window, theme, px(text_px));
    let measure = |text: &str, weight| line_px_with_style(window, &style, text, weight).ceil();
    let width = columns.card.width;
    let room = width - 2. * FIELD_PAD_PX;

    let key = |action| {
        bar.keys_active
            .then(|| first_key(session, action))
            .flatten()
    };
    let reply_key = (!bar.reply_key_claimed)
        .then(|| key(Action::Reply))
        .flatten();
    let others = [
        (Action::ReplyAll, "Reply all", key(Action::ReplyAll)),
        (Action::Forward, "Forward", key(Action::Forward)),
    ];
    let hint_width = |words: bool| {
        others
            .iter()
            .map(|(_, word, key)| match key {
                Some(key) if words => {
                    measure(key, FontWeight::SEMIBOLD)
                        + KEY_GAP_PX
                        + measure(word, FontWeight::NORMAL)
                }
                Some(key) => measure(key, FontWeight::SEMIBOLD),
                None => measure(word, FontWeight::NORMAL),
            })
            .map(|width| width + HINT_GAP_PX)
            .sum::<f32>()
    };
    // Keep room for the reply key and "Reply to" before the other keys.
    let main_min = reply_key
        .as_deref()
        .map_or(0., |key| measure(key, FontWeight::SEMIBOLD) + KEY_GAP_PX)
        + measure("Reply to …", FontWeight::NORMAL);
    let hints = if room - hint_width(true) >= main_min {
        Hints::Words
    } else if room - hint_width(false) >= main_min {
        Hints::Keys
    } else {
        Hints::None
    };

    let target = bar.target.as_ref();
    let clickable = live.0 && !bar.on_fold && target.is_some();
    let segment = |name: &'static str,
                   action: Action,
                   key: Option<String>,
                   word: Option<SharedString>,
                   cx: &mut Context<Inbox>| {
        // Preserve a press only while this same action still names the
        // same message. GPUI uses element identity to match down and up.
        let id = ElementId::from(name);
        let id = target.map_or(id.clone(), |target| {
            ElementId::from((id, target.id.clone()))
        });
        div()
            .id(id)
            .h_full()
            .flex()
            .items_center()
            .gap(px(KEY_GAP_PX))
            .text_color(rgb(dim))
            .children(key.map(|key| {
                div()
                    .flex_none()
                    .text_color(rgb(theme.foreground))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(key)
            }))
            .children(word.map(|word| {
                // Take the segment's room: sized to its own text, the label
                // can round a fraction short and lose its last letter.
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .line_clamp(1)
                    .text_ellipsis()
                    .child(word)
            }))
            .when_some(target.filter(|_| clickable), |segment, target| {
                let id = target.id.clone();
                let thread = target.thread.clone();
                segment
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgb(theme.foreground)))
                    .on_click(cx.listener(move |inbox, _, window, cx| {
                        cx.stop_propagation();
                        inbox.reply_from_bar(action, (&thread, &id), window, cx);
                    }))
            })
    };

    let content = target.map(|target| {
        let main = segment(
            "reply-bar-reply",
            Action::Reply,
            reply_key.clone(),
            Some(label(target).into()),
            cx,
        )
        .flex_1()
        .min_w(px(0.));
        let rest = (hints != Hints::None).then(|| {
            others
                .iter()
                .map(|(action, word, key)| {
                    let name = if *action == Action::Forward {
                        "reply-bar-forward"
                    } else {
                        "reply-bar-reply-all"
                    };
                    let word =
                        (hints == Hints::Words || key.is_none()).then(|| SharedString::from(*word));
                    segment(name, *action, key.clone(), word, cx)
                        .flex_none()
                        .ml(px(HINT_GAP_PX))
                })
                .collect::<Vec<_>>()
        });
        div()
            .size_full()
            .flex()
            .items_center()
            .child(main)
            .children(rest.into_iter().flatten())
    });

    let bar_id = ElementId::from("reply-bar");
    let bar_id = target.map_or(bar_id.clone(), |target| {
        ElementId::from((bar_id, target.thread.clone()))
    });
    let field_opacity = bar.field_opacity(now);
    div()
        .id(bar_id)
        .when(alpha < 1., |bar| bar.opacity(alpha))
        .flex_none()
        .pt(px(6.))
        .pb(px(space::MD))
        .pl(px(CONVERSATION_PAD_PX
            + MESSAGE_PAD_PX
            + columns.card.inset))
        .child(
            div()
                .w(px(width))
                .h(px(theme.ui_px + 18.))
                .px(px(FIELD_PAD_PX))
                .rounded_md()
                .border_1()
                .border_color(rgb(theme.border))
                .bg(rgb(fill))
                .text_size(px(text_px))
                .overflow_hidden()
                .when(field_opacity < 1., |field| field.opacity(field_opacity))
                .when(clickable, |field| {
                    field.hover(|style| {
                        style.border_color(rgb(motion::mix(theme.border, theme.accent, 0.6)))
                    })
                })
                .children(content),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::super::tests::pending_inbox;
    use super::{Action, ReplyBar, ReplyTarget, first_key, label, motion};
    use crate::keymap::KeyId;
    use crate::model::search::Search;
    use crate::present::Pane;

    fn target(thread: &str, id: &str, sender: &str) -> ReplyTarget {
        ReplyTarget {
            thread: thread.into(),
            id: id.into(),
            sender: sender.into(),
        }
    }

    #[test]
    fn the_bar_names_the_message_the_reply_key_answers() {
        let (mut app, inbox) = pending_inbox();
        inbox
            .update(&mut app, |inbox, _, _| {
                let mut reply = inbox.session.messages[0].clone();
                reply.id = "<reply@example.test>".into();
                reply.sender = "Grace".into();
                inbox.session.messages.truncate(1);
                inbox.session.messages.push(reply);
                let thread = inbox.open_thread.as_deref().unwrap();
                let first = &inbox.session.messages[0];
                let first = target(thread, &first.id, &first.sender);
                let last = target(thread, "<reply@example.test>", "Grace");

                // From the list, `r` answers the latest message.
                inbox.session.pane = Pane::List;
                assert_eq!(
                    inbox.reply_bar_frame(true),
                    Some(ReplyBar {
                        target: Some(last),
                        keys_active: true,
                        ..ReplyBar::default()
                    })
                );
                // In the conversation, the message under the cursor.
                inbox.session.pane = Pane::Conversation;
                inbox.session.message_cursor = 0;
                assert_eq!(
                    inbox.reply_bar_frame(true).and_then(|bar| bar.target),
                    Some(first)
                );

                // A leader collision must never show a shortcut for which-key.
                inbox.session.keymap.leader = KeyId::Char('r');
                assert!(first_key(&inbox.session, Action::Reply).is_none());

                // A stale search preview keeps the field and names nobody.
                assert_eq!(inbox.reply_bar_frame(false), Some(ReplyBar::default()));
                // So does a reader still showing another thread.
                let open = inbox.open_thread.take();
                assert_eq!(inbox.reply_bar_frame(true), Some(ReplyBar::default()));
                inbox.open_thread = open;

                // A draft row has nothing to answer, and no bar.
                inbox.session.threads[0].draft = Some("draft".into());
                assert_eq!(inbox.reply_bar_frame(true), None);
            })
            .unwrap();
    }

    #[test]
    fn search_editing_hides_reply_until_the_pane_move() {
        let (mut app, inbox) = pending_inbox();
        inbox
            .update(&mut app, |inbox, _, _| {
                inbox.session.pane = Pane::List;
                let search = inbox.session.search.insert(Search::default());
                search.editing = true;
                search.query = "lodge".into();
                assert_eq!(inbox.reply_bar_frame(true), None);

                inbox.session.on_key(KeyId::Alt('l'), 10);
                assert_eq!(inbox.session.pane, Pane::Conversation);
                assert_eq!(inbox.session.search.as_ref().unwrap().query, "lodge");
                let bar = inbox.reply_bar_frame(true).unwrap();
                assert!(bar.target.is_some());
                assert!(bar.keys_active);
            })
            .unwrap();
    }

    #[test]
    fn the_label_and_keys_fade_with_the_field_on_a_fold_row() {
        let (mut app, inbox) = pending_inbox();
        inbox
            .update(&mut app, |inbox, _, _| {
                let messages = (0..6)
                    .map(|index| {
                        let mut message = inbox.session.messages[0].clone();
                        message.id = format!("<message-{index}@example.test>");
                        message.unread = false;
                        message.expanded = index == 5;
                        message
                    })
                    .collect();
                inbox.session.set_messages(messages);
                inbox.session.pane = Pane::Conversation;
                inbox.session.message_cursor = 0;
                inbox.motion.motion = motion::Motion::new(true);
                let initial = inbox.reply_bar_frame(true).unwrap();
                assert!(initial.target.is_some());
                assert!(initial.keys_active);
                inbox.painted_reply_bar = Some(initial.clone());

                inbox.session.message_cursor = 1;
                assert!(inbox.session.reply_target_at(1).is_none());
                let start = inbox.frame_now;
                inbox.painted_reply_bar = inbox.reply_bar_frame(true);
                inbox.frame_now = start + motion::FADE / 2;
                let fading = inbox.reply_bar_frame(true).unwrap();
                assert!(fading.on_fold);
                assert_eq!(fading.target, initial.target);
                assert!(fading.keys_active);
                let opacity = fading.field_opacity(inbox.frame_now);
                assert!(opacity > 0. && opacity < 1.);

                inbox.frame_now = start + motion::FADE;
                let hidden = inbox.reply_bar_frame(true).unwrap();
                assert!(hidden.target.is_none());
                assert_eq!(hidden.field_opacity(inbox.frame_now), 0.);

                inbox.painted_reply_bar = Some(initial);
                inbox.motion.motion = motion::Motion::new(false);
                let instant = inbox.reply_bar_frame(true).unwrap();
                assert!(instant.target.is_none());
                assert_eq!(instant.field_opacity(inbox.frame_now), 0.);
            })
            .unwrap();
    }

    #[test]
    fn the_label_names_the_sender_for_incoming_mail() {
        assert_eq!(label(&target("thread", "a", "Ada")), "Reply to Ada…");
        assert_eq!(label(&target("thread", "a", "me")), "Reply…");
    }
}
