//! Store dispatch and drawing for the inbox's search mode.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use fell_core::{Error, MessageId, SearchPreview, Store, ThreadPreview};
use gpui::HighlightStyle;

use super::*;
use crate::model::search::{CompletionField, MatchLanding, Search, SearchReply, Suggestion};
use crate::recipient_menu::{self, Menu};
use crate::ui_scale::space;

const PREVIEW_BATCH: usize = 32;
const SUGGESTION_LIMIT: usize = 4;
const QUERY_DELAY: Duration = Duration::from_millis(30);
const SEARCH_SETTLE_DELAY: Duration = Duration::from_millis(220);

struct PreviewRequest {
    thread: ThreadId,
    message: MessageId,
    previous: Option<SearchPreview>,
    related: bool,
}

#[derive(Default)]
pub(super) struct SearchView {
    ready: bool,
    current: Arc<AtomicU64>,
    /// The folder list's scroll while search shows, and the row height it
    /// was scrolled in.
    folder_scroll: Option<(UniformListScrollHandle, f32)>,
    folder_read: Option<ReadIntent>,
    preview_asked: HashMap<MessageId, u64>,
    accepted: Arc<AtomicU64>,
    completion_revision: Arc<AtomicU64>,
    correspondent_menu: Menu,
    correspondent_field: Option<CompletionField>,
    completion_pending: bool,
    accept_pending: bool,
    pub(super) folder_revision: u64,
    pub(super) prefer: Vec<ThreadId>,
    preview_key: Option<PreviewKey>,
    preview_html: HashMap<String, super::web_mail::Frame>,
    preview_revision: u64,
    rows_key: Option<RowsKey>,
    rows_revision: u64,
    rows_previews: u64,
    rows_were_current: bool,
    arrival: Option<motion::Transition>,
    pub(super) reader_action_fade: Option<motion::Transition>,
    settling_reply: Option<SearchReply>,
    pub(super) refresh_open_after_reply: bool,
    quiet_preview: Option<u64>,
    match_line: MatchLineMotion,
    match_frame: MatchLineFrame,
}

#[derive(PartialEq)]
struct PreviewKey {
    conversation: u64,
    subject: String,
    theme: Theme,
    offset: gpui::Pixels,
    columns: ReaderColumns,
    subject_rule: f32,
    syncing: bool,
}

#[derive(PartialEq)]
struct RowsKey {
    generation: u64,
    previews: u64,
    selected: HashSet<String>,
    theme: Theme,
    offset: f32,
    minute: i64,
    rows: crate::density::Rows,
    layout: ThreadRowLayout,
}

/// The results stay in place as the field and feedback change.
pub(super) struct CachedRows(pub(super) gpui::WeakEntity<Inbox>);

impl Render for CachedRows {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.0
            .update(cx, |inbox, cx| {
                let Some(key) = &inbox.search_view.rows_key else {
                    return div().into_any_element();
                };
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(rows(
                        &inbox.theme,
                        inbox.session.threads.len(),
                        key.layout,
                        inbox.list_scroll.clone(),
                        cx,
                    ))
                    .into_any_element()
            })
            .unwrap_or_else(|_| div().into_any_element())
    }
}

/// During field edits, a steady conversation can reuse its laid-out scene.
/// Input guards and the pending shield remain in the outer view.
pub(super) struct CachedPreview(gpui::WeakEntity<Inbox>);

impl CachedPreview {
    pub(super) fn new(inbox: gpui::WeakEntity<Inbox>) -> Self {
        Self(inbox)
    }

    fn frame(inbox: &mut Inbox) -> ConvFrame {
        ConvFrame {
            message_rows: inbox.session.thread_folds.rows(&inbox.session.messages),
            agent_note: inbox.note_view.frame(inbox.frame_now),
            anchor: inbox.hold_landing(),
            frames: inbox.frames.clone(),
            syncing: inbox.pending_bodies.downloading(&inbox.session.sync),
            subject_rule: inbox
                .search_view
                .preview_key
                .as_ref()
                .map_or(0., |key| key.subject_rule),
            subject_rule_scroll: Some(inbox.motion.subject_rule_scroll()),
            // The outer pane owns the shield when the preview is stale.
            preview_current: true,
            match_line: inbox.search_view.match_frame.clone(),
            web: inbox.search_view.preview_html.clone(),
            ..ConvFrame::default()
        }
    }
}

impl Render for CachedPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.0
            .update(cx, |inbox, cx| {
                let Some(columns) = inbox
                    .search_view
                    .preview_key
                    .as_ref()
                    .map(|key| key.columns)
                else {
                    return div().into_any_element();
                };
                let frame = Self::frame(inbox);
                conversation(
                    &inbox.theme,
                    &inbox.session,
                    inbox.shown_subject(),
                    &inbox.motion,
                    inbox.frame_now,
                    Some(inbox.conv_scroll.clone()),
                    columns,
                    Live(false),
                    &frame,
                    window,
                    cx,
                )
                .into_any_element()
            })
            .unwrap_or_else(|_| div().into_any_element())
    }
}

impl SearchView {
    fn retry_preview(&mut self, generation: u64, message: &MessageId) {
        if self.preview_asked.get(message) == Some(&generation) {
            self.preview_asked.remove(message);
            // Let the cached rows schedule the retry on their next paint.
            self.rows_were_current = false;
        }
    }

    pub(super) fn invalidate_row_previews(&mut self) {
        self.rows_previews = self.rows_previews.wrapping_add(1);
    }

    fn correspondent_rows_current(&self, shown: u64) -> bool {
        self.correspondent_menu.is_open()
            && !self.completion_pending
            && self.completion_revision.load(Ordering::Relaxed) == shown
    }

    pub(super) fn animating(&self, now: Instant) -> bool {
        self.arrival
            .as_ref()
            .is_some_and(|arrival| arrival.running(now))
            || self
                .reader_action_fade
                .is_some_and(|fade| fade.running(now))
    }

    pub(super) fn defer_folder_read(&mut self, intent: ReadIntent) {
        self.folder_read = Some(match self.folder_read.take() {
            Some(earlier) => earlier.merge(intent),
            None => intent,
        });
    }

    pub(super) fn take_folder_read(&mut self) -> Option<ReadIntent> {
        self.folder_read.take()
    }
}

impl Inbox {
    pub(super) fn quiet_search_preview(&self) -> bool {
        self.session.search.is_some()
            && self.open_thread.is_some()
            && self.open_thread == self.session.cursor_id
            && self.search_view.quiet_preview == Some(self.session.search_generation)
    }

    pub(super) fn search_match_frame(
        &mut self,
        now: Instant,
        preview_current: bool,
    ) -> MatchLineFrame {
        // The selected search preview and the focused reader share a header.
        // Keep the match line through the handoff from the list.
        let message = self
            .session
            .search
            .as_ref()
            .and_then(|_| self.session.messages.get(self.session.message_cursor));
        let retain = !preview_current
            && self.open_thread == self.session.cursor_id
            && (self.quiet_search_preview()
                || self.search_view.refresh_open_after_reply
                || self
                    .session
                    .search
                    .as_ref()
                    .is_some_and(|search| search.quiet_refresh));
        let line = message
            .filter(|_| preview_current)
            .and_then(|message| MatchLine::for_message(&self.session, message));
        let frame = self.search_view.match_line.update(
            message.map(|message| message.id.as_str()),
            line,
            retain,
            self.motion.motion,
            now,
        );
        self.search_view.match_frame = frame.clone();
        frame
    }

    pub(super) fn settle_search_match(&mut self) {
        self.search_view.match_line.transition = None;
    }

    pub(super) fn search_rows_for(
        &mut self,
        animating: bool,
        list_width: f32,
    ) -> Option<(u64, gpui::ViewElement<gpui::AnyView>)> {
        let search = self.session.search.as_ref().filter(|search| {
            search.editing
                && !animating
                && !self.session.threads.is_empty()
                && self
                    .list_scroll
                    .0
                    .borrow()
                    .deferred_scroll_to_item
                    .is_none()
        });
        let Some((search, generation)) =
            search.and_then(|search| Some((search, search.accepted_generation()?)))
        else {
            self.search_view.rows_key = None;
            return None;
        };
        let key = RowsKey {
            generation,
            previews: self.search_view.rows_previews,
            selected: self.session.highlighted(),
            theme: self.theme.clone(),
            offset: self.list_offset(),
            minute: now_unix() / 60,
            rows: self.rows,
            layout: ThreadRowLayout::new(list_width, 0.0),
        };
        let current = search.results_current();
        // When results become current again, let the list schedule previews
        // for any rows the reader scrolled to while results were stale.
        if self.search_view.rows_key.as_ref() != Some(&key)
            || (current && !self.search_view.rows_were_current)
        {
            self.search_view.rows_key = Some(key);
            self.search_view.rows_revision = self.search_view.rows_revision.wrapping_add(1);
            self.search_view.rows_were_current = current;
        }
        let mut style = div().flex_1().min_h_0();
        Some((
            self.search_view.rows_revision,
            gpui::AnyView::from(self.search_rows.clone()).cached(style.style().clone()),
        ))
    }

    pub(super) fn search_preview_for(
        &mut self,
        panes: (bool, bool),
        animating: bool,
        subject: &str,
        (columns, subject_rule): (ReaderColumns, f32),
        web: &HashMap<String, super::web_mail::Frame>,
    ) -> Option<(u64, gpui::ViewElement<gpui::AnyView>)> {
        if panes != (true, true)
            || animating
            || self.session.pane != Pane::List
            || !self.session.search_editing()
            || self.session.messages.is_empty()
        {
            self.search_view.preview_key = None;
            self.search_view.preview_html.clear();
            return None;
        }
        let key = PreviewKey {
            conversation: self.conversation_revision,
            subject: subject.to_owned(),
            theme: self.theme.clone(),
            offset: self.conv_scroll.offset().y,
            columns,
            subject_rule,
            syncing: self.pending_bodies.downloading(&self.session.sync),
        };
        let html_changed = self.search_view.preview_html.len() != web.len()
            || web.iter().any(|(id, frame)| {
                self.search_view
                    .preview_html
                    .get(id)
                    .is_none_or(|previous| !frame.same_preview(previous))
            });
        if self.search_view.preview_key.as_ref() != Some(&key) || html_changed {
            self.search_view.preview_key = Some(key);
            self.search_view.preview_html = web
                .iter()
                .map(|(id, frame)| (id.clone(), frame.retained()))
                .collect();
            // GPUI reuses a cached scene by element identity during paint.
            // Change that identity in the frame that takes the new state.
            self.search_view.preview_revision = self.search_view.preview_revision.wrapping_add(1);
        }
        let mut box_style = div().flex_1().min_h_0().min_w_0();
        Some((
            self.search_view.preview_revision,
            gpui::AnyView::from(self.search_preview.clone()).cached(box_style.style().clone()),
        ))
    }

    pub(super) fn search_store_ready(&mut self, cx: &mut Context<Self>) {
        self.search_view.ready = true;
        if self.session.search_editing() {
            let accept = self.search_view.accept_pending;
            self.request_search_completion(cx);
            self.search_view.accept_pending = accept && self.search_view.completion_pending;
        }
        if self
            .session
            .search
            .as_ref()
            .is_some_and(|search| search.pending)
        {
            self.request_search(cx);
        }
    }

    pub(super) fn search_edit_key(
        &mut self,
        event: &KeyDownEvent,
        started: Instant,
        cx: &mut Context<Self>,
    ) -> bool {
        let stroke = &event.keystroke;
        // A pane move leaves the field; other Alt chords stay in it and
        // type nothing.
        match key_from(stroke) {
            Some(key) if self.session.pane_move_key(key) => return false,
            Some(KeyId::Alt(_)) => return true,
            _ => {}
        }
        if self.session.overlay == Overlay::None
            && let Some(key) = key_from(stroke)
            && self.correspondent_key(key)
        {
            if let Some(log) = &self.frames {
                log.borrow_mut()
                    .key(started, stroke.unparse(gpui::OperatingSystem::Linux));
            }
            cx.notify();
            return true;
        }
        let text = if key_from(stroke) == Some(KeyId::Ctrl('v')) {
            cx.read_from_clipboard().and_then(|item| item.text())
        } else if !stroke.modifiers.control && !stroke.modifiers.platform && !stroke.modifiers.alt {
            stroke
                .key_char
                .clone()
                .filter(|text| !text.chars().any(char::is_control))
        } else {
            None
        };
        let edit_key = key_from(stroke).filter(|key| {
            matches!(
                key,
                KeyId::Backspace
                    | KeyId::Delete
                    | KeyId::Left
                    | KeyId::Right
                    | KeyId::Home
                    | KeyId::End
                    | KeyId::Up
                    | KeyId::Down
                    | KeyId::Space
                    | KeyId::Ctrl('u')
                    | KeyId::Ctrl('w')
            )
        });
        if text.is_none() && edit_key.is_none() {
            return false;
        }
        if let Some(log) = &self.frames {
            log.borrow_mut()
                .key(started, stroke.unparse(gpui::OperatingSystem::Linux));
        }
        let previous = self.session.search_generation;
        let step = match text {
            Some(text) => self.session.type_search(&text),
            None => self.session.search_key(edit_key.unwrap()),
        };
        // A field edit does not run list navigation, focus, or pane motion.
        self.after_search_step(&step, true, previous, cx);
        cx.notify();
        true
    }

    pub(super) fn after_search_step(
        &mut self,
        step: &Step,
        was_searching: bool,
        previous: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        let searching = self.session.search.is_some();
        let generation = self.session.search_generation;
        let switched = searching != was_searching;
        let cleared = previous != generation
            && self
                .session
                .search
                .as_ref()
                .is_some_and(|search| search.request().is_empty());
        if switched {
            self.search_view.folder_revision = self.search_view.folder_revision.wrapping_add(1);
            self.search_view
                .completion_revision
                .fetch_add(1, Ordering::Relaxed);
            self.search_view.prefer.clear();
            if searching {
                self.search_view.folder_scroll = Some((
                    std::mem::replace(&mut self.list_scroll, UniformListScrollHandle::new()),
                    self.rows.height,
                ));
            } else if let Some((scroll, height)) = self.search_view.folder_scroll.take() {
                // The search list was laid out in the pane as it is now; the
                // stashed folder handle still has the size it had when the
                // search opened, before any resize.
                let viewport = self.list_viewport();
                self.list_scroll = scroll;
                // Density changed during the search: keep the same row at
                // the top of the restored list, within its new end.
                if height != self.rows.height {
                    let offset = restored_offset(
                        self.list_offset(),
                        (height, self.rows.height),
                        self.session.threads.len(),
                        viewport.or_else(|| self.list_viewport()),
                    );
                    self.set_list_offset(offset);
                }
            }
        }
        if switched || cleared {
            self.search_view.arrival = None;
            self.search_view.refresh_open_after_reply = false;
            self.motion.list = None;
            self.motion.list_glide = None;
            self.motion.conv_glide = None;
            self.search_view.preview_asked.clear();
            self.search_view.accepted.store(0, Ordering::Relaxed);
            if searching {
                self.set_list_offset(0.0);
            }
            self.conv_gen.fetch_add(1, Ordering::SeqCst);
            self.clear_open_message();
            if cleared {
                self.settle_pending_bodies();
            }
        }
        if switched || previous != generation {
            self.search_view.settling_reply = None;
            self.search_view
                .current
                .store(generation, Ordering::Relaxed);
        }
        if self
            .session
            .search
            .as_ref()
            .is_some_and(|search| !search.editing)
            && let Some(reply) = self.search_view.settling_reply.take()
        {
            self.show_search_reply(generation, reply, cx);
        }
        if step.search_request && self.search_view.ready {
            self.request_search(cx);
        }
        if previous != generation
            && self.session.search_results_current()
            && std::mem::take(&mut self.search_view.refresh_open_after_reply)
        {
            self.request_messages(true, cx);
        }
        if step.search_completion {
            self.request_search_completion(cx);
        }
        switched || cleared
    }

    pub(super) fn refresh_search(&mut self, cx: &mut Context<Self>) {
        if self.begin_search_refresh() {
            self.request_search(cx);
        }
    }

    pub(super) fn refresh_search_snippet(&mut self, message: MessageId, cx: &mut Context<Self>) {
        let Some(search) = &self.session.search else {
            return;
        };
        let Some(generation) = search.accepted_generation() else {
            return;
        };
        let Some((thread, hit)) = search.hits.iter().find(|(_, hit)| hit.message == message) else {
            return;
        };
        let thread = ThreadId(thread.clone());
        let query = search.effective_query().to_owned();
        let related = hit.related;
        let account = self.account_id.clone();
        let id = message.clone();
        let thread_id = thread.clone();
        let reply = self.store.call_search(move |store| {
            let thread_preview = store
                .thread_previews(&account, std::slice::from_ref(&thread_id))
                .ok()
                .and_then(|mut previews| previews.remove(&thread_id));
            let snippet = thread_preview
                .as_ref()
                .map(|preview| preview.snippet.clone())
                .or_else(|| store.message_snippet(&account, &id).ok().flatten())?;
            let preview = if related {
                Ok(None)
            } else {
                store
                    .search_previews(&account, &query, std::slice::from_ref(&id))
                    .map(|mut previews| previews.remove(&id))
            };
            Some((snippet, preview, thread_preview))
        });
        cx.spawn(async move |this, cx| {
            let reply = reply.await.ok().flatten();
            let _ = this.update(cx, |inbox, cx| {
                let Some((snippet, preview, thread_preview)) = reply else {
                    inbox.search_view.retry_preview(generation, &message);
                    return;
                };
                let search = inbox.session.search.as_ref();
                let current = search.and_then(Search::accepted_generation);
                if current != Some(generation) {
                    inbox.search_view.retry_preview(generation, &message);
                    inbox.refresh_search_snippet(message, cx);
                    return;
                }
                if search
                    .and_then(|search| search.hits.get(thread.as_str()))
                    .is_none_or(|hit| hit.message != message)
                {
                    inbox.search_view.retry_preview(generation, &message);
                    return;
                }
                let excerpt_ready = preview.is_ok();
                let mut changed = inbox.session.set_search_snippet(
                    generation,
                    thread.as_str(),
                    &message,
                    &snippet,
                    preview,
                );
                // A repair can finish ahead of its queued row preview.
                let applied = if let Some(preview) = thread_preview.as_ref()
                    && let Some(row) = inbox
                        .session
                        .threads
                        .iter_mut()
                        .find(|row| row.id == thread.as_str())
                {
                    changed |= row.set_thread_preview(preview, &inbox.session.account_email);
                    excerpt_ready
                } else {
                    false
                };
                if applied {
                    inbox.search_view.preview_asked.insert(message, generation);
                } else {
                    inbox.search_view.retry_preview(generation, &message);
                }
                if changed {
                    inbox.search_view.rows_previews =
                        inbox.search_view.rows_previews.wrapping_add(1);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn begin_search_refresh(&mut self) -> bool {
        if !self.session.refresh_search() {
            return false;
        }
        self.cancel_search_work();
        true
    }

    pub(super) fn cancel_search_work(&self) {
        self.search_view
            .current
            .store(self.session.search_generation, Ordering::Relaxed);
    }

    pub(super) fn action_folder(&mut self, id: &str) -> Option<String> {
        if self.session.search.is_none() {
            return Some(self.session.list_folder.clone());
        }
        let folder = self.session.search_source(id).map(str::to_owned);
        if folder.is_none() && self.session.search_results_current() {
            self.session.show_toast("No folder for this match", true);
        }
        folder
    }

    pub(super) fn remove_search_threads(
        &mut self,
        ids: Vec<String>,
        removal: Removal,
        cx: &mut Context<Self>,
    ) {
        let Some(scopes) = self.session.search_scopes(&ids).filter(|scopes| {
            !matches!(removal, Removal::Purge { .. }) || scopes.len() == ids.len()
        }) else {
            self.session
                .show_toast("No folder for a selected match", true);
            return;
        };
        let account = self.account_id.clone();
        let accepted = self
            .session
            .search
            .as_ref()
            .and_then(Search::accepted_generation);
        self.change_mailbox(
            move |store| match removal {
                Removal::Archive => store.archive_scoped_threads(&account, &scopes),
                Removal::Delete => store.delete_scoped_threads(&account, &scopes),
                Removal::Spam => store.spam_scoped_threads(&account, &scopes),
                Removal::Purge { server_expunge } => store
                    .purge_confirmed_scoped_threads(&account, &scopes, server_expunge)
                    .map(|action| (action, scopes.len())),
            },
            move |inbox, result, _| match result {
                Ok((action, count)) => {
                    if inbox
                        .session
                        .search
                        .as_ref()
                        .is_some_and(|search| search.accepted_generation() == accepted)
                    {
                        inbox.session.picked.clear();
                        inbox.session.visual = false;
                        inbox.session.anchor_id = None;
                    }
                    let role_label =
                        |role| inbox.session.folder_text(inbox.session.roles.name(role));
                    let done = match removal {
                        Removal::Archive => archived_notice(count, ids.len()),
                        Removal::Delete => moved_notice(count, &role_label(FolderRole::Trash)),
                        Removal::Spam if action.kind == fell_core::ActionKind::NotSpam => {
                            moved_notice(count, &role_label(FolderRole::Inbox))
                        }
                        Removal::Spam if count == 1 => "Spam status updated".to_owned(),
                        Removal::Spam => format!("Updated spam status for {count} conversations"),
                        Removal::Purge { .. } => "Removed from Fell".to_owned(),
                    };
                    inbox.session.show_toast(done, false);
                    inbox.send_to_server();
                    Some(ReadIntent {
                        changed: true,
                        ..ReadIntent::default()
                    })
                }
                Err(err) => {
                    let message = if removal == Removal::Archive {
                        archive_failure(&err)
                    } else {
                        err.to_string()
                    };
                    inbox.session.show_toast(message, true);
                    None
                }
            },
            cx,
        );
    }

    pub(super) fn refresh_saved_search_folder(
        &mut self,
        select: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(span) = self.session.saved_folder_span() else {
            return;
        };
        self.search_view.folder_revision = self.search_view.folder_revision.wrapping_add(1);
        let revision = self.search_view.folder_revision;
        let account = self.account_id.clone();
        let folder = self.session.folder.clone();
        let me = self.session.account_email.clone();
        let label_scope = self.session.label_scope.clone();
        let reply = self.store.call_background(move |store| {
            if let Some(label) = label_scope {
                let (page, _) = store.label_page(&account, &label, &span, None)?;
                let rows = present::thread_rows(&page.threads, &me);
                return Ok((rows, page, Vec::new(), select));
            }
            let span = select
                .as_ref()
                .and_then(|id| {
                    store
                        .folder_key_of(&account, &folder, &ThreadId(id.clone()))
                        .ok()
                        .flatten()
                })
                .map_or(span, |key| FolderSpan::Window {
                    first: Some(key.clone()),
                    last: key,
                    before: 100,
                    after: 100,
                });
            let page = store.folder_page(&account, &folder, &span)?;
            let mut rows = present::thread_rows(&page.threads, &me);
            let drafts = if store
                .folder_roles(&account)?
                .is(FolderRole::Drafts, &folder)
            {
                let ids: Vec<_> = page
                    .threads
                    .iter()
                    .map(|row| row.thread_id.clone())
                    .collect();
                let previews = store.synced_draft_previews(&account, &folder, &ids)?;
                present::address_draft_rows(&mut rows, &previews, &me);
                store.unsent_compose_drafts(&account)?
            } else {
                Vec::new()
            };
            Ok::<_, fell_core::Error>((rows, page, drafts, select))
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok((threads, page, drafts, select))) = reply.await else {
                return;
            };
            let _ = this.update(cx, |inbox, cx| {
                if inbox.search_view.folder_revision == revision {
                    inbox.drafts = inbox.live_drafts(drafts, cx);
                    let mut rows = if page.more_before {
                        Vec::new()
                    } else {
                        present::draft_rows(&inbox.drafts)
                    };
                    rows.extend(threads);
                    inbox
                        .session
                        .refresh_saved_folder(rows, &page, select.as_deref());
                }
            });
        })
        .detach();
    }

    pub(super) fn request_search(&mut self, cx: &mut Context<Self>) {
        self.search_view.settling_reply = None;
        let Some(search) = &self.session.search else {
            return;
        };
        let query = search.request().to_owned();
        let me = self.session.account_email.clone();
        let folder = self.session.folder.clone();
        let store = self.store.clone();
        let account = self.account_id.clone();
        let generation = self.session.search_generation;
        let current = Arc::clone(&self.search_view.current);
        let timer = cx.background_executor().timer(QUERY_DELAY);
        cx.spawn(async move |this, cx| {
            timer.await;
            if current.load(Ordering::Relaxed) != generation {
                return;
            }
            let response = store.call_search(move |store| {
                if current.load(Ordering::Relaxed) != generation {
                    return None;
                }
                let start = Instant::now();
                let results = store.search(&account, &query);
                let reply = (current.load(Ordering::Relaxed) == generation).then_some(results);
                let reply = reply.and_then(|results| {
                    let initial = results.as_ref().ok().and_then(|results| {
                        let messages: Vec<_> = results
                            .hits
                            .iter()
                            .take(PREVIEW_BATCH)
                            .filter(|hit| !hit.semantic_only)
                            .map(|hit| hit.message_id.clone())
                            .collect();
                        store
                            .search_previews(
                                &account,
                                results.did_you_mean.as_deref().unwrap_or(&query),
                                &messages,
                            )
                            .ok()
                    });
                    if current.load(Ordering::Relaxed) != generation {
                        return None;
                    }
                    let locations = results
                        .as_ref()
                        .ok()
                        .map(|results| {
                            store
                                .search_locations(
                                    &account,
                                    results.did_you_mean.as_deref().unwrap_or(&query),
                                    &folder,
                                    &results.hits,
                                )
                                .unwrap_or_default()
                        })
                        .unwrap_or_default();
                    if current.load(Ordering::Relaxed) != generation {
                        return None;
                    }
                    let excerpts_loaded = initial.is_some();
                    let mut reply =
                        SearchReply::new(results, initial.unwrap_or_default(), locations, &me);
                    let threads: Vec<_> = reply
                        .rows
                        .iter()
                        .take(PREVIEW_BATCH)
                        .map(|row| ThreadId(row.id.clone()))
                        .collect();
                    if let Ok(mut previews) = store.thread_previews(&account, &threads) {
                        for (row, id) in reply.rows.iter_mut().zip(threads) {
                            if let Some(preview) = previews.remove(&id) {
                                row.set_thread_preview(&preview, &me);
                                if let Some(hit) = reply.hits.get(&row.id)
                                    && (excerpts_loaded || hit.related)
                                {
                                    reply.preloaded_previews.push(hit.message.clone());
                                }
                            }
                        }
                    }
                    (current.load(Ordering::Relaxed) == generation).then_some(reply)
                });
                Some((start, Instant::now(), reply))
            });
            let response = match response.await {
                Ok(Some(response)) => response,
                Ok(None) => return,
                Err(_) => {
                    let now = Instant::now();
                    (
                        now,
                        now,
                        Some(SearchReply::new(
                            Err(Error::Search("Could not search this mailbox".into())),
                            HashMap::new(),
                            HashMap::new(),
                            "",
                        )),
                    )
                }
            };
            let _ = this.update(cx, |inbox, cx| {
                if let Some(log) = &inbox.frames {
                    log.borrow_mut().search_work(response.0, response.1);
                }
                if let Some(reply) = response.2 {
                    inbox.receive_search_reply(generation, reply, cx);
                }
            });
        })
        .detach();
    }

    fn receive_search_reply(
        &mut self,
        generation: u64,
        reply: SearchReply,
        cx: &mut Context<Self>,
    ) {
        if !self.session.defer_search_reply(generation, &reply) {
            self.show_search_reply(generation, reply, cx);
            return;
        }
        // Positive results land immediately. Give an unfinished query time
        // to resolve a transient error or a zero-match prefix.
        self.search_view.settling_reply = Some(reply);
        let timer = cx.background_executor().timer(SEARCH_SETTLE_DELAY);
        cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |inbox, cx| {
                if inbox.session.search_generation == generation
                    && let Some(reply) = inbox.search_view.settling_reply.take()
                {
                    inbox.show_search_reply(generation, reply, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn show_search_reply(
        &mut self,
        generation: u64,
        mut reply: SearchReply,
        cx: &mut Context<Self>,
    ) {
        let log = self.frames.clone();
        FrameLog::event(log.as_ref(), "search_results", || {
            if self.session.search_generation != generation {
                return;
            }
            let old_id = self.session.cursor_id.clone();
            let old_scope = old_id
                .as_ref()
                .and_then(|id| self.session.search.as_ref()?.hits.get(id)?.folder.clone());
            let mailbox_changed = self
                .session
                .search
                .as_ref()
                .is_some_and(Search::mailbox_changed);
            let background_refresh = self
                .session
                .search
                .as_ref()
                .is_some_and(|search| search.quiet_refresh);
            let old_index = self.session.selected_index();
            let regroup_previous = self
                .regroup_to
                .as_ref()
                .and(self.session.cursor_thread())
                .cloned();
            let drawn = regroup_previous.as_ref().map(|_| self.drawn_rows());
            let offset = self.list_offset();
            if self.session.apply_search_reply(generation, &mut reply) {
                if !self.session.search_results_current() {
                    self.search_view.refresh_open_after_reply = false;
                    self.settle_pending_bodies();
                    cx.notify();
                    return;
                }
                let preferred = std::mem::take(&mut self.search_view.prefer);
                if !preferred.is_empty()
                    && let Some(row) = self
                        .session
                        .threads
                        .iter()
                        .find(|row| preferred.iter().any(|id| id.as_str() == row.id))
                {
                    self.session.cursor_id = Some(row.id.clone());
                }
                self.search_view
                    .accepted
                    .store(generation, Ordering::Relaxed);
                self.search_view.preview_asked.clear();
                self.search_view.preview_asked.extend(
                    reply
                        .preloaded_previews
                        .drain(..)
                        .map(|message| (message, generation)),
                );
                let regroup = self.regroup_to.as_ref().is_some_and(|target| {
                    self.session.cursor_id.as_deref() == Some(target.as_str())
                });
                if regroup || old_id == self.session.cursor_id {
                    if let Some((old, new)) = old_index.zip(self.session.selected_index()) {
                        self.set_list_offset(offset + (old as f32 - new as f32) * self.rows.height);
                    }
                } else if old_id.is_none() {
                    self.set_list_offset(0.0);
                    self.search_view.arrival = self
                        .motion
                        .motion
                        .start(motion::QUICK, self.motion.clock.now());
                } else {
                    self.scroll_list_to_cursor();
                }
                if regroup && let Some(drawn) = drawn {
                    self.motion.land_selection(self.session.cursor_id.clone());
                    let now = self.motion.clock.now();
                    self.fade_regroup_selection(regroup_previous, now);
                    self.start_list_shift(drawn, ListChange::Shift, None, false);
                }
                let same_scope = old_id == self.session.cursor_id
                    && self.session.cursor_id == self.open_thread
                    && self
                        .session
                        .cursor_id
                        .as_deref()
                        .and_then(|id| self.session.search_source(id))
                        == old_scope.as_deref();
                let same_preview = !mailbox_changed && same_scope;
                let refresh_open = std::mem::take(&mut self.search_view.refresh_open_after_reply)
                    || self.pending_bodies.after.is_some();
                self.search_view.quiet_preview = (same_scope
                    && (background_refresh || (same_preview && refresh_open)))
                    .then_some(generation);
                if same_preview && self.open_thread.is_some() && !refresh_open {
                    self.refresh_search_matches(cx);
                } else {
                    self.request_messages(true, cx);
                }
                if let Some(edit) = self.session.resume_read_after_search() {
                    self.apply_flags(edit, cx);
                }
                cx.notify();
            }
        });
        // Dropping thousands of previous rows need not delay input.
        if reply.rows.len() > PREVIEW_BATCH || reply.hits.len() > PREVIEW_BATCH {
            cx.background_executor()
                .spawn(async move { drop(reply) })
                .detach();
        }
    }

    fn refresh_search_matches(&mut self, cx: &mut Context<Self>) {
        let Some((search, id)) = self.session.search.as_ref().zip(self.open_thread.clone()) else {
            return;
        };
        let Some(accepted) = search.accepted_generation() else {
            return;
        };
        let query = search.effective_query().to_owned();
        let thread = ThreadId(id.clone());
        let account = self.account_id.clone();
        let current = Arc::clone(&self.search_view.accepted);
        let reply = self.store.call(move |store| {
            (current.load(Ordering::Relaxed) == accepted).then(|| {
                store
                    .search_thread_matches(&account, &query, &thread)
                    .unwrap_or_default()
            })
        });
        cx.spawn(async move |this, cx| {
            let Ok(Some(matches)) = reply.await else {
                return;
            };
            let _ = this.update(cx, |inbox, cx| {
                if inbox.open_thread.as_deref() == Some(&id)
                    && inbox.session.cursor_id.as_deref() == Some(&id)
                    && inbox
                        .session
                        .search
                        .as_ref()
                        .is_some_and(|search| search.accepted_generation() == Some(accepted))
                {
                    let landing = if inbox.quiet_search_preview() {
                        MatchLanding::KeepReader
                    } else {
                        MatchLanding::CurrentMatch
                    };
                    if inbox
                        .session
                        .set_search_matches(accepted, &id, matches, landing)
                    {
                        inbox.land_on_reader();
                    }
                    // The cached scene also depends on matches and quote
                    // folds, even when the thread and scroll have not moved.
                    inbox.conversation_revision = inbox.conversation_revision.wrapping_add(1);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn request_search_completion(&mut self, cx: &mut Context<Self>) {
        let view = &mut self.search_view;
        let latest = Arc::clone(&view.completion_revision);
        let revision = latest.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let next = self
            .session
            .search
            .as_ref()
            .and_then(|search| search.completion_key())
            .cloned();
        let field = next.as_ref().and_then(|(field, prefix)| {
            (field.is_address() && !prefix.is_empty()).then_some(*field)
        });
        let now = Instant::now();
        let motion = self.motion.motion;
        if view.correspondent_field != field {
            view.correspondent_menu.dismiss(motion, now);
            view.correspondent_field = field;
            if let Some(search) = self.session.search.as_mut() {
                search.suggestion_index = 0;
            }
        }
        view.completion_pending = field.is_some();
        view.accept_pending = false;
        let Some((field, prefix)) = next
            .filter(|(field, prefix)| view.ready && (!field.is_address() || !prefix.is_empty()))
        else {
            return;
        };
        let account = self.account_id.clone();
        let store = self.store.clone();
        let excluded = self
            .session
            .search
            .as_ref()
            .map(|search| search.completion_exclusions().clone())
            .unwrap_or_default();
        cx.spawn(async move |this, cx| {
            let address = field.is_address();
            if address {
                cx.background_executor()
                    .timer(recipient_menu::QUERY_DELAY)
                    .await;
                if latest.load(Ordering::Relaxed) != revision {
                    return;
                }
            }
            let current = Arc::clone(&latest);
            let job = move |store: &Store| {
                if current.load(Ordering::Relaxed) == revision {
                    search_suggestions(store, &account, field, &prefix, &excluded)
                } else {
                    Vec::new()
                }
            };
            let mut suggestions = if address {
                let reply = store.call(job);
                let timer = cx
                    .background_executor()
                    .timer(recipient_menu::LOADING_DELAY);
                recipient_menu::wait_for_lookup(reply, timer, || {
                    let _ = this.update(cx, |inbox, cx| {
                        if latest.load(Ordering::Relaxed) == revision
                            && let Some(search) =
                                inbox.session.search.as_ref().filter(|s| s.editing)
                        {
                            inbox.search_view.correspondent_menu.loading(
                                search.suggestion_index,
                                inbox.motion.motion,
                                Instant::now(),
                            );
                            cx.notify();
                        }
                    });
                })
                .await
            } else {
                store.call_search_completion(job).await
            }
            .unwrap_or_default();
            let _ = this.update(cx, |inbox, cx| {
                if inbox
                    .search_view
                    .completion_revision
                    .load(Ordering::Relaxed)
                    == revision
                    && let Some(search) = inbox
                        .session
                        .search
                        .as_mut()
                        .filter(|search| search.editing)
                {
                    let mut accept = false;
                    if address {
                        let rows = suggestions
                            .into_iter()
                            .filter_map(|suggestion| match suggestion {
                                Suggestion::Correspondent(person) => Some(person),
                                Suggestion::Value(_) => None,
                            })
                            .collect();
                        let view = &mut inbox.search_view;
                        let menu = &mut view.correspondent_menu;
                        search.suggestion_index = menu.show(
                            rows,
                            search.suggestion_index,
                            inbox.motion.motion,
                            Instant::now(),
                        );
                        suggestions = menu
                            .rows()
                            .iter()
                            .cloned()
                            .map(Suggestion::Correspondent)
                            .collect();
                        view.completion_pending = false;
                        accept =
                            std::mem::take(&mut view.accept_pending) && !suggestions.is_empty();
                    } else {
                        search.suggestion_index = 0;
                    }
                    search.suggestions = suggestions;
                    if accept {
                        let before = inbox.before_step();
                        let step = inbox.session.accept_search_suggestion();
                        inbox.apply_step(step, before, cx);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn correspondent_key(&mut self, key: KeyId) -> bool {
        let view = &mut self.search_view;
        let now = Instant::now();
        let motion = self.motion.motion;
        if !view.correspondent_menu.is_open() && !view.completion_pending {
            return false;
        }
        match key {
            KeyId::Escape => {
                view.correspondent_menu.dismiss(motion, now);
                view.completion_revision.fetch_add(1, Ordering::Relaxed);
                view.completion_pending = false;
                view.accept_pending = false;
                if let Some(search) = self.session.search.as_mut() {
                    search.suggestions.clear();
                }
            }
            KeyId::Tab | KeyId::Enter if view.completion_pending => view.accept_pending = true,
            KeyId::Tab if view.correspondent_menu.rows().is_empty() => {}
            KeyId::Up | KeyId::Down | KeyId::Ctrl('n' | 'p')
                if !view.completion_pending && !view.correspondent_menu.rows().is_empty() =>
            {
                let from = self.session.search.as_ref().unwrap().suggestion_index;
                self.session.search_key(key);
                let to = self.session.search.as_ref().unwrap().suggestion_index;
                view.correspondent_menu
                    .move_selection(from, to, motion, now);
            }
            _ => return false,
        }
        true
    }

    pub(super) fn search_recipient_popup(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Deferred> {
        let active = self
            .session
            .search
            .as_ref()
            .filter(|search| search.editing)
            .filter(|search| {
                search
                    .completion_key()
                    .is_some_and(|(field, prefix)| field.is_address() && !prefix.is_empty())
            });
        if active.is_none() {
            self.search_view
                .correspondent_menu
                .dismiss(self.motion.motion, Instant::now());
        }
        if self.session.overlay != Overlay::None {
            return None;
        }
        let selected = self
            .session
            .search
            .as_ref()
            .map_or(0, |search| search.suggestion_index);
        let revision = self.search_view.completion_revision.load(Ordering::Relaxed);
        let interactive = active.is_some() && self.search_view.correspondent_rows_current(revision);
        let theme = &self.theme;
        let width = (window.viewport_size().width - px(28.)).min(px(460.));
        let popup = self.search_view.correspondent_menu.popup(
            window,
            selected,
            interactive,
            theme,
            1.,
            |index, row| {
                row.id(("search-recipient", index))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |inbox, _, _, cx| {
                            if !inbox.search_view.correspondent_rows_current(revision) {
                                return;
                            }
                            let before = inbox.before_step();
                            let Some(search) = inbox.session.search.as_mut().filter(|search| {
                                search.editing
                                    && matches!(
                                        search.suggestions.get(index),
                                        Some(Suggestion::Correspondent(_))
                                    )
                            }) else {
                                return;
                            };
                            search.suggestion_index = index;
                            let step = inbox.session.accept_search_suggestion();
                            inbox.apply_step(step, before, cx);
                        }),
                    )
                    .into_any_element()
            },
        )?;
        Some(gpui::deferred(
            div()
                .absolute()
                .left(px(14.))
                .top(px(38.))
                .w(width)
                .child(popup),
        ))
    }

    fn queue_search_previews(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(search) = self
            .session
            .search
            .as_ref()
            .filter(|search| search.results_current())
        else {
            return;
        };
        let Some(generation) = search.accepted_generation() else {
            return;
        };
        let batch: Vec<_> = range
            .filter_map(|index| {
                let row = self.session.threads.get(index)?;
                let hit = search.hits.get(&row.id)?;
                if self
                    .search_view
                    .preview_asked
                    .insert(hit.message.clone(), generation)
                    == Some(generation)
                {
                    return None;
                }
                Some(PreviewRequest {
                    thread: ThreadId(row.id.clone()),
                    message: hit.message.clone(),
                    previous: hit.preview.clone(),
                    related: hit.related,
                })
            })
            .collect();
        if !batch.is_empty() {
            cx.defer_in(window, move |inbox, _, cx| {
                inbox.request_search_previews(generation, batch, cx)
            });
        }
    }

    fn request_search_previews(
        &mut self,
        generation: u64,
        batch: Vec<PreviewRequest>,
        cx: &mut Context<Self>,
    ) {
        let Some(search) = self.session.search.as_ref().filter(|search| {
            search.accepted_generation() == Some(generation) && search.results_current()
        }) else {
            for request in batch {
                self.search_view.retry_preview(generation, &request.message);
            }
            return;
        };
        let query = search.effective_query().to_owned();
        let account = self.account_id.clone();
        let current = Arc::clone(&self.search_view.accepted);
        let batch: Arc<[PreviewRequest]> = batch.into();
        let requests = Arc::clone(&batch);
        let reply = self.store.call_background(move |store| {
            let mut previews = HashMap::new();
            let mut threads = HashMap::new();
            for chunk in requests.chunks(PREVIEW_BATCH) {
                if current.load(Ordering::Relaxed) != generation {
                    return None;
                }
                let ids: Vec<_> = chunk
                    .iter()
                    .filter(|request| !request.related)
                    .map(|request| request.message.clone())
                    .collect();
                if let Ok(mut loaded) = store.search_previews(&account, &query, &ids) {
                    previews.extend(ids.into_iter().map(|id| {
                        let preview = loaded.remove(&id);
                        (id, preview)
                    }));
                }
                let ids: Vec<_> = chunk.iter().map(|request| request.thread.clone()).collect();
                if let Ok(loaded) = store.thread_previews(&account, &ids) {
                    threads.extend(loaded);
                }
            }
            Some((previews, threads))
        });
        cx.spawn(async move |this, cx| {
            let (previews, threads) = reply.await.ok().flatten().unwrap_or_default();
            let _ = this.update(cx, |inbox, cx| {
                inbox.finish_search_previews(generation, &batch, previews, threads, cx);
            });
        })
        .detach();
    }

    fn finish_search_previews(
        &mut self,
        generation: u64,
        batch: &[PreviewRequest],
        mut previews: HashMap<MessageId, Option<SearchPreview>>,
        mut threads: HashMap<ThreadId, ThreadPreview>,
        cx: &mut Context<Self>,
    ) {
        let mut search = self.session.search.as_mut().filter(|search| {
            search.accepted_generation() == Some(generation) && search.results_current()
        });
        let mut changed = false;
        for PreviewRequest {
            thread,
            message,
            previous,
            related,
        } in batch
        {
            let Some(hit) = search
                .as_deref_mut()
                .and_then(|search| search.hits.get_mut(thread.as_str()))
                .filter(|hit| &hit.message == message)
            else {
                self.search_view.retry_preview(generation, message);
                continue;
            };
            let excerpt = previews.remove(message);
            // A repair may already have delivered a newer excerpt.
            let retry_excerpt = !*related && excerpt.is_none() && hit.preview == *previous;
            if let Some(excerpt) = excerpt
                && hit.preview == *previous
                && hit.preview != excerpt
            {
                hit.preview = excerpt;
                changed = true;
            }
            let applied = if let Some(preview) = threads.remove(thread)
                && let Some(row) = self
                    .session
                    .threads
                    .iter_mut()
                    .find(|row| row.id == thread.as_str())
            {
                changed |= row.set_thread_preview(&preview, &self.session.account_email);
                true
            } else {
                false
            };
            if !applied || retry_excerpt {
                self.search_view.retry_preview(generation, message);
            }
        }
        if changed {
            self.search_view.rows_previews = self.search_view.rows_previews.wrapping_add(1);
            cx.notify();
        }
    }
}

fn search_suggestions(
    store: &Store,
    account: &AccountId,
    field: CompletionField,
    prefix: &str,
    excluded: &HashSet<String>,
) -> Vec<Suggestion> {
    if field.is_address() {
        return store
            .correspondent_suggestions_excluding(account, prefix, excluded)
            .unwrap_or_default()
            .into_iter()
            .map(Suggestion::Correspondent)
            .collect();
    }
    match field {
        CompletionField::Mailbox(field) => store
            .search_suggestions(account, field, prefix, SUGGESTION_LIMIT)
            .unwrap_or_default(),
        CompletionField::Values(values) => return fixed_search_suggestions(values, prefix),
    }
    .into_iter()
    .filter(|value| !value.eq_ignore_ascii_case(prefix))
    .map(Suggestion::Value)
    .collect()
}

fn fixed_search_suggestions(values: &[&str], prefix: &str) -> Vec<Suggestion> {
    let prefix = prefix.to_ascii_lowercase();
    values
        .iter()
        .copied()
        .filter(|&value| value.starts_with(&prefix) && value != prefix)
        .map(|value| Suggestion::Value(value.to_owned()))
        .collect()
}

pub(super) fn header(
    theme: &Theme,
    search: &Search,
    session: &crate::model::Session,
    width: f32,
    window: &Window,
    cx: &mut Context<Inbox>,
) -> gpui::Div {
    let font = conversation_line_style(window, theme, px(theme.ui_px));
    let account_color = super::theme::account_detail_color(theme.dimmed, theme.background);
    let account = (session.account_choices.len() > 1)
        .then(|| {
            let (name, _) = super::account_header(&session.account_name, &session.account_email);
            let style = conversation_line_style(window, theme, px(12.));
            super::clip_shaped(
                window,
                &style,
                name,
                (width * 0.31).min(220.),
                FontWeight::NORMAL,
                Some(account_color),
            )
        })
        .flatten();
    let reserved = account
        .as_ref()
        .map_or(0., |line| f32::from(line.width).ceil() + 10.);
    let field_width = (width - 94. - reserved).max(32.);
    let line = shape_ui_line(
        window,
        &font,
        &search.query,
        FontWeight::NORMAL,
        Some(theme.foreground),
    );
    let caret_x = line
        .as_ref()
        .map_or(px(0.), |line| line.x_for_index(search.caret));
    let left = (f32::from(caret_x) - field_width + 7.).max(0.);
    let field = div()
        .relative()
        .flex_1()
        .min_w_0()
        .h(px(23.))
        .overflow_hidden()
        .children(line.map(|line| {
            div()
                .absolute()
                .left(px(-left))
                .child(shaped_text(line, window))
        }))
        .when(search.query.is_empty(), |field| {
            field.child(
                div()
                    .ml(px(7.))
                    .text_color(rgb(theme.dimmed))
                    .child("Search mail"),
            )
        })
        .when(search.editing, |field| {
            field.child(
                div()
                    .absolute()
                    .left(caret_x - px(left))
                    .top(px(3.))
                    .w(px(2.))
                    .h(px(16.))
                    .bg(rgb(theme.accent)),
            )
        });
    div()
        .h(px(44.))
        .px(px(14.))
        .bg(rgb(theme.surface))
        .border_b(px(1.))
        .border_color(rgb(theme.border))
        .flex()
        .items_center()
        .child(
            div()
                .id("search-field")
                .h(px(32.))
                .w_full()
                .px(px(10.))
                .gap(px(10.))
                .rounded_md()
                .flex()
                .items_center()
                .border_1()
                .border_color(rgb(if search.editing {
                    theme.accent
                } else {
                    theme.border
                }))
                .bg(rgb(theme.background))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|inbox, _, window, cx| {
                        window.focus(&inbox.focus, cx);
                        let before = inbox.before_step();
                        let step = inbox.session.perform(Action::Search, inbox.page_rows());
                        inbox.apply_step(step, before, cx);
                    }),
                )
                .child(
                    div()
                        .flex_none()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(theme.accent))
                        .child("/"),
                )
                .child(field)
                .children(account.map(|line| {
                    div()
                        .flex_none()
                        .text_right()
                        .text_size(px(12.))
                        .text_color(rgb(account_color))
                        .child(line.text)
                })),
        )
}

pub(super) fn feedback(
    theme: &Theme,
    search: &Search,
    count: usize,
    cx: &mut Context<Inbox>,
) -> gpui::Div {
    let suggestion = search
        .suggestions
        .get(search.suggestion_index)
        .and_then(|suggestion| match suggestion {
            Suggestion::Value(value) => Some(value),
            Suggestion::Correspondent(_) => None,
        })
        .filter(|_| search.editing && (!search.results_current() || search.correction.is_none()));
    let correction = search.correction.as_ref().filter(|_| {
        search.results_current()
            && !matches!(
                search.suggestions.first(),
                Some(Suggestion::Correspondent(_))
            )
    });
    let show_pending = search.show_pending_feedback();
    let line = if let Some(correction) = correction {
        Some((format!("Did you mean {correction}?"), true))
    } else if let Some(value) = suggestion {
        Some((format!("Complete with {value}"), true))
    } else if show_pending {
        Some(("Searching…".to_owned(), false))
    } else if search.error.is_some() && count > 0 {
        Some(("Showing previous results".to_owned(), false))
    } else if count > 0 {
        Some((
            format!(
                "{count} {}",
                if count == 1 {
                    "conversation"
                } else {
                    "conversations"
                }
            ),
            false,
        ))
    } else {
        None
    };
    div()
        .flex_none()
        .h(px(34.))
        .when(line.is_some(), |row| {
            row.border_b(px(1.)).border_color(rgb(theme.border))
        })
        .children(line.map(|(label, accept)| {
            div()
                .id("search-feedback")
                .h_full()
                .pl(px(THREAD_ROW_LEFT_PAD))
                .pr(px(THREAD_ROW_RIGHT_PAD))
                .gap(px(space::SM))
                .flex()
                .items_center()
                .text_color(rgb(if accept { theme.accent } else { theme.dimmed }))
                .child(div().flex_1().min_w_0().truncate().child(label))
                .when(show_pending && suggestion.is_some(), |row| {
                    row.child(
                        div()
                            .flex_none()
                            .text_color(rgb(theme.dimmed))
                            .child("Searching…"),
                    )
                })
                .when(accept, |row| {
                    row.cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|inbox, _, _, cx| {
                                let before = inbox.before_step();
                                let step = inbox.session.accept_search_suggestion();
                                inbox.apply_step(step, before, cx);
                            }),
                        )
                        .children(
                            suggestion
                                .filter(|_| search.suggestions.len() > 1)
                                .map(|_| {
                                    div()
                                        .flex_none()
                                        .text_color(rgb(theme.dimmed))
                                        .child(format!(
                                            "{} / {}",
                                            search.suggestion_index + 1,
                                            search.suggestions.len()
                                        ))
                                }),
                        )
                        .child(div().flex_none().text_color(rgb(theme.dimmed)).child("Tab"))
                })
        }))
}

pub(super) fn empty_banner(search: &Search) -> Option<Banner> {
    let query = search.query.trim();
    (search.results_current()
        && !query.is_empty()
        && !(search.editing && !search.suggestions.is_empty()))
    .then(|| Banner {
        title: "No mail matches".into(),
        hint: format!("“{}”", present::display_safe(query)),
    })
}

pub(super) fn rows(
    theme: &Theme,
    count: usize,
    layout: ThreadRowLayout,
    scroll: UniformListScrollHandle,
    cx: &mut Context<Inbox>,
) -> gpui::UniformList {
    let entity = cx.entity();
    let theme = theme.clone();
    uniform_list("search-rows", count, move |range, window, app| {
        entity.update(app, |inbox, cx| {
            inbox.queue_search_previews(range.clone(), window, cx);
            let highlighted = inbox.session.highlighted();
            let focus = inbox
                .motion
                .pane_focus(agent_layout::Focus::List, inbox.frame_now);
            range
                .map(|index| {
                    row(
                        &theme,
                        inbox,
                        index,
                        (&highlighted, focus),
                        layout,
                        window,
                        cx,
                    )
                })
                .collect()
        })
    })
    .flex_1()
    .min_h_0()
    .track_scroll(&scroll)
}

/// A folder list's offset after its rows went from `from` to `to` pixels
/// tall while a search showed: the same row stays at the top, and the list
/// never scrolls past its last row in its `viewport`.
fn restored_offset(
    offset: f32,
    (from, to): (f32, f32),
    count: usize,
    viewport: Option<f32>,
) -> f32 {
    viewport.map_or(offset / from * to, |viewport| {
        crate::density::anchored_offset(0.0, offset, (from, to), count, viewport)
    })
}

pub(super) struct RowMatch<'a> {
    pub(super) generation: Option<u64>,
    folder: Option<&'a str>,
    related: bool,
    pub(super) text: Option<RowMatchText<'a>>,
}

pub(super) enum RowMatchText<'a> {
    Subject {
        text: &'a str,
        highlights: Vec<Range<usize>>,
    },
    Snippet(&'a SearchPreview),
}

impl<'a> RowMatchText<'a> {
    fn from_preview(subject: &'a str, preview: &'a SearchPreview) -> Option<Self> {
        if preview.highlights.is_empty() {
            return None;
        }
        // FTS reports its excerpt without a field name. An uncut excerpt
        // must equal the subject. A cut must align with its uncut ends.
        let excerpt = preview.text.trim_end();
        let (core, leading, trailing) = if excerpt == subject {
            (excerpt, false, false)
        } else {
            let head = excerpt.strip_prefix('…');
            let remainder = head.unwrap_or(excerpt);
            let tail = remainder.strip_suffix('…');
            (tail.unwrap_or(remainder), head.is_some(), tail.is_some())
        };
        let offset = match (leading, trailing) {
            (false, false) => (core == subject).then_some(0),
            (false, true) => subject.starts_with(core).then_some(0),
            (true, false) => subject.strip_suffix(core).map(str::len),
            (true, true) => subject.find(core),
        };
        if let Some(offset) = offset {
            let prefix = if leading { '…'.len_utf8() } else { 0 };
            let highlights: Vec<_> = preview
                .highlights
                .iter()
                .filter_map(|range| {
                    let start = range.start.checked_sub(prefix)?;
                    let end = range.end.checked_sub(prefix)?;
                    (start < end && end <= core.len()).then_some(offset + start..offset + end)
                })
                .collect();
            if !highlights.is_empty() {
                return Some(Self::Subject {
                    text: subject,
                    highlights,
                });
            }
        }
        Some(Self::Snippet(preview))
    }
}

pub(super) fn row_context(
    hit: &RowMatch<'_>,
    available: f32,
    shape: impl Fn(&str, f32) -> Option<gpui::ShapedLine>,
) -> Option<gpui::ShapedLine> {
    let room = (available * 0.40).min(144.0).floor();
    let fit = |text: &str| shape(text, room).filter(|line| line.width.ceil() <= px(room));
    let prefix = if hit.related { "Related · " } else { "" };
    hit.folder
        .and_then(|folder| {
            fit_folder_path(
                folder,
                FolderFit::Search,
                |path| fit(&format!("{prefix}{path}")),
                |line| line.text.strip_prefix(prefix).unwrap_or_default(),
            )
        })
        .or_else(|| hit.related.then(|| fit("Related")).flatten())
}

fn row(
    theme: &Theme,
    inbox: &Inbox,
    index: usize,
    (highlighted, focus): (&HashSet<String>, f32),
    layout: ThreadRowLayout,
    window: &Window,
    cx: &mut Context<Inbox>,
) -> gpui::AnyElement {
    let row = &inbox.session.threads[index];
    let mut untitled;
    let row = if row.subject.is_empty() {
        untitled = row.clone();
        untitled.subject = "(No subject)".into();
        &untitled
    } else {
        row
    };
    let search = inbox.session.search.as_ref().unwrap();
    let hit = &search.hits[&row.id];
    let folder = hit
        .folder
        .as_ref()
        .map(|folder| inbox.session.roles.label(folder));
    let matched = RowMatch {
        generation: search.accepted_generation(),
        folder: folder.as_deref(),
        related: hit.related,
        text: hit
            .preview
            .as_ref()
            .and_then(|preview| RowMatchText::from_preview(&row.subject, preview)),
    };
    let selected = highlighted.contains(&row.id);
    let leaving_selection = inbox.motion.leaving_selection(inbox.frame_now);
    let look = RowLook {
        content_only: false,
        selected,
        focus: list_row_focus(
            &row.id,
            selected,
            inbox.session.cursor_id.as_deref(),
            leaving_selection.map(|(id, _)| id),
            focus,
        ),
        marked: inbox.session.picked.contains_key(&row.id),
        fading: leaving_selection
            .filter(|(id, _)| *id == row.id)
            .map(|(_, fill)| fill),
        ghost: false,
        date_slot: None,
        frame: still_frame(row, window),
        previous_labels: None,
        label_scope: None,
        unread_note: inbox.session.agent_notes.unread.contains(&row.id),
        attachment_alpha: 1.0,
        rows: inbox.rows,
    };
    let opacity = motion::lerp(
        motion::ARRIVE_FROM,
        1.,
        motion::progress(inbox.search_view.arrival.as_ref(), inbox.frame_now),
    );
    div()
        .opacity(opacity)
        .child(render_thread_row(
            theme,
            row,
            (index, Some(matched)),
            &look,
            layout,
            window,
            cx,
        ))
        .into_any_element()
}

pub(super) fn highlighted_row_text(
    window: &Window,
    style: &TextStyle,
    matched: &RowMatchText<'_>,
    (theme, ink_focus, color): (&Theme, f32, u32),
    weight: FontWeight,
    room: f32,
) -> Option<gpui::ShapedLine> {
    let mut style = style.clone();
    style.color = rgb(color).into();
    style.font_weight = weight;
    let preview = match matched {
        RowMatchText::Subject { text, highlights } => {
            let weight = FontWeight(weight.0.max(FontWeight::SEMIBOLD.0));
            let highlight = row_highlight(theme, ink_focus, weight);
            return fit_highlighted_excerpt(window, &style, text, highlights, highlight, room)
                .filter(|line| line.width <= px(room));
        }
        RowMatchText::Snippet(preview) => preview,
    };
    let highlight = row_highlight(theme, ink_focus, FontWeight::SEMIBOLD);
    let fit = |text: &str, ranges: &[Range<usize>]| {
        let line = fit_highlighted_excerpt(window, &style, text, ranges, highlight, room)?;
        let visible = if line.text.as_ref() == text {
            text.len()
        } else {
            line.text.trim_end_matches('…').len()
        };
        (line.width <= px(room) && visible > ranges[0].start).then_some(line)
    };
    let (text, ranges) = visible_excerpt(preview);
    fit(&text, &ranges).or_else(|| {
        // A long prefix can fill the snippet slot before the match starts.
        let start = ranges[0].start;
        let ranges: Vec<_> = ranges
            .iter()
            .map(|range| range.start - start..range.end - start)
            .collect();
        fit(&text[start..], &ranges)
    })
}

fn row_highlight(theme: &Theme, ink_focus: f32, weight: FontWeight) -> HighlightStyle {
    let (foreground, background) = theme.search_match;
    let (selected_foreground, selected_background) = theme.selected_search_match;
    HighlightStyle {
        color: Some(rgb(motion::mix(foreground, selected_foreground, ink_focus)).into()),
        background_color: Some(rgb(motion::mix(background, selected_background, ink_focus)).into()),
        font_weight: Some(weight),
        ..HighlightStyle::default()
    }
}

fn fit_highlighted_excerpt(
    window: &Window,
    style: &TextStyle,
    text: &str,
    highlights: &[Range<usize>],
    highlight: HighlightStyle,
    room: f32,
) -> Option<gpui::ShapedLine> {
    let size = style.font_size.to_pixels(window.rem_size());
    let matched = style.clone().highlight(highlight);
    // Measure the actual runs, including the heavier matches, against the inner row.
    fit_shaped_line(text, room, f32::from(size), |candidate| {
        let runs = excerpt_runs(style, &matched, text, candidate, highlights);
        Some(
            window
                .text_system()
                .shape_line(candidate.to_owned().into(), size, &runs, None),
        )
    })
}

fn excerpt_runs(
    style: &TextStyle,
    matched: &TextStyle,
    text: &str,
    candidate: &str,
    highlights: &[Range<usize>],
) -> Vec<gpui::TextRun> {
    let end = if text.starts_with(candidate) {
        candidate.len()
    } else {
        candidate.len() - '…'.len_utf8()
    };
    let mut runs = Vec::new();
    let mut offset = 0;
    for range in highlights.iter().take_while(|range| range.start < end) {
        if range.start > offset {
            runs.push(style.to_run(range.start - offset));
        }
        offset = range.end.min(end);
        runs.push(matched.to_run(offset - range.start));
    }
    if offset < candidate.len() {
        runs.push(style.to_run(candidate.len() - offset));
    }
    runs
}

fn visible_excerpt(preview: &SearchPreview) -> (String, Vec<Range<usize>>) {
    let first = preview.highlights[0].start;
    let Some((start, _)) = preview.text[..first]
        .char_indices()
        .rev()
        .nth(20)
        .filter(|(i, _)| *i > 0)
    else {
        return (preview.text.clone(), preview.highlights.clone());
    };
    let tail = preview.text[start..].trim_start();
    let skipped = preview.text.len() - tail.len();
    let prefix = "…";
    (
        format!("{prefix}{tail}"),
        preview
            .highlights
            .iter()
            .map(|range| range.start - skipped + prefix.len()..range.end - skipped + prefix.len())
            .collect(),
    )
}

#[derive(Clone, PartialEq, Eq)]
struct MatchLine {
    position: usize,
    total: Option<usize>,
    preview: Option<SearchPreview>,
}

impl MatchLine {
    fn for_message(session: &Session, message: &ConvMessage) -> Option<Self> {
        let search = session.search.as_ref()?;
        let primary = search.hits.get(session.cursor_id.as_deref()?)?;
        if primary.related {
            return None;
        }
        let matched = search
            .matches
            .iter()
            .find(|hit| hit.message.0 == message.id);
        let Some(hit) = matched else {
            // The ranked hit is already known when the reader opens. Use
            // its excerpt while the store gathers the full thread count.
            return (primary.message.0 == message.id
                && !search.matches_thread(session.cursor_id.as_deref()))
            .then(|| Self {
                position: 1,
                total: None,
                preview: primary
                    .preview
                    .clone()
                    .filter(|preview| !preview.highlights.is_empty()),
            });
        };
        let position = session.messages[..session.message_cursor]
            .iter()
            .filter(|message| search.matches.iter().any(|hit| hit.message.0 == message.id))
            .count()
            + 1;
        Some(Self {
            position,
            total: Some(search.matches.len()),
            preview: hit
                .preview
                .clone()
                .filter(|preview| !preview.highlights.is_empty()),
        })
    }

    fn render(&self, theme: &Theme, line_height: f32, width: f32, window: &Window) -> gpui::Div {
        let label = self.total.map_or_else(
            || "Match".to_owned(),
            |total| format!("Match {} of {total}", self.position),
        );
        let gap = 9.;
        let excerpt = self.preview.as_ref().and_then(|preview| {
            let mut style = conversation_line_style(window, theme, px(theme.ui_px));
            let size = style.font_size.to_pixels(window.rem_size());
            let label_width = window
                .text_system()
                .layout_line(&label, size, &[style.to_run(label.len())], None)
                .width;
            style.color = rgb(theme.dimmed).into();
            let (text, ranges) = visible_excerpt(preview);
            fit_highlighted_excerpt(
                window,
                &style,
                &text,
                &ranges,
                HighlightStyle {
                    color: Some(rgb(theme.accent).into()),
                    font_weight: Some(FontWeight::SEMIBOLD),
                    ..HighlightStyle::default()
                },
                (width - gap - f32::from(label_width)).max(0.),
            )
        });
        div()
            .flex()
            .items_center()
            .gap(px(gap))
            .line_height(px(line_height))
            .min_w_0()
            .child(div().flex_none().text_color(rgb(theme.accent)).child(label))
            .children(excerpt.map(|line| paint_shaped_text(line, px(line_height), true)))
    }
}

#[derive(Default)]
struct MatchLineMotion {
    message: Option<String>,
    current: Option<MatchLine>,
    outgoing: Option<MatchLine>,
    transition: Option<Transition>,
    from_height: f32,
}

#[derive(Clone, Default)]
pub(super) struct MatchLineFrame {
    message: Option<String>,
    current: Option<MatchLine>,
    outgoing: Option<MatchLine>,
    progress: f32,
    height: f32,
    pub(super) animating: bool,
}

impl MatchLineMotion {
    fn height(&self, progress: f32) -> f32 {
        motion::lerp(
            self.from_height,
            f32::from(self.current.is_some()),
            progress,
        )
    }

    fn update(
        &mut self,
        message: Option<&str>,
        line: Option<MatchLine>,
        retain: bool,
        motion: Motion,
        now: Instant,
    ) -> MatchLineFrame {
        if self.message.as_deref() != message {
            *self = Self {
                message: message.map(str::to_owned),
                current: line,
                ..Self::default()
            };
        } else if !retain && self.current != line {
            self.from_height = self.height(motion::progress(self.transition.as_ref(), now));
            self.outgoing = std::mem::replace(&mut self.current, line);
            self.transition = motion.start(motion::FADE, now);
        }
        let progress = motion::progress(self.transition.as_ref(), now);
        if progress >= 1. {
            self.outgoing = None;
            self.transition = None;
        }
        MatchLineFrame {
            message: self.message.clone(),
            current: self.current.clone(),
            outgoing: self.outgoing.clone(),
            height: self.height(progress),
            progress,
            animating: self.transition.is_some(),
        }
    }
}

impl MatchLineFrame {
    const GAP: f32 = crate::ui_scale::space::MD;

    fn line_height(theme: &Theme) -> f32 {
        theme.ui_px + 8.
    }

    pub(super) fn reserved_height(&self, theme: &Theme) -> f32 {
        self.height * (Self::line_height(theme) + Self::GAP)
    }

    pub(super) fn render(
        &self,
        theme: &Theme,
        message: &ConvMessage,
        width: f32,
        window: &Window,
    ) -> Option<gpui::Div> {
        if self.message.as_deref() != Some(&message.id) || self.height == 0. {
            return None;
        }
        let line_height = Self::line_height(theme);
        let layer = |line: &MatchLine, alpha| {
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .opacity(alpha)
                .child(line.render(theme, line_height, width, window))
        };
        Some(
            div()
                .relative()
                .overflow_hidden()
                .h(px(self.reserved_height(theme)))
                .children(
                    self.outgoing
                        .as_ref()
                        .map(|line| layer(line, 1. - self.progress)),
                )
                .children(self.current.as_ref().map(|line| layer(line, self.progress))),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_banner_echoes_the_query_only_after_search_finishes() {
        let mut search = Search::default();
        assert!(empty_banner(&search).is_none());
        search.query = "zzznoresults".into();
        search.pending = true;
        assert!(empty_banner(&search).is_none());
        search.pending = false;
        let banner = empty_banner(&search).unwrap();
        assert_eq!(banner.title, "No mail matches");
        assert_eq!(banner.hint, "“zzznoresults”");

        search.editing = true;
        search
            .suggestions
            .push(Suggestion::Value("a suggestion".into()));
        assert!(empty_banner(&search).is_none());
    }

    #[test]
    fn a_density_change_during_search_restores_the_folder_within_its_end() {
        // Spacious, `G` in a 40-row folder with an 800 px viewport, then
        // Compact while the search shows.
        let (spacious, compact, rows, viewport) = (80.0, 56.0, 40, 800.0);
        let end = -(rows as f32 * spacious - viewport);
        let restored = restored_offset(end, (spacious, compact), rows, Some(viewport));
        assert_eq!(restored, -(rows as f32 * compact - viewport));
        // Scaling alone would leave 240 px of blank space below the last row.
        assert_eq!(end / spacious * compact - restored, -240.0);
        // Away from the ends the same row stays at the top.
        assert_eq!(
            restored_offset(-800.0, (spacious, compact), rows, Some(viewport)),
            -560.0
        );
        assert_eq!(
            restored_offset(-800.0, (spacious, compact), rows, None),
            -560.0
        );
        // The window shrank or grew while the search showed: the bound is
        // the pane now, not the 800 px it had when the search opened.
        for current in [700.0, 900.0] {
            assert_eq!(
                restored_offset(end, (spacious, compact), rows, Some(current)),
                -(rows as f32 * compact - current)
            );
        }
        // A folder shorter than the viewport rests at the top.
        assert_eq!(
            restored_offset(-100.0, (56.0, 80.0), 5, Some(viewport)),
            0.0
        );
    }

    #[test]
    fn ranked_match_reserves_its_line_before_the_thread_count_arrives() {
        super::super::tests::with_pending_inbox(|inbox, _| {
            inbox.settle_pending_bodies();
            let thread = inbox.session.cursor_id.clone().unwrap();
            let message = MessageId::new(&inbox.session.messages[inbox.session.message_cursor].id);
            inbox.session.pane = Pane::List;
            let search = inbox.session.search.insert(Search::default());
            search.hits.insert(
                thread,
                crate::model::search::Hit {
                    message: message.clone(),
                    related: false,
                    preview: None,
                    folder: Some("INBOX".into()),
                },
            );

            let now = Instant::now();
            let pending = inbox.search_match_frame(now, true);
            assert_eq!(pending.height, 1.);
            assert!(pending.current.is_some_and(|line| line.total.is_none()));
            inbox.session.pane = Pane::Conversation;
            assert_eq!(inbox.search_match_frame(now, true).height, pending.height);
            inbox
                .session
                .search
                .as_mut()
                .unwrap()
                .matches
                .push(fell_core::SearchMatch {
                    message,
                    preview: None,
                });
            let counted = inbox.search_match_frame(now + motion::QUICK, true);
            assert_eq!(counted.height, pending.height);
            assert!(counted.current.is_some_and(|line| line.total == Some(1)));
        });
    }

    #[test]
    fn cached_search_preview_keeps_the_match_line_after_the_fade() {
        super::super::tests::with_pending_inbox(|inbox, _| {
            inbox.settle_pending_bodies();
            let thread = inbox.session.cursor_id.clone().unwrap();
            let message = MessageId::new(&inbox.session.messages[inbox.session.message_cursor].id);
            inbox.session.pane = Pane::List;
            let search = inbox.session.search.insert(Search::default());
            search.editing = true;
            search.hits.insert(
                thread,
                crate::model::search::Hit {
                    message: message.clone(),
                    related: false,
                    preview: None,
                    folder: Some("INBOX".into()),
                },
            );
            search.matches.push(fell_core::SearchMatch {
                message,
                preview: None,
            });

            let now = Instant::now();
            assert!(inbox.search_match_frame(now, false).current.is_none());
            assert!(inbox.search_match_frame(now, true).animating);
            assert!(!inbox.search_match_frame(now + motion::FADE, true).animating);
            assert!(
                inbox
                    .search_preview_for(
                        (true, true),
                        false,
                        "Subject",
                        (ReaderColumns::split(800., 15.), 0.),
                        &HashMap::new()
                    )
                    .is_some()
            );

            let frame = CachedPreview::frame(inbox);
            assert!(frame.reply_bar.is_none());
            let frame = frame.match_line;
            assert_eq!(
                frame.current.map(|line| (line.position, line.total)),
                Some((1, Some(1)))
            );
            assert_eq!(frame.height, 1.);
            assert!(frame.outgoing.is_none());
        });
    }

    #[test]
    fn the_subject_rule_fade_keeps_the_search_preview_cached() {
        let (mut app, handle) = super::super::tests::pending_inbox();
        app.simulate_window_resize(handle.into(), size(px(1440.), px(900.)));
        handle
            .update(&mut app, |inbox, _, cx| {
                inbox.motion.motion = motion::Motion::new(false);
                inbox.first_preview = FirstPreview::Off;
                inbox.settle_pending_bodies();
                inbox.session.pane = Pane::List;
                let thread = inbox.session.threads[0].id.clone();
                inbox.session.message_cursor = inbox.session.messages.len() - 1;
                let message = inbox.session.messages.last_mut().unwrap();
                message.expanded = true;
                message.rich = Rich::Plain;
                message.body.blocks = vec![BodyBlock::Text("Reader text".into()); 80];
                let message = MessageId::new(&message.id);
                let search = inbox.session.search.insert(Search::default());
                search.editing = true;
                search.hits.insert(
                    thread,
                    crate::model::search::Hit {
                        message,
                        related: false,
                        preview: None,
                        folder: None,
                    },
                );
                inbox.settle_motion();
                cx.notify();
            })
            .unwrap();
        let window: gpui::AnyWindowHandle = handle.into();
        window
            .update(&mut app, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        handle
            .update(&mut app, |inbox, _, cx| {
                assert!(inbox.search_view.preview_key.is_some());
                inbox.motion.motion = motion::Motion::new(true);
                inbox.release_landing();
                inbox.conv_scroll.set_offset(point(px(0.), px(-40.)));
                inbox.motion.subject_rule_scroll().set(true);
                cx.notify();
            })
            .unwrap();
        window
            .update(&mut app, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        handle
            .update(&mut app, |inbox, _, _| {
                assert!(inbox.motion.subject_rule(true, inbox.frame_now).1);
                assert!(inbox.search_view.preview_key.is_some());
            })
            .unwrap();
    }

    #[test]
    fn cached_search_preview_keeps_the_web_placeholder_and_image_prompt() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            inbox.settle_pending_bodies();
            let cursor = inbox.session.message_cursor;
            let message = &mut inbox.session.messages[cursor];
            message.expanded = true;
            message.email = "ada@example.test".into();
            message.rich = super::super::Rich::Html(std::sync::Arc::new(
                crate::mail_body::prepare_html(
                    "<p>Path to the cabin</p><div><img src='https://example.test/map.png' alt='Map'></div>",
                    &[],
                ),
            ));
            let id = message.id.clone();
            inbox.session.pane = Pane::List;
            inbox.session.search.insert(Search::default()).editing = true;
            inbox
                .web_mail
                .preferences
                .insert(message.email.clone(), (Some(true), false));
            let now = Instant::now();
            let mut web = inbox.web_mail.frames(
                &inbox.session.messages,
                (Some(cursor), &[], &HashSet::new()),
                &inbox.theme,
                530.,
                (motion::Motion::new(false), now, now),
                cx,
            );
            let (revision, _) = inbox
                .search_preview_for(
                    (true, true),
                    false,
                    "Subject",
                    (ReaderColumns::split(800., 15.), 0.),
                    &web,
                )
                .unwrap();
            let frame = CachedPreview::frame(inbox);
            assert!(matches!(
                &frame.web[&id].body,
                super::web_mail::Body::Placeholder
            ));
            assert!(frame.web[&id].prompt.is_some());

            web.get_mut(&id).unwrap().prompt = None;
            let (updated, _) = inbox
                .search_preview_for(
                    (true, true),
                    false,
                    "Subject",
                    (ReaderColumns::split(800., 15.), 0.),
                    &web,
                )
                .unwrap();
            assert_ne!(revision, updated);
            assert!(CachedPreview::frame(inbox).web[&id].prompt.is_none());
        });
    }

    #[test]
    fn cached_search_preview_reflows_when_the_agent_panel_changes_the_reader_width() {
        super::super::tests::with_pending_inbox(|inbox, _| {
            inbox.settle_pending_bodies();
            inbox.session.pane = Pane::List;
            inbox.session.search.insert(Search::default()).editing = true;
            let web = HashMap::new();
            let mut revision = None;
            let split = list_width(1920., None) + SPLITTER_PX;
            for (mail_width, frame_width) in [(1920., 1080.), (1440., 775.), (1920., 1080.)] {
                let columns = ReaderColumns::new(mail_width, split, false, 0., 1., 15., None);
                let preview = |inbox: &mut Inbox| {
                    inbox
                        .search_preview_for((true, true), false, "Subject", (columns, 0.), &web)
                        .unwrap()
                        .0
                };
                let updated = preview(inbox);
                assert_ne!(revision, Some(updated));
                assert_eq!(preview(inbox), updated);
                let cached = inbox.search_view.preview_key.as_ref().unwrap().columns;
                assert_eq!(cached.card.width, frame_width);
                assert_eq!(cached.prose.width, cached.card.width.min(600.));
                revision = Some(updated);
            }
        });
    }

    #[test]
    fn queued_thread_preview_survives_a_newer_excerpt() {
        let (mut app, inbox) = super::super::tests::pending_inbox();
        inbox
            .update(&mut app, |inbox, _, cx| {
                let (generation, thread, message) = search_preview_fixture(inbox);
                let repair = SearchPreview {
                    text: "repaired".into(),
                    highlights: Vec::new(),
                };
                inbox
                    .session
                    .search
                    .as_mut()
                    .unwrap()
                    .hits
                    .get_mut(thread.as_str())
                    .unwrap()
                    .preview = Some(repair.clone());
                let summary = ThreadPreview {
                    latest: fell_core::Participant {
                        name: Some("Ada".into()),
                        email: "ada@example.test".into(),
                    },
                    participants: Vec::new(),
                    snippet: "Latest conversation snippet".into(),
                };
                inbox.finish_search_previews(
                    generation,
                    &[PreviewRequest {
                        thread: thread.clone(),
                        message,
                        previous: None,
                        related: false,
                    }],
                    HashMap::new(),
                    [(thread.clone(), summary)].into(),
                    cx,
                );
                assert_eq!(
                    inbox.session.threads[0].snippet,
                    "Latest conversation snippet"
                );
                assert_eq!(
                    inbox.session.search.as_ref().unwrap().hits[thread.as_str()].preview,
                    Some(repair)
                );
            })
            .unwrap();
    }

    #[test]
    fn unapplied_thread_preview_can_be_requested_again() {
        let (mut app, inbox) = super::super::tests::pending_inbox();
        inbox
            .update(&mut app, |inbox, _, cx| {
                let (generation, thread, message) = search_preview_fixture(inbox);
                for reply_generation in [generation, generation + 1] {
                    inbox
                        .search_view
                        .preview_asked
                        .insert(message.clone(), reply_generation);
                    inbox.search_view.rows_were_current = true;
                    inbox.finish_search_previews(
                        reply_generation,
                        &[PreviewRequest {
                            thread: thread.clone(),
                            message: message.clone(),
                            previous: None,
                            related: false,
                        }],
                        [(message.clone(), None)].into(),
                        HashMap::new(),
                        cx,
                    );
                    assert!(!inbox.search_view.preview_asked.contains_key(&message));
                    assert!(!inbox.search_view.rows_were_current);
                }
                // A late reply must not release a newer request for this message.
                inbox
                    .search_view
                    .preview_asked
                    .insert(message.clone(), generation + 1);
                inbox.finish_search_previews(
                    generation,
                    &[PreviewRequest {
                        thread,
                        message: message.clone(),
                        previous: None,
                        related: false,
                    }],
                    HashMap::new(),
                    HashMap::new(),
                    cx,
                );
                assert_eq!(
                    inbox.search_view.preview_asked.get(&message),
                    Some(&(generation + 1))
                );
            })
            .unwrap();
    }

    fn search_preview_fixture(inbox: &mut Inbox) -> (u64, ThreadId, MessageId) {
        let row = inbox.session.threads[0].clone();
        let thread = ThreadId(row.id.clone());
        let message = MessageId("fixture-message".into());
        inbox.session.on_key(KeyId::Char('/'), 10);
        inbox.session.type_search("preview");
        let generation = inbox.session.search_generation;
        assert!(
            inbox.session.apply_search_reply(
                generation,
                &mut SearchReply {
                    preloaded_previews: Vec::new(),
                    rows: vec![row],
                    hits: [(
                        thread.0.clone(),
                        crate::model::search::Hit {
                            message: message.clone(),
                            related: false,
                            preview: None,
                            folder: None,
                        }
                    )]
                    .into(),
                    correction: None,
                    error: None,
                }
            )
        );
        (generation, thread, message)
    }

    #[test]
    fn indexed_subject_excerpt_stays_on_the_subject() {
        for (text, subject, word) in [
            ("Re: Cabin weekend", "Re: Cabin weekend", "Cabin"),
            ("Re: Cabin…", "Re: Cabin weekend", "Cabin"),
            ("…Cabin weekend", "Re: Cabin weekend", "Cabin"),
            ("…Cabin…", "Re: Cabin weekend", "Cabin"),
            ("…Café…", "Re: ☕ Café weekend", "Café"),
        ] {
            let start = text.find(word).unwrap();
            let preview = SearchPreview {
                text: text.into(),
                highlights: std::iter::once(start..start + word.len()).collect(),
            };
            let Some(RowMatchText::Subject { text, highlights }) =
                RowMatchText::from_preview(subject, &preview)
            else {
                panic!("expected a subject match for {preview:?}");
            };
            let subject_start = subject.find(word).unwrap();
            assert_eq!(text, subject);
            assert_eq!(highlights.len(), 1);
            assert_eq!(highlights[0], subject_start..subject_start + word.len());
        }
    }

    #[test]
    fn an_excerpt_without_a_matching_subject_edge_stays_in_the_snippet() {
        let preview = SearchPreview {
            text: "Cabin…".into(),
            highlights: std::iter::once(0..5).collect(),
        };
        assert!(matches!(
            RowMatchText::from_preview("Re: Cabin weekend", &preview),
            Some(RowMatchText::Snippet(_))
        ));
    }

    #[test]
    fn body_match_keeps_its_highlight_in_the_snippet() {
        let preview = SearchPreview {
            text: "Booked the lodge for the 12th".into(),
            highlights: std::iter::once(11..16).collect(),
        };
        let Some(RowMatchText::Snippet(matched)) =
            RowMatchText::from_preview("Offsite plan for March", &preview)
        else {
            panic!("expected a highlighted snippet");
        };
        assert_eq!(&matched.text[matched.highlights[0].clone()], "lodge");
        let style = TextStyle::default();
        let theme = &crate::theme::every_test_theme()[0];
        let fill = rgb(theme.search_match.1).into();
        let highlight = style
            .clone()
            .highlight(row_highlight(theme, 0., FontWeight::SEMIBOLD));
        let runs = excerpt_runs(
            &style,
            &highlight,
            &matched.text,
            &matched.text,
            &matched.highlights,
        );
        assert_eq!(runs[1].len, "lodge".len());
        assert_eq!(runs[1].background_color, Some(fill));
        assert!(runs[0].background_color.is_none());
        assert!(runs[2].background_color.is_none());
    }

    #[test]
    fn search_row_context_fits_the_folder_without_taking_the_date_slot() {
        let mut hit = RowMatch {
            generation: Some(1),
            folder: Some("Projects/Field Operations/West Ridge Coordination"),
            related: false,
            text: None,
        };
        let shape = |text: &str, room: f32| {
            let limit = (room / 8.0).floor() as usize;
            let text = if text.chars().count() <= limit {
                text.to_owned()
            } else {
                present::ellipsis(
                    &text
                        .chars()
                        .take(limit.saturating_sub(1))
                        .collect::<String>(),
                )
            };
            let mut line = gpui::ShapedLine::default();
            Arc::get_mut(&mut *line).unwrap().width = px(text.chars().count() as f32 * 8.0);
            line.text = text.into();
            Some(line)
        };
        let folder = row_context(&hit, 264.0, shape).unwrap();
        assert_eq!(folder.text, "…Coordination");
        assert!(folder.width <= px(105.0));
        hit.folder = Some("Inbox");
        assert_eq!(row_context(&hit, 264.0, shape).unwrap().text, "Inbox");
    }
}
#[test]
fn old_correspondent_rows_cannot_accept_during_or_after_a_new_query() {
    let mut view = SearchView::default();
    let motion = motion::Motion::new(false);
    let now = Instant::now();
    view.correspondent_menu.show(
        vec![fell_core::Address {
            name: None,
            email: "demo@example.test".into(),
        }],
        0,
        motion,
        now,
    );
    let shown = view.completion_revision.load(Ordering::Relaxed);
    assert!(view.correspondent_rows_current(shown));
    view.completion_pending = true;
    let latest = view.completion_revision.fetch_add(1, Ordering::Relaxed) + 1;
    assert!(!view.correspondent_rows_current(shown));
    assert!(!view.correspondent_rows_current(latest));
    view.completion_pending = false;
    assert!(!view.correspondent_rows_current(shown));
    assert!(view.correspondent_rows_current(latest));
}

#[test]
fn triage_search_completion_uses_the_current_operator_and_prefix() {
    for (query, expected) in [
        ("is:", &["unread", "needs-reply"][..]),
        ("invoice is:ne", &["needs-reply"][..]),
        ("priority:U", &["urgent"][..]),
        ("category:no", &["notifications"][..]),
        ("category:finance", &[][..]),
    ] {
        let active = crate::model::search::completion(query, query.len()).unwrap();
        let CompletionField::Values(values) = active.field else {
            panic!("expected fixed operator values");
        };
        let actual: Vec<_> = fixed_search_suggestions(values, active.prefix)
            .into_iter()
            .map(|suggestion| match suggestion {
                Suggestion::Value(value) => value,
                Suggestion::Correspondent(_) => panic!("expected a fixed operator value"),
            })
            .collect();
        assert_eq!(actual, expected, "{query}");
    }
}

#[test]
fn tab_before_the_store_is_ready_accepts_the_first_correspondent_reply() {
    let Some(root) = fell_core::test_support::in_isolated_process() else {
        return;
    };
    let mut app = gpui::TestAppContext::single();
    let view = app.new(|cx| {
        let startup = crate::mailbox::Startup {
            keymap: Default::default(),
            split: Some(0.42),
            read_dwell_ms: 0,
            error: None,
            account_missing: true,
            config: None,
            path: Ok(root.join("mail.db")),
        };
        let mut inbox = Inbox::with_startup(startup, true, None, cx);
        inbox.session.on_key(KeyId::Char('/'), 10);
        assert!(inbox.session.type_search("from:ru").search_completion);
        inbox.request_search_completion(cx);
        assert!(inbox.correspondent_key(KeyId::Tab));
        assert!(inbox.search_view.accept_pending);
        inbox
    });
    // The store opens on a real background thread, so this waits on wall
    // time. The deadline only guards against a hang: a loaded machine can
    // take seconds to open the store.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        app.run_until_parked();
        app.executor().advance_clock(recipient_menu::QUERY_DELAY);
        app.run_until_parked();
        let query = view.read_with(&app, |inbox, _| {
            inbox.session.search.as_ref().unwrap().query.clone()
        });
        if query == "from:ruben@harbor.test " {
            break;
        }
        assert!(Instant::now() < deadline, "lookup ended with {query:?}");
        std::thread::sleep(Duration::from_millis(1));
    }
}
