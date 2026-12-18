//! The reader's on-demand summary card and its source links.

use std::collections::HashMap;
use std::rc::Rc;

use fell_agent::{MailCitation, ai::AiError};
use fell_api::{
    AccountId, ThreadId,
    ai::{CitedSummaryText, SummaryCitation, ThreadSummaryStatus},
};
use gpui::{
    AnyElement, App, Context, ElementId, Entity, FocusHandle, FontWeight, Window, div, prelude::*,
    px, rgb,
};

use crate::model::Overlay;
use crate::present::Pane;
use crate::thread_summary::{SummaryCancel, SummaryError, SummaryRequest, summarize_thread};

use super::{Inbox, InboxWindow, Live, MESSAGE_PAD_PX, ReaderColumns, Theme, accounts};

#[derive(Default)]
pub(super) struct View {
    card: Option<Card>,
    related: Option<RelatedThread>,
    generation: u64,
    pub(super) scroll_to_card: bool,
    /// Paint state retained while the reader is leaving the screen.
    pub(super) painted: Option<Rc<Frame>>,
}

#[derive(Clone)]
struct RelatedThread {
    thread: ThreadId,
    opened: bool,
}

struct Card {
    thread: ThreadId,
    focus: FocusHandle,
    buttons: HashMap<Control, FocusHandle>,
    saved: Option<Rc<ThreadSummaryStatus>>,
    pending: Option<SummaryCancel>,
    error: Option<SummaryError>,
}

impl Drop for Card {
    fn drop(&mut self) {
        if let Some(cancel) = &self.pending {
            cancel.cancel();
        }
    }
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub(super) enum Control {
    Close,
    Cancel,
    Regenerate,
    Back,
    Citation(usize, usize),
}

pub(super) enum Frame {
    Summary {
        focus: FocusHandle,
        buttons: HashMap<Control, FocusHandle>,
        saved: Option<Rc<ThreadSummaryStatus>>,
        pending: bool,
        error: Option<SummaryError>,
    },
    Back(FocusHandle),
}

impl View {
    pub(super) fn frame(&mut self, thread: &str, cx: &mut App) -> Option<Frame> {
        let card = self.card.as_mut()?;
        let mut button = |control| {
            card.buttons
                .entry(control)
                .or_insert_with(|| cx.focus_handle().tab_stop(true))
                .clone()
        };
        if card.thread.as_str() == thread {
            button(Control::Close);
            button(if card.pending.is_some() {
                Control::Cancel
            } else {
                Control::Regenerate
            });
            if let Some(saved) = &card.saved {
                let summary = &saved.cached.summary;
                for (row, text) in summary
                    .bullets
                    .iter()
                    .chain(summary.background.iter())
                    .enumerate()
                {
                    for column in 0..text.citations.len() {
                        button(Control::Citation(row, column));
                    }
                }
            }
            Some(Frame::Summary {
                focus: card.focus.clone(),
                buttons: card.buttons.clone(),
                saved: card.saved.clone(),
                pending: card.pending.is_some(),
                error: card.error,
            })
        } else if self
            .related
            .as_ref()
            .is_some_and(|related| related.opened && related.thread.as_str() == thread)
        {
            Some(Frame::Back(button(Control::Back)))
        } else {
            None
        }
    }

    /// Keep the source summary while viewing a related citation.
    pub(super) fn thread_opened(&mut self, thread: &str) -> bool {
        if self
            .card
            .as_ref()
            .is_some_and(|card| card.thread.as_str() == thread)
        {
            // The source may refresh while a citation's target is still loading.
            return self.related.take_if(|related| related.opened).is_some();
        }
        if let Some(related) = self
            .related
            .as_mut()
            .filter(|related| related.thread.as_str() == thread)
        {
            related.opened = true;
        } else {
            self.card = None;
            self.related = None;
            self.scroll_to_card = false;
        }
        false
    }
}

impl Inbox {
    pub(super) fn toggle_summary(&mut self, cx: &mut Context<Self>) {
        if self.session.pane != Pane::Conversation
            || self.session.agent_focused
            || self.all_inboxes.is_some()
            || self.session.overlay != Overlay::None
        {
            return;
        }
        let Some(thread) = self
            .open_thread
            .as_ref()
            .filter(|thread| self.session.cursor_id.as_ref() == Some(thread))
        else {
            self.session
                .show_toast("Open a conversation to summarize it", false);
            return;
        };
        if self
            .summary
            .card
            .as_ref()
            .is_some_and(|card| card.thread.as_str() == thread)
        {
            self.summary.card = None;
            self.summary.related = None;
            self.summary.scroll_to_card = false;
        } else {
            let focus = cx.focus_handle().tab_stop(true);
            self.summary.card = Some(Card {
                thread: ThreadId::new(thread.clone()),
                focus: focus.clone(),
                buttons: HashMap::new(),
                saved: None,
                pending: None,
                error: None,
            });
            self.summary.related = None;
            self.scroll_to_summary();
            self.run_summary(false, cx);
            // The card will have registered its focus handle by the next frame.
            if let Some(handle) = cx.try_global::<InboxWindow>().map(|window| window.0) {
                let entity = cx.entity();
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, _| {
                        window.on_next_frame(move |window, cx| {
                            let inbox = entity.read(cx);
                            if accounts::active_inbox(window, cx).as_ref() == Some(&entity)
                                && inbox.session.pane == Pane::Conversation
                                && inbox.open_thread == inbox.session.cursor_id
                                && inbox
                                    .summary
                                    .card
                                    .as_ref()
                                    .is_some_and(|card| card.focus == focus)
                            {
                                window.focus(&focus, cx);
                            }
                        });
                    });
                });
            }
        }
        cx.notify();
    }

    pub(super) fn scroll_to_summary(&mut self) {
        self.reader_took_over(false);
        self.motion.conv_glide = None;
        self.summary.scroll_to_card = true;
    }

    fn run_summary(&mut self, refresh: bool, cx: &mut Context<Self>) {
        let Some(card) = self.summary.card.as_mut().filter(|card| {
            card.pending.is_none()
                && self.open_thread.as_deref() == Some(card.thread.as_str())
                && self.open_thread == self.session.cursor_id
        }) else {
            return;
        };
        self.summary.generation += 1;
        let generation = self.summary.generation;
        let conversation_revision = self.conversation_revision;
        let cancel = SummaryCancel::default();
        card.pending = Some(cancel.clone());
        card.error = None;
        let request = SummaryRequest {
            account: AccountId::new(self.account_id.as_str()),
            thread: card.thread.clone(),
            refresh,
            cancel,
        };
        let store = self.store.summaries();
        cx.spawn(async move |this, cx| {
            let cached = if refresh {
                Ok(None)
            } else {
                let account = request.account.clone();
                let thread = request.thread.clone();
                store
                    .status(account, thread)
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .ok_or(SummaryError::Storage)
            };
            let result = match cached {
                Ok(Some(saved)) => Ok(saved),
                Ok(None) => summarize_thread(store, request)
                    .await
                    .unwrap_or(Err(SummaryError::Storage))
                    .map(|cached| ThreadSummaryStatus {
                        cached,
                        stale: false,
                    }),
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |inbox, cx| {
                if inbox.summary.generation != generation {
                    return;
                }
                let Some(card) = inbox
                    .summary
                    .card
                    .as_mut()
                    .filter(|card| card.pending.is_some())
                else {
                    return;
                };
                card.pending = None;
                match result {
                    Ok(saved) => {
                        card.saved = Some(Rc::new(saved));
                        if inbox.conversation_revision != conversation_revision {
                            inbox.refresh_summary_status(cx);
                        }
                    }
                    Err(error) => {
                        if error == SummaryError::Purged {
                            card.saved = None;
                        } else if error == SummaryError::ContextChanged
                            && let Some(saved) = &mut card.saved
                        {
                            Rc::make_mut(saved).stale = true;
                        }
                        card.error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn refresh_summary_status(&mut self, cx: &mut Context<Self>) {
        let Some(card) = self
            .summary
            .card
            .as_ref()
            .filter(|card| card.saved.is_some() && card.pending.is_none())
        else {
            return;
        };
        if self.open_thread.as_deref() != Some(card.thread.as_str()) {
            return;
        }
        let generation = self.summary.generation;
        let account = AccountId::new(self.account_id.as_str());
        let thread = card.thread.clone();
        let read = self.store.summaries().status(account, thread);
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(saved)) = read.await {
                let _ = this.update(cx, |inbox, cx| {
                    if inbox.summary.generation == generation
                        && let Some(card) = inbox.summary.card.as_mut()
                    {
                        card.saved = saved.map(Rc::new);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn return_from_summary_source(
        &mut self,
        held: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.session.agent_focused
            || self.summary.related.as_ref().is_none_or(|related| {
                !related.opened || self.open_thread.as_deref() != Some(related.thread.as_str())
            })
        {
            return false;
        }
        if !held {
            self.open_summary_source(None, window, cx);
        }
        true
    }

    fn open_summary_source(
        &mut self,
        citation: Option<SummaryCitation>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(card) = &self.summary.card else {
            return;
        };
        let source = card.thread.clone();
        let displayed = self.open_thread.as_deref();
        let current = match &citation {
            Some(citation) => {
                displayed == Some(source.as_str())
                    && card.saved.as_ref().is_some_and(|saved| {
                        let summary = &saved.cached.summary;
                        summary
                            .bullets
                            .iter()
                            .chain(summary.background.iter())
                            .any(|text| text.citations.contains(citation))
                    })
            }
            None => self.summary.related.as_ref().is_some_and(|related| {
                related.opened && displayed == Some(related.thread.as_str())
            }),
        };
        if !current || self.open_thread != self.session.cursor_id {
            return;
        }
        let generation = self.summary.generation;
        let account = self.account_id.clone();
        let folder = self.session.folder.clone();
        let before = self.before_step();
        let store = self.store.clone();
        cx.spawn_in(window, async move |this, cx| {
            let resolved = match citation {
                Some(citation) => {
                    let id = citation.message_id.as_str().to_owned();
                    store
                        .resolve_mail_citations(
                            account.clone(),
                            vec![MailCitation::Message(id.clone())],
                        )
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .and_then(|mut targets| targets.pop())
                        .map(|(_, thread)| (thread, Some(id)))
                }
                None => Some((super::ThreadId(source.as_str().to_owned()), None)),
            };
            let location = match &resolved {
                Some((thread, _)) => store
                    .locate_cited_thread(account.clone(), thread.clone(), folder)
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .flatten(),
                None => None,
            };
            let _ = this.update_in(cx, |inbox, window, cx| {
                if inbox.account_id != account
                    || inbox.summary.generation != generation
                    || inbox.summary.card.is_none()
                    || inbox.before_step() != before
                    || accounts::active_inbox(window, cx).as_ref() != Some(&cx.entity())
                {
                    return;
                }
                if let Some((thread, message)) = resolved {
                    let previous_related = inbox.summary.related.clone();
                    if thread.as_str() != source.as_str() {
                        inbox.summary.related = Some(RelatedThread {
                            thread: ThreadId::new(thread.as_str()),
                            opened: false,
                        });
                    }
                    if !inbox.open_citation_thread(thread, message, location, window, cx) {
                        inbox.summary.related = previous_related;
                    }
                } else {
                    inbox
                        .session
                        .show_toast("That citation is no longer available", false);
                    window.focus(&inbox.focus, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

pub(super) fn render(
    frame: &Frame,
    theme: &Theme,
    columns: ReaderColumns,
    live: Live,
    window: &Window,
    cx: &mut Context<Inbox>,
) -> AnyElement {
    let inbox = cx.entity();
    let panel = div()
        .ml(px(columns.card.inset + MESSAGE_PAD_PX))
        .w(px(columns.card.width))
        .max_w_full()
        .p(px(12.))
        .mb(px(6.))
        .border_1()
        .border_color(rgb(theme.border))
        .rounded(px(5.))
        .bg(rgb(theme.surface))
        .text_size(px(theme.ui_px))
        .text_color(rgb(theme.foreground))
        .flex()
        .flex_col()
        .gap(px(8.));
    let Frame::Summary {
        focus,
        buttons,
        saved,
        pending,
        error,
    } = frame
    else {
        let Frame::Back(focus) = frame else {
            unreachable!()
        };
        return panel
            .child(button(
                "Back to summary · Backspace",
                focus,
                theme,
                window,
                live,
                &inbox,
                |inbox, window, cx| {
                    inbox.open_summary_source(None, window, cx);
                },
            ))
            .into_any_element();
    };
    let header = saved.as_ref().map_or_else(
        || "AI summary".to_owned(),
        |saved| {
            let cached = &saved.cached;
            let time =
                crate::present::activity_time(crate::present::now_unix(), cached.generated_unix);
            let stale = if saved.stale { " · Stale" } else { "" };
            format!("AI summary · {} · {time}{stale}", cached.harness_id)
        },
    );
    let focus_color = if live.0 && focus.is_focused(window) {
        theme.accent
    } else {
        theme.border
    };
    let panel = panel
        .id(if live.0 {
            "thread-summary"
        } else {
            "passive-thread-summary"
        })
        .border_color(rgb(focus_color))
        .when(live.0, |panel| {
            panel.track_focus(focus).on_key_down(cx.listener(
                |inbox, event: &gpui::KeyDownEvent, window, cx| {
                    let key = &event.keystroke;
                    if key.key == "tab"
                        && !key.modifiers.control
                        && !key.modifiers.alt
                        && !key.modifiers.platform
                    {
                        if key.modifiers.shift {
                            window.focus_prev(cx);
                        } else {
                            window.focus_next(cx);
                        }
                    } else if key.modifiers == gpui::Modifiers::default()
                        && matches!(key.key.as_str(), "escape" | "r")
                    {
                        if !event.is_held {
                            if key.key == "escape" {
                                inbox.toggle_summary(cx);
                                window.focus(&inbox.focus, cx);
                            } else {
                                inbox.run_summary(true, cx);
                            }
                        }
                    } else {
                        if super::key_from(key).is_some() {
                            window.focus(&inbox.focus, cx);
                        }
                        return;
                    }
                    cx.stop_propagation();
                },
            ))
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .child(div().text_color(rgb(theme.dimmed)).child(header))
                .child(
                    div()
                        .flex()
                        .gap(px(6.))
                        .child(if *pending {
                            button(
                                "Cancel",
                                &buttons[&Control::Cancel],
                                theme,
                                window,
                                live,
                                &inbox,
                                |inbox, window, cx| {
                                    if let Some(card) = &mut inbox.summary.card
                                        && card.pending.as_ref().is_some_and(SummaryCancel::cancel)
                                    {
                                        card.pending = None;
                                        inbox.summary.generation += 1;
                                        if card.saved.is_none() {
                                            card.error =
                                                Some(SummaryError::Runner(AiError::Cancelled));
                                        }
                                        window.focus(&card.focus, cx);
                                        cx.notify();
                                    }
                                },
                            )
                        } else {
                            button(
                                if saved.is_some() {
                                    "Regenerate"
                                } else {
                                    "Retry"
                                },
                                &buttons[&Control::Regenerate],
                                theme,
                                window,
                                live,
                                &inbox,
                                |inbox, window, cx| {
                                    if let Some(card) = &inbox.summary.card {
                                        window.focus(&card.focus, cx);
                                    }
                                    inbox.run_summary(true, cx);
                                },
                            )
                        })
                        .child(button(
                            "Collapse",
                            &buttons[&Control::Close],
                            theme,
                            window,
                            live,
                            &inbox,
                            |inbox, window, cx| {
                                inbox.toggle_summary(cx);
                                window.focus(&inbox.focus, cx);
                            },
                        )),
                ),
        )
        .children(pending.then(|| {
            div()
                .text_color(rgb(theme.dimmed))
                .child("Summarizing conversation…")
        }))
        .children(
            error
                .as_ref()
                .map(|error| div().text_color(rgb(theme.dimmed)).child(error.to_string())),
        );
    let Some(saved) = saved else {
        return panel.into_any_element();
    };
    let summary = &saved.cached.summary;
    let cited = |(row, text): (usize, &CitedSummaryText)| {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(5.))
            .child(div().max_w_full().min_w_0().child(text.text.clone()))
            .children(
                text.citations
                    .is_empty()
                    .then(|| div().text_color(rgb(theme.dimmed)).child("Uncited")),
            )
            .children(text.citations.iter().enumerate().map(|(column, citation)| {
                let target = citation.clone();
                button(
                    citation.citation_key.clone(),
                    &buttons[&Control::Citation(row, column)],
                    theme,
                    window,
                    live,
                    &inbox,
                    move |inbox, window, cx| {
                        inbox.open_summary_source(Some(target.clone()), window, cx)
                    },
                )
            }))
    };
    panel
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(summary.headline.clone()),
        )
        .children(summary.bullets.iter().enumerate().map(cited))
        .children(section(
            "Open questions",
            summary.open_questions.iter().cloned(),
        ))
        .children(section(
            "Action items",
            summary
                .action_items
                .iter()
                .map(|item| match &item.owner_guess {
                    Some(owner) => format!("{} · Possible owner: {owner}", item.text),
                    None => item.text.clone(),
                }),
        ))
        .children(summary.background.as_ref().map(|text| {
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(
                    div()
                        .text_color(rgb(theme.dimmed))
                        .child("Earlier related mail"),
                )
                .child(cited((summary.bullets.len(), text)))
        }))
        .into_any_element()
}

fn section(label: &'static str, mut lines: impl Iterator<Item = String>) -> Option<gpui::Div> {
    let first = lines.next()?;
    Some(
        div()
            .flex()
            .flex_col()
            .gap(px(3.))
            .child(div().font_weight(FontWeight::MEDIUM).child(label))
            .children(
                std::iter::once(first)
                    .chain(lines)
                    .map(|line| div().child(line)),
            ),
    )
}

fn button(
    label: impl Into<gpui::SharedString>,
    focus: &FocusHandle,
    theme: &Theme,
    window: &Window,
    live: Live,
    inbox: &Entity<Inbox>,
    run: impl Fn(&mut Inbox, &mut Window, &mut Context<Inbox>) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(ElementId::from(focus))
        .border_1()
        .border_color(rgb(if live.0 && focus.is_focused(window) {
            theme.accent
        } else {
            theme.border
        }))
        .rounded(px(3.))
        .px(px(5.))
        .py(px(1.))
        .text_color(rgb(theme.accent))
        .text_size(px(theme.ui_px - 1.))
        .when(live.0, |button| {
            let click = inbox.clone();
            let key = inbox.clone();
            let run = Rc::new(run);
            let click_run = run.clone();
            button
                .track_focus(focus)
                .cursor_pointer()
                .on_click(move |_, window, cx| {
                    click.update(cx, |inbox, cx| click_run(inbox, window, cx))
                })
                .on_key_down(move |event, window, cx| {
                    if !event.is_held
                        && event.keystroke.modifiers == gpui::Modifiers::default()
                        && matches!(event.keystroke.key.as_str(), "enter" | "return" | "o")
                    {
                        key.update(cx, |inbox, cx| run(inbox, window, cx));
                        cx.stop_propagation();
                    }
                })
        })
        .child(label.into())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use fell_api::MessageId;
    use fell_api::ai::{CachedThreadSummary, ThreadSummary};
    use gpui::{AnyWindowHandle, TestAppContext, WindowHandle};

    use super::*;

    fn reader() -> (TestAppContext, WindowHandle<Inbox>) {
        let (mut app, window) = crate::view::tests::pending_inbox_with_live_store();
        let seed = window
            .update(&mut app, |inbox, window, cx| {
                inbox.account_id = crate::fixtures::fixture_account().id;
                inbox.session.pane = Pane::Conversation;
                window.focus(&inbox.focus, cx);
                cx.set_global(InboxWindow(window.window_handle()));
                cx.notify();
                inbox.store.seed_citation_mail()
            })
            .unwrap();
        futures::executor::block_on(seed).unwrap().unwrap();
        (app, window)
    }

    fn draw(app: &mut TestAppContext, window: WindowHandle<Inbox>) {
        let handle: AnyWindowHandle = window.into();
        handle
            .update(app, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
    }

    fn wait_until(
        app: &mut TestAppContext,
        window: WindowHandle<Inbox>,
        ready: impl Fn(&Inbox) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            app.run_until_parked();
            if window.update(app, |inbox, _, _| ready(inbox)).unwrap() {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "summary reader state did not update"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn opening_a_summary_shows_progress_then_refuses_without_consent() {
        let (mut app, window) = reader();
        window
            .update(&mut app, |inbox, _, cx| {
                inbox.toggle_summary(cx);
                assert!(inbox.summary.card.as_ref().unwrap().pending.is_some());
            })
            .unwrap();
        wait_until(&mut app, window, |inbox| {
            inbox
                .summary
                .card
                .as_ref()
                .is_some_and(|card| card.error == Some(SummaryError::Disabled))
        });
        draw(&mut app, window);
        let handle: AnyWindowHandle = window.into();
        window
            .update(&mut app, |inbox, window, cx| {
                let card = inbox.summary.card.as_ref().unwrap();
                assert!(card.pending.is_none());
                assert!(card.saved.is_none());
                window.focus(&card.focus, cx);
            })
            .unwrap();
        app.simulate_keystrokes(handle, "escape");
        assert!(
            window
                .update(&mut app, |inbox, _, _| inbox.summary.card.is_none())
                .unwrap()
        );

        window
            .update(&mut app, |inbox, _, cx| {
                inbox.toggle_summary(cx);
                let cancel = inbox
                    .summary
                    .card
                    .as_ref()
                    .unwrap()
                    .pending
                    .clone()
                    .unwrap();
                inbox.toggle_summary(cx);
                assert!(cancel.is_cancelled());
            })
            .unwrap();
    }

    #[test]
    fn opening_a_summary_scrolls_past_the_agent_note() {
        let (mut app, window) = reader();
        app.simulate_window_resize(window.into(), gpui::size(px(840.), px(215.)));
        window
            .update(&mut app, |inbox, _, cx| {
                inbox.motion.motion = crate::motion::Motion::new(false);
                let mut note = super::super::agent_notes::tests::note(1, true);
                note.summary = "A line of notes for this conversation.\n".repeat(12);
                inbox
                    .session
                    .agent_notes
                    .update(inbox.open_thread.clone(), vec![note]);
                cx.notify();
            })
            .unwrap();
        draw(&mut app, window);
        window
            .update(&mut app, |inbox, _, cx| {
                let scroll = &inbox.conv_scroll;
                assert_eq!(inbox.conv_message_start, 1);
                assert_eq!(scroll.offset().y, px(0.));
                assert!(scroll.bounds_for_item(0).unwrap().bottom() > scroll.bounds().bottom());
                inbox.toggle_summary(cx);
            })
            .unwrap();
        draw(&mut app, window);
        window
            .update(&mut app, |inbox, _, _| {
                let scroll = &inbox.conv_scroll;
                assert_eq!(inbox.conv_message_start, 2);
                let (item, top) = scroll.logical_scroll_top();
                assert_eq!(item, 1);
                assert!(top.abs() <= px(1.));
            })
            .unwrap();
    }

    #[test]
    fn the_outgoing_reader_keeps_the_painted_summary_height() {
        let (mut app, window) = reader();
        app.simulate_window_resize(window.into(), gpui::size(px(760.), px(300.)));
        window
            .update(&mut app, |inbox, _, cx| inbox.toggle_summary(cx))
            .unwrap();
        wait_until(&mut app, window, |inbox| {
            inbox
                .summary
                .card
                .as_ref()
                .is_some_and(|card| card.error == Some(SummaryError::Disabled))
        });
        draw(&mut app, window);
        let height = window
            .update(&mut app, |inbox, _, cx| {
                assert_eq!(inbox.conv_message_start, 1);
                let height = inbox.conv_scroll.bounds_for_item(0).unwrap().size.height;
                assert!(height > px(0.));
                inbox.session.pane = Pane::List;
                cx.notify();
                height
            })
            .unwrap();
        draw(&mut app, window);
        window
            .update(&mut app, |inbox, _, _| {
                assert!(
                    inbox
                        .motion
                        .pane_swap((true, false), inbox.frame_now)
                        .is_some()
                );
                assert_eq!(inbox.conv_message_start, 1);
                assert_eq!(
                    inbox.conv_scroll.bounds_for_item(0).unwrap().size.height,
                    height
                );
            })
            .unwrap();
    }

    #[test]
    fn refreshing_the_source_does_not_consume_a_pending_citation_return() {
        let (mut app, window) = reader();
        window
            .update(&mut app, |inbox, _, cx| {
                inbox.toggle_summary(cx);
                let source = inbox.open_thread.clone().unwrap();
                let target = "earlier-mail";
                inbox.summary.scroll_to_card = false;
                inbox.summary.related = Some(RelatedThread {
                    thread: ThreadId::new(target),
                    opened: false,
                });

                // A refresh can arrive before the citation's folder and thread load.
                inbox.mark_open(source.clone(), None);
                assert!(inbox.summary.related.is_some());
                assert!(!inbox.summary.scroll_to_card);

                inbox.mark_open(target.into(), None);
                assert!(inbox.summary.card.is_some());
                assert!(matches!(
                    inbox.summary.frame(target, cx),
                    Some(Frame::Back(_))
                ));

                // The reader may clear the old messages while loading the source again.
                inbox.clear_open_message();
                inbox.mark_open(source, None);
                assert!(inbox.summary.related.is_none());
                assert!(inbox.summary.scroll_to_card);
                assert!(inbox.summary.card.is_some());
            })
            .unwrap();
    }

    #[test]
    fn a_stale_summary_can_open_earlier_mail_and_return_to_its_thread() {
        let (mut app, window) = reader();
        let handle: AnyWindowHandle = window.into();
        let message = "pier-lanterns@fell.test";
        let resolved = window
            .update(&mut app, |inbox, _, _| {
                inbox.store.resolve_mail_citations(
                    inbox.account_id.clone(),
                    vec![MailCitation::Message(message.into())],
                )
            })
            .unwrap();
        let related = futures::executor::block_on(resolved)
            .unwrap()
            .unwrap()
            .remove(0)
            .1;
        let (source, mut source_row) = window
            .update(&mut app, |inbox, window, cx| {
                let source = ThreadId::new(inbox.open_thread.as_deref().unwrap());
                assert_ne!(source.as_str(), related.as_str());
                let source_row = inbox.session.cursor_thread().unwrap().clone();
                let focus = cx.focus_handle().tab_stop(true);
                inbox.summary.card = Some(Card {
                    thread: source.clone(),
                    focus: focus.clone(),
                    buttons: HashMap::new(),
                    saved: Some(Rc::new(ThreadSummaryStatus {
                        stale: true,
                        cached: CachedThreadSummary {
                            harness_id: "goose".into(),
                            context_hash: [7; 32],
                            generated_unix: 1,
                            summary: ThreadSummary {
                                headline: "Review delivery plans".into(),
                                bullets: Vec::new(),
                                open_questions: Vec::new(),
                                action_items: Vec::new(),
                                background: Some(CitedSummaryText {
                                    text: "The earlier conversation mentioned lanterns.".into(),
                                    citations: vec![SummaryCitation {
                                        citation_key: "m1".into(),
                                        message_id: MessageId::new(message),
                                        thread_id: ThreadId::new(related.as_str()),
                                    }],
                                }),
                            },
                        },
                    })),
                    pending: None,
                    error: None,
                });
                window.focus(&focus, cx);
                cx.notify();
                (source, source_row)
            })
            .unwrap();
        draw(&mut app, window);
        app.simulate_keystrokes(handle, "tab tab tab");
        window
            .update(&mut app, |inbox, window, cx| {
                let card = inbox.summary.card.as_ref().unwrap();
                assert!(card.saved.as_ref().unwrap().stale);
                assert_eq!(inbox.conv_message_start, 1);
                assert_eq!(
                    inbox.conv_scroll.children_count(),
                    inbox.session.messages.len() + inbox.conv_message_start
                );
                assert_eq!(
                    window.focused(cx).as_ref(),
                    card.buttons.get(&Control::Citation(0, 0))
                );
            })
            .unwrap();
        app.simulate_keystrokes(handle, "enter");
        wait_until(&mut app, window, |inbox| {
            inbox.open_thread.as_deref() == Some(related.as_str())
                && inbox
                    .session
                    .messages
                    .get(inbox.session.message_cursor)
                    .is_some_and(|row| row.id == message)
        });
        // Returning to an already-read row on the current list must issue
        // its own reader request, even when no read flag change follows.
        source_row.unread = false;
        window
            .update(&mut app, |inbox, _, cx| {
                if let Some(row) = inbox
                    .session
                    .threads
                    .iter_mut()
                    .find(|row| row.id == source_row.id)
                {
                    row.unread = false;
                } else {
                    inbox.session.threads.push(source_row);
                }
                cx.notify();
            })
            .unwrap();
        draw(&mut app, window);
        app.simulate_keystrokes(handle, "backspace");
        wait_until(&mut app, window, |inbox| {
            inbox.open_thread.as_deref() == Some(source.as_str()) && inbox.summary.related.is_none()
        });
    }
}
