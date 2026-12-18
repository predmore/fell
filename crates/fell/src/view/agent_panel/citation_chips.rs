use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
};

use fell_agent::{MailCitation, mail_citation_tags};
use gpui::{
    App, Context, CursorStyle, Entity, FocusHandle, IntoElement, Window, div, prelude::*, px, rgb,
};

use crate::{
    present::{ConvMessage, Pane},
    theme::Theme,
    view::{
        Inbox, ListKey, ReadIntent, ThreadId,
        reader_links::{self, Placement},
    },
};

#[derive(Clone, Default)]
pub(super) struct CitationChips {
    focus: Rc<RefCell<HashMap<(usize, MailCitation), ChipFocus>>>,
}

struct ChipFocus {
    handle: FocusHandle,
    place: Rc<Placement>,
}

impl CitationChips {
    pub(super) fn clear(&self) {
        self.focus.borrow_mut().clear();
    }

    pub(super) fn row(
        &self,
        theme: &Theme,
        item: usize,
        text: &str,
        known: &HashSet<MailCitation>,
        inbox: &Entity<Inbox>,
        (window, cx): (&Window, &mut App),
    ) -> Option<impl IntoElement> {
        let mut seen = HashSet::new();
        let citations = mail_citation_tags(text)
            .filter(|(_, citation)| known.contains(citation) && seen.insert(citation.clone()))
            .collect::<Vec<_>>();
        if citations.is_empty() {
            return None;
        }
        let mut row = div().flex().flex_wrap().gap(px(6.)).pt(px(8.));
        for (index, (_, citation)) in citations.into_iter().enumerate() {
            let mut states = self.focus.borrow_mut();
            let state = states.entry((item, citation.clone())).or_insert_with(|| {
                let handle = cx.focus_handle().tab_stop(true);
                let place = Rc::new(Placement {
                    line: Cell::default(),
                    visible: Cell::default(),
                    group: Some(super::reply_group(item).into()),
                    target: None,
                    preview: None,
                    wide: RefCell::default(),
                });
                ChipFocus { handle, place }
            });
            let focus = state.handle.clone();
            let place = state.place.clone();
            let for_click = inbox.clone();
            let for_key = inbox.clone();
            let key_citation = citation.clone();
            let kind = match &citation {
                MailCitation::Message(_) => "Message",
                MailCitation::Thread(_) => "Thread",
            };
            let label = format!("{kind} {}", index + 1);
            row = row.child(
                div()
                    .id(&focus)
                    .track_focus(&focus)
                    .relative()
                    .max_w_full()
                    .truncate()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(rgb(if focus.is_focused(window) {
                        theme.accent
                    } else {
                        theme.surface
                    }))
                    .bg(rgb(theme.surface))
                    .text_color(rgb(theme.accent))
                    .text_size(px(theme.ui_px * 0.85))
                    .px(px(6.))
                    .py(px(2.))
                    .cursor(CursorStyle::PointingHand)
                    .on_click(move |_, window, cx| {
                        for_click.update(cx, |inbox, cx| {
                            inbox.open_agent_citation(citation.clone(), window, cx)
                        });
                    })
                    .on_key_down(move |event, window, cx| {
                        if !event.is_held
                            && event.keystroke.modifiers == gpui::Modifiers::default()
                            && matches!(event.keystroke.key.as_str(), "enter" | "return" | "o")
                        {
                            for_key.update(cx, |inbox, cx| {
                                inbox.open_agent_citation(key_citation.clone(), window, cx)
                            });
                            cx.stop_propagation();
                        }
                    })
                    .child(label)
                    .child(
                        gpui::canvas(
                            move |bounds, window, cx| {
                                place
                                    .line
                                    .set((bounds.top().into(), bounds.bottom().into()));
                                place.visible.set(true);
                                reader_links::register(window, cx, &focus, &place);
                            },
                            |_, (), _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    ),
            );
        }
        Some(row)
    }
}

impl Inbox {
    fn open_agent_citation(
        &mut self,
        citation: MailCitation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session.agent_panel.session() else {
            return;
        };
        if session.account != self.account_id.as_str() || !session.citations.contains(&citation) {
            return;
        }
        let generation = session.generation;
        let account = self.account_id.clone();
        let folder = self.session.folder.clone();
        let message = match &citation {
            MailCitation::Message(id) => Some(id.clone()),
            MailCitation::Thread(_) => None,
        };
        let store = self.store.clone();
        let before = self.before_step();
        cx.spawn_in(window, async move |this, cx| {
            let resolved = store
                .resolve_mail_citations(account.clone(), vec![citation])
                .await
                .ok()
                .and_then(Result::ok)
                .and_then(|mut resolved| resolved.pop());
            let location = match &resolved {
                Some((_, thread)) => store
                    .locate_cited_thread(account.clone(), thread.clone(), folder)
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .flatten(),
                None => None,
            };
            let _ = this.update_in(cx, |inbox, window, cx| {
                let same_session = inbox.session.agent_panel.session().is_some_and(|session| {
                    inbox.account_id == account
                        && session.account == account.as_str()
                        && session.generation == generation
                });
                if !same_session
                    || inbox.before_step() != before
                    || crate::view::accounts::active_inbox(window, cx).as_ref()
                        != Some(&cx.entity())
                {
                    return;
                }
                if let Some((_, thread)) = resolved {
                    inbox.open_citation_thread(thread, message, location, window, cx);
                } else {
                    inbox
                        .session
                        .show_toast("That citation is no longer available", false);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::view) fn open_citation_thread(
        &mut self,
        thread: ThreadId,
        message: Option<String>,
        location: Option<(String, ListKey)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let before = self.before_step();
        if let Some(mut step) = self.session.open_thread_from_agent(thread.as_str()) {
            step.reload_messages = self.open_thread.as_deref() != Some(thread.as_str());
            self.agent.citation_landing = message.map(|id| (thread, id));
            window.focus(&self.focus, cx);
            self.apply_step(step, before, cx);
            self.reveal_or_refresh_agent_citation(cx);
        } else if let Some((folder, key)) = location {
            self.agent.citation_landing = None;
            let switch = self.session.enter_citation_folder(&folder);
            window.focus(&self.focus, cx);
            self.apply_step(crate::model::Step::default(), before, cx);
            self.request_threads(
                ReadIntent {
                    switch,
                    select: Some(key),
                    notification_pane: Some(Pane::Conversation),
                    citation_message: message,
                    ..ReadIntent::default()
                },
                cx,
            );
        } else {
            self.session
                .show_toast("That citation is no longer available", false);
            return false;
        }
        true
    }

    pub(in crate::view) fn reveal_or_refresh_agent_citation(&mut self, cx: &mut Context<Self>) {
        self.reveal_agent_citation();
        if self.open_thread == self.session.cursor_id
            && self
                .agent
                .citation_landing
                .as_ref()
                .is_some_and(|(thread, _)| self.open_thread.as_deref() == Some(thread.as_str()))
        {
            self.request_messages(true, cx);
        }
    }

    pub(in crate::view) fn check_agent_citation_read(
        &mut self,
        thread: &str,
        messages: &[ConvMessage],
    ) {
        if self
            .agent
            .citation_landing
            .take_if(|(pending, id)| {
                pending.as_str() == thread && !messages.iter().any(|message| message.id == *id)
            })
            .is_some()
        {
            self.session
                .show_toast("That citation is no longer available", false);
        }
    }

    pub(in crate::view) fn reveal_agent_citation(&mut self) {
        let Some((thread, id)) = &self.agent.citation_landing else {
            return;
        };
        if self.open_thread.as_deref() != Some(thread.as_str())
            || self.session.cursor_id.as_deref() != Some(thread.as_str())
        {
            return;
        }
        if let Some(index) = self
            .session
            .messages
            .iter()
            .position(|message| message.id == *id)
        {
            self.agent.citation_landing = None;
            self.focus_message(index);
            self.scroll_conversation();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_cited_message_stays_pending_until_its_thread_is_read() {
        let (mut app, inbox) = crate::view::tests::pending_inbox();
        inbox
            .update(&mut app, |inbox, _, _| {
                let thread = inbox.open_thread.clone().unwrap();
                inbox.agent.citation_landing =
                    Some((ThreadId(thread.clone()), "missing@example.test".into()));
                inbox.reveal_agent_citation();
                assert!(inbox.agent.citation_landing.is_some());

                inbox.check_agent_citation_read("unrelated-thread", &[]);
                assert!(inbox.agent.citation_landing.is_some());
                inbox.check_agent_citation_read(&thread, &[]);
                assert!(inbox.agent.citation_landing.is_none());
                assert_eq!(
                    inbox
                        .session
                        .toast
                        .as_ref()
                        .map(|toast| toast.text.as_str()),
                    Some("That citation is no longer available")
                );
            })
            .unwrap();
    }
}
