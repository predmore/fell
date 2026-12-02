//! Two-pane inbox. The window reads the local store and never talks to IMAP.

mod accounts;
mod activity;
mod agent_notes;
mod agent_panel;
mod agents;
mod all_inboxes;
mod attachment_actions;
mod attachment_chips;
mod diagnostics;
pub(crate) mod disclosure;
mod frame_readout;
mod help;
#[cfg(test)]
mod native_growth_tests;
mod notification_actions;
pub(crate) mod reader_links;
mod reader_selection;
#[cfg(test)]
pub(crate) use reader_selection::menu_text as reader_selection_menu_text;
mod search;
mod settings;
mod snooze;
mod threading;
mod web_mail;

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::rc::Rc;
use std::time::{Duration, Instant};

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use fell_core::{
    AccountConfig, AccountId, CidRepairBatch, CidRepairProgress, DropReason, DroppedWrite,
    FlagChange, FolderRole, FolderRoles, FolderSpan, ListKey, MessageId, OutboxKind, ThreadId,
    UnconfirmedServerMove, WriteBackStatus,
};
use futures::StreamExt;
use gpui::{
    App, Application, AvailableSpace, Bounds, Context, ElementId, FocusHandle, FontWeight,
    HighlightStyle, InteractiveElement, IntoElement, KeyDownEvent, Keystroke, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Render, ScrollHandle,
    ScrollStrategy, SharedString, StatefulInteractiveElement, Styled, StyledText, TextStyle,
    TitlebarOptions, UniformListScrollHandle, Window, WindowBounds, WindowOptions, div, point,
    prelude::*, px, rgb, rgba, size, uniform_list,
};
use unicode_segmentation::UnicodeSegmentation;

use fell_core::actions::LabelUndoTarget;
use fell_core::compose::{DraftSummary, ReplyKind};

use crate::agent_layout;
use crate::attachments::{self, Download, Fetcher, Request as AttachmentRequest};
use crate::compose_launch::ComposeLaunch;
use crate::compose_ui::ComposeView;
use crate::density::{self, Rows};
use crate::draft_host::{self, DraftHome};
use crate::frame_log::{FrameLog, SharedFrameLog};
use crate::inbox_motion::{Disclosures, InboxMotion, PaneEntry, StatusMotion, ThreadGhost};
use crate::keymap::{self, Action, KeyId};
use crate::mail_body::{self, BodyCache, BodyJob, BodyLoad, BodyLoads, HtmlBody, PreparedBody};
use crate::mailbox;
use crate::model::{
    Banner, DRAFT_NOT_THREAD, DownloadStatus, Fetch, FlagEdit, FolderIntent, LabelEdit, Overlay,
    PickerChoice, QueryFault, ReadDwell, Session, Step, SyncKind, ThreadEdit, Toast, grouped,
    row_key,
};
use crate::motion::{
    self, Glide, LayerSwap, ListChange, ListShift, Motion, RowMotion, SwapFrame, Transition,
};
use crate::onboarding::Onboarding;
use crate::present::{self, ConvMessage, Pane, Rich, ThreadRow, now_unix};
use crate::reader_body_worker;
use crate::render::{
    HeaderField, HeaderPart, header_line, header_subject, reading_measure, selection_consumed_click,
};
use crate::reply_check::{ReplyCheck, ReplyChecks};
use crate::row_widths::{self, RowFrame, RowWidths};
use crate::scroll_anchor::{
    BodyScrollHold, ColumnSettle, Continuation, LandingGlide, LandingHold, LayoutProbe, LayoutSlot,
    MessageProbes, NativeBodyProbes, NativeElementProbes, ReaderLanding, Reveal, RevealPhase,
    ScrollAnchor, clamped_offset,
};
use crate::store_actor::{MaintenanceError, StoreClient};
use crate::sync_worker::{self, SyncEvent, SyncHandle};
use crate::text_cut;
use crate::text_render::{BodyBlock, RenderedBody};
use crate::theme::{self, Theme};
use crate::ui_trace::UiTrace;
use crate::worker::Worker;

use self::agent_notes::NoteVisit;
use self::disclosure::{GrowingMessage, disclosure};

pub fn run(
    demo: bool,
    trace_start: Option<Instant>,
    initial: Option<ComposeLaunch>,
) -> Result<(), String> {
    let hub = Arc::new(fell_core::compose::DraftHub::new());
    let Some(requests) = draft_host::inbox_socket(hub.clone(), initial)? else {
        return Ok(());
    };
    fell_core::diagnostic!(INFO, "Opening inbox");
    Application::new().run(move |cx: &mut App| {
        let trace = trace_start.and_then(|start| match UiTrace::open(start) {
            Ok(trace) => Some(trace),
            Err(error) => {
                fell_core::diagnostic!(
                    WARN,
                    "Could not open UI trace",
                    error = &error as &dyn std::error::Error
                );
                None
            }
        });
        if let Some(trace) = &trace {
            cx.set_global(trace.clone());
            let trace = trace.clone();
            cx.on_app_quit(move |_| {
                trace.finish();
                std::future::ready(())
            })
            .detach();
        }
        cx.set_global(ExternalCompose(Some(requests)));
        draft_host::host_agent_drafts(cx, hub);
        let startup = mailbox::startup();
        let (width, height) = window_size();
        let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Fell".into()),
                ..Default::default()
            }),
            app_id: Some("dev.predmore.fell".into()),
            focus: true,
            show: true,
            ..Default::default()
        };
        let view = if startup.account_missing && !demo {
            cx.open_window(options, |window, cx| {
                if let Some(trace) = &trace {
                    trace.window_created(window);
                }
                cx.new(|cx| crate::onboarding::Onboarding::new(window, cx))
            })
            .map(gpui::AnyWindowHandle::from)
        } else {
            cx.open_window(options, |window, cx| {
                if let Some(trace) = &trace {
                    trace.window_created(window);
                }
                cx.new(|cx| accounts::AccountWindow::new(startup, demo, None, window, cx))
            })
            .map(gpui::AnyWindowHandle::from)
        };
        match view {
            Ok(view) => {
                cx.on_window_closed(move |cx| {
                    if cx.windows().contains(&view) {
                        if let Some(inbox) = cx.try_global::<InboxWindow>().copied() {
                            inbox.update(cx, |inbox, cx| {
                                if inbox.motion.has_pending_messages() {
                                    cx.notify();
                                }
                            });
                        }
                    } else if let Some(trace) = &trace {
                        trace.finish();
                    }
                })
                .detach();
            }
            Err(_) => fell_core::diagnostic!(ERROR, "Could not open inbox window"),
        }
        cx.activate(true);
    });
    Ok(())
}

/// Keep external requests queued through onboarding and store startup.
struct ExternalCompose(Option<futures::channel::mpsc::Receiver<ComposeLaunch>>);

impl gpui::Global for ExternalCompose {}

#[derive(Clone, Copy)]
struct InboxWindow(gpui::AnyWindowHandle);

pub(crate) fn account_replacement_started(
    inbox: gpui::AnyWindowHandle,
    old: &fell_core::AccountConfig,
    cx: &mut App,
) {
    let _ = inbox.update(cx, |_, window, cx| {
        if let Some(root) = window.root::<accounts::AccountWindow>().flatten() {
            root.update(cx, |view, _| {
                view.replacement = Some(accounts::Replacement {
                    old_id: old.id.clone(),
                    old_email: old.email.clone(),
                    path: None,
                });
            });
        }
    });
}

pub(crate) fn account_replacement_finished(
    inbox: gpui::AnyWindowHandle,
    path: Option<std::path::PathBuf>,
    cx: &mut App,
) {
    let _ = inbox.update(cx, |_, window, cx| {
        if let Some(root) = window.root::<accounts::AccountWindow>().flatten() {
            root.update(cx, |view, _| {
                if let Some(path) = path {
                    if let Some(replacement) = &mut view.replacement {
                        replacement.path = Some(path);
                    }
                } else {
                    view.replacement = None;
                }
            });
        }
    });
}

impl gpui::Global for InboxWindow {}

impl InboxWindow {
    fn update(self, cx: &mut App, update: impl FnOnce(&mut Inbox, &mut Context<Inbox>)) {
        let _ = self.0.update(cx, |_, window, cx| {
            if let Some(inbox) = accounts::active_inbox(window, cx) {
                inbox.update(cx, update);
            }
        });
    }
}

/// Put the committed copy into the inbox before the compose window closes.
pub(crate) fn present_sent_copy(
    cx: &mut App,
    thread: ThreadId,
    message: fell_core::Message,
    rich: Rich,
) {
    let Some(inbox) = cx.try_global::<InboxWindow>().copied() else {
        return;
    };
    inbox.update(cx, |inbox, cx| {
        if inbox.account_id == message.account_id {
            inbox.show_sent_copy(thread, message, rich, cx);
        } else if inbox
            .all_inboxes
            .as_ref()
            .is_none_or(|all| !all.members.contains_key(message.account_id.as_str()))
        {
            return;
        }
        inbox.request_threads(
            ReadIntent {
                refresh_open: true,
                ..ReadIntent::default()
            },
            cx,
        );
        cx.notify();
    });
}

fn compose_open(cx: &App) -> bool {
    cx.windows()
        .iter()
        .any(|handle| handle.downcast::<ComposeView>().is_some())
}

pub(crate) fn compose_draft_shown(id: &str, cx: &mut App) {
    if let Some(inbox) = cx.try_global::<InboxWindow>().copied() {
        inbox.update(cx, |inbox, cx| {
            if inbox
                .opening_draft
                .as_ref()
                .and_then(|open| open.ready.as_deref())
                == Some(id)
            {
                inbox.finish_server_draft_open(Some(id), cx);
            }
        });
    }
}

pub(crate) fn compose_draft_closing(id: &str, cx: &mut App) {
    if let Some(inbox) = cx.try_global::<InboxWindow>().copied() {
        inbox.update(cx, |inbox, cx| {
            if !inbox.session.in_drafts() {
                return;
            }
            if inbox
                .opening_draft
                .as_ref()
                .and_then(|open| open.ready.as_deref())
                == Some(id)
            {
                inbox.finish_server_draft_open(Some(id), cx);
            }
            inbox.refresh_closing_draft(id, cx);
        });
    }
}

pub(crate) fn open_compose_diagnostic_log(cx: &mut App) {
    if let Some(inbox) = cx.try_global::<InboxWindow>().copied() {
        inbox.update(cx, |inbox, cx| {
            inbox.open_diagnostic(fell_core::diagnostics::DiagnosticFile::Log, cx);
        });
    }
}

pub(crate) fn compose_draft_window_failed(id: &str, cx: &mut App) {
    if let Some(inbox) = cx.try_global::<InboxWindow>().copied() {
        inbox.update(cx, |inbox, cx| {
            if inbox
                .opening_draft
                .as_ref()
                .and_then(|open| open.ready.as_deref())
                == Some(id)
            {
                inbox.finish_server_draft_open(None, cx);
                inbox.session.show_toast("Couldn't open the draft.", true);
            }
        });
    }
}

pub(crate) fn finish_onboarding(
    setup: gpui::Entity<Onboarding>,
    window: &mut Window,
    cx: &mut App,
) {
    let startup = mailbox::startup();
    window.replace_root(cx, |window, cx| {
        accounts::AccountWindow::new(startup, false, Some(setup), window, cx)
    });
}

/// Why the folder is being reread. Requests made while a read is in flight
/// merge into one, so a sync refresh can never drop what the user asked for.
#[derive(Clone, Debug, Default)]
struct ReadIntent {
    /// The folder on screen changed. A failure goes back to `list_folder`; a
    /// selected thread missing from the new folder gives way to the first row.
    switch: bool,
    /// Sync changed a body. Read it after the list resolves the thread key.
    refresh_open: bool,
    /// Archive, move, or undo wrote to the store. Scroll to the selection
    /// instead of holding the viewport still.
    changed: bool,
    /// A regrouping retains the selected row's viewport slot when possible.
    hold_selection: bool,
    /// Undo: select this thread when it is back in the folder, loading the
    /// rows around it if they are not loaded.
    select: Option<ListKey>,
    /// Threads undo may have returned to this list.
    restored: Vec<ThreadId>,
    /// What the notification opens once its row lands.
    notification_pane: Option<Pane>,
    /// Rows the list asked for beyond the ones it holds.
    fetch: Fetch,
}

impl ReadIntent {
    fn merge(mut self, later: ReadIntent) -> ReadIntent {
        self.switch |= later.switch;
        self.refresh_open |= later.refresh_open;
        self.changed |= later.changed;
        self.hold_selection |= later.hold_selection;
        self.restored.extend(later.restored);
        if later.select.is_some() {
            self.select = later.select;
            self.notification_pane = later.notification_pane;
        } else if later.switch && self.notification_pane.is_some() {
            self.select = None;
            self.notification_pane = None;
        }
        self.fetch = self.fetch.merge(later.fetch);
        self
    }

    /// Only sync asked: nobody is waiting, so the read can use the
    /// background lane.
    fn is_refresh(&self) -> bool {
        !self.switch && !self.changed && self.select.is_none() && self.fetch.is_empty()
    }

    /// The selected row should stay where it is on screen, because nothing
    /// asked to move to another one.
    fn holds_viewport(&self) -> bool {
        !self.switch && !self.changed && self.select.is_none()
    }
}

struct OpeningServerDraft {
    thread: ThreadId,
    started: Instant,
    ready: Option<String>,
}

const DRAFT_OPEN_FEEDBACK: Duration = Duration::from_millis(300);

/// One folder read: a window of rows, its edges, the unread count, and the
/// folder names for the picker.
struct ListRead {
    rows: Vec<ThreadRow>,
    more_before: bool,
    more_after: bool,
    unread: usize,
    names: Vec<String>,
    labels: Option<Vec<String>>,
    /// Where the selected thread sits now, when it is still in the folder
    /// but not among `rows`: new mail moved it outside the window.
    followed: Option<ListKey>,
    /// In Drafts, the person's compose drafts, shown above the synced rows
    /// when the window reaches the top of the folder.
    drafts: Vec<DraftSummary>,
    roles: FolderRoles,
    partial_notice: Option<Toast>,
}

type ThreadsResult = Result<ListRead, String>;

async fn finish_mailbox_change<T>(
    reply: futures::channel::oneshot::Receiver<fell_core::Result<T>>,
    done: impl FnOnce(fell_core::Result<T>),
) {
    let result = reply.await.unwrap_or_else(|_| {
        Err(fell_core::Error::Action(
            "Could not update this mailbox".into(),
        ))
    });
    done(result);
}

/// Return the visible page's edges, or request a restart for an empty label
/// window. A page hidden by pending removals waits for their follow-up read.
fn prepare_list_rows(
    rows: &mut Vec<ThreadRow>,
    unread: &mut usize,
    pending_removals: Option<&HashSet<String>>,
    edges: (bool, bool),
    label: bool,
) -> Option<(bool, bool)> {
    let had_rows = !rows.is_empty();
    if label && !had_rows && (edges.0 || edges.1) {
        return None;
    }
    if let Some(pending) = pending_removals {
        rows.retain(|row| {
            let hidden = pending.contains(&row.id);
            if hidden && row.unread {
                *unread = unread.saturating_sub(1);
            }
            !hidden
        });
    }
    if label && had_rows && rows.is_empty() {
        // A waiting cursor motion would otherwise request a page again.
        return Some((false, false));
    }
    Some(edges)
}

#[derive(Default)]
struct PendingLabels {
    next: u64,
    edits: VecDeque<PendingLabel>,
}

struct PendingLabel {
    id: u64,
    edit: LabelEdit,
    /// A read started through this generation could predate the commit.
    through: Option<u64>,
}

impl PendingLabels {
    fn start(&mut self, edit: LabelEdit) -> u64 {
        self.next += 1;
        let id = self.next;
        self.edits.push_back(PendingLabel {
            id,
            edit,
            through: None,
        });
        id
    }

    fn finish(&mut self, id: u64, committed_through: Option<u64>) {
        if let Some(through) = committed_through {
            if let Some(pending) = self.edits.iter_mut().find(|edit| edit.id == id) {
                pending.through = Some(through);
            }
        } else {
            self.edits.retain(|edit| edit.id != id);
        }
    }

    fn land(
        &mut self,
        read: u64,
        rows: &mut [ThreadRow],
        mut labels: Option<&mut Vec<String>>,
        scope: Option<&str>,
    ) {
        // Keep later edits behind any still pending earlier edit, since they
        // can toggle the same chip and completion callbacks can land apart.
        while self
            .edits
            .front()
            .is_some_and(|edit| edit.through.is_some_and(|through| read > through))
        {
            self.edits.pop_front();
        }
        for pending in &self.edits {
            if pending.edit.add || scope != Some(&pending.edit.name) {
                pending.edit.apply(rows);
            }
            if let Some(labels) = labels.as_deref_mut() {
                pending.edit.include_name(labels);
            }
        }
    }
}

#[derive(Default)]
struct PendingRowFlags {
    unread: Option<PendingFlag>,
    starred: Option<PendingFlag>,
}

struct PendingFlag {
    write: u64,
    value: bool,
    /// The last page request that could predate this write's reply.
    through: Option<u64>,
}

impl PendingRowFlags {
    fn slot(&mut self, change: FlagChange) -> &mut Option<PendingFlag> {
        match change {
            FlagChange::Read | FlagChange::Unread => &mut self.unread,
            FlagChange::Star | FlagChange::Unstar => &mut self.starred,
        }
    }

    fn land(&mut self, read: u64) -> bool {
        for flag in [&mut self.unread, &mut self.starred] {
            if flag
                .as_ref()
                .and_then(|flag| flag.through)
                .is_some_and(|through| read > through)
            {
                *flag = None;
            }
        }
        self.unread.is_some() || self.starred.is_some()
    }
}

/// Use one notice so a flag failure and a move failure can both be seen.
fn write_back_notice(
    session: &Session,
    dropped: &[DroppedWrite],
    flag_recovery_delayed: bool,
) -> String {
    let Some(first) = dropped.first() else {
        return "Read/star sync delayed. Retrying".to_string();
    };
    let is_expunge = |write: &DroppedWrite| write.kind == OutboxKind::Expunge;
    if let Some(expunge) = dropped
        .iter()
        .filter(|write| is_expunge(write))
        .min_by_key(|write| match write.reason {
            DropReason::TrashMarkNotCleared => 0,
            DropReason::TrashCopyUnconfirmed => 1,
            _ => 2,
        })
    {
        let other: Vec<_> = dropped
            .iter()
            .filter(|write| !is_expunge(write))
            .cloned()
            .collect();
        let notice = match expunge.reason {
            DropReason::NoUidPlus => "This server can't delete from Trash. Deletion stays in Fell",
            DropReason::FolderReset => "Trash was reset on the server. Deletion stayed in Fell",
            DropReason::ServerCopyKept => "Deletion stayed in Fell. The server kept the copy",
            DropReason::TrashCopyUnconfirmed => {
                "Deletion stayed in Fell. The server may have kept a copy in Trash"
            }
            DropReason::TrashMarkNotCleared => "Fell couldn't clear its delete mark on the server",
            _ => "Deletion from Trash failed to sync",
        };
        if other.is_empty() && !flag_recovery_delayed {
            return notice.into();
        }
        return format!(
            "{notice}. {}",
            write_back_notice(session, &other, flag_recovery_delayed)
        );
    }
    let mut moves = Vec::<(&DroppedWrite, usize)>::new();
    let mut other = Vec::new();
    for write in dropped {
        if matches!(
            write.reason,
            DropReason::UnconfirmedMove
                | DropReason::MoveRestored
                | DropReason::MoveSourceGone
                | DropReason::UnconfirmedReverse
        ) {
            if let Some((_, count)) = moves.iter_mut().find(|(group, _)| *group == write) {
                *count += 1;
            } else {
                moves.push((write, 1));
            }
        } else {
            other.push(write.clone());
        }
    }
    if !moves.is_empty() {
        let mut notices: Vec<_> = moves
            .into_iter()
            .map(|(write, count)| not_sent_detail(session, write, count))
            .collect();
        if !other.is_empty() || flag_recovery_delayed {
            notices.push(write_back_notice(session, &other, flag_recovery_delayed));
        }
        return notices.join(" · ");
    }
    let is_label =
        |write: &DroppedWrite| matches!(write.kind, OutboxKind::Keyword | OutboxKind::BridgeLabel);
    if let Some(label_failure) = dropped.iter().find(|write| is_label(write)) {
        let other: Vec<_> = dropped
            .iter()
            .filter(|write| !is_label(write))
            .cloned()
            .collect();
        let labels = if dropped.iter().filter(|write| is_label(write)).all(|write| {
            write.target_folder == label_failure.target_folder
                && matches!(write.reason, DropReason::FolderReset | DropReason::NotFound)
        }) {
            let label = label_failure
                .target_folder
                .strip_prefix("Labels/")
                .unwrap_or(&label_failure.target_folder);
            format!("Couldn’t confirm the server label change for “{label}”")
        } else {
            "Label changes failed to sync".into()
        };
        if other.is_empty() && !flag_recovery_delayed {
            return labels;
        }
        return format!(
            "{labels}. {}",
            write_back_notice(session, &other, flag_recovery_delayed)
        );
    }
    let is_move = |write: &DroppedWrite| write.kind == OutboxKind::Move;
    let folder_matters = matches!(
        first.reason,
        DropReason::FolderReset | DropReason::NotFound | DropReason::Abandoned
    );
    if !flag_recovery_delayed
        && dropped.iter().all(|write| {
            is_move(write) == is_move(first)
                && write.reason == first.reason
                && (!folder_matters || write.source_folder == first.source_folder)
        })
    {
        return not_sent_detail(session, first, dropped.len());
    }

    let moves = dropped.iter().any(is_move);
    let flags = dropped.iter().any(|write| !is_move(write));
    let no_move = dropped
        .iter()
        .any(|write| write.reason == DropReason::NoMove);
    let summary = match (moves, flags, no_move) {
        (true, true, true) => "Server can't move mail. Read/star sync failed",
        (true, true, false) => "Moves and read/star changes failed to sync",
        (true, false, true) => "Server can't move mail",
        (true, false, false) => "Some moves failed to sync",
        (false, _, _) => "Some read/star changes failed to sync",
    };
    if flag_recovery_delayed {
        format!("{summary}. Read/star retry pending")
    } else {
        summary.to_string()
    }
}

const DRAFT_APPEND_UNAVAILABLE: &str = "This server can’t replace individual drafts";

fn persistent_write_back_notice(
    session: &Session,
    status: &WriteBackStatus,
) -> Option<crate::model::Toast> {
    let mut parts = Vec::new();
    match status.retrying {
        0 => {}
        1 => parts.push("1 server change retrying".into()),
        count => parts.push(format!("{count} server changes retrying")),
    }
    if let Some((_, write)) = status.notices.first() {
        let count = status.notices.len();
        if count > 1 {
            parts.push(format!("{count} server changes need attention"));
        }
        parts.push(match (write.kind, write.reason) {
            (OutboxKind::AppendSent, DropReason::Refused) => {
                "Sent · server copy could not be saved".into()
            }
            (OutboxKind::AppendSent, _) => "Sent · server copy unconfirmed".into(),
            (_, DropReason::DraftCleanup) => "An older draft copy may still be in Drafts".into(),
            (_, DropReason::DraftAppendUnavailable) => DRAFT_APPEND_UNAVAILABLE.into(),
            (OutboxKind::AppendDraft | OutboxKind::DeleteDraft, _) => {
                "Draft changes failed to sync".into()
            }
            (_, DropReason::FlagConflict) => "Another client changed the same flag".into(),
            _ => write_back_notice(session, std::slice::from_ref(write), false),
        });
    }
    (!parts.is_empty()).then(|| crate::model::Toast::plain(parts.join(" · "), true))
}

fn omit_dismissed_write_back_notices(status: &mut WriteBackStatus, dismissed: &mut HashSet<i64>) {
    if dismissed.is_empty() {
        return;
    }
    let previous = std::mem::take(dismissed);
    status.notices.retain(|(id, _)| {
        if previous.contains(id) {
            dismissed.insert(*id);
            false
        } else {
            true
        }
    });
}

fn not_sent_detail(session: &Session, write: &DroppedWrite, count: usize) -> String {
    let folder = session.folder_text(&write.source_folder);
    if write.kind != OutboxKind::Move {
        return match write.reason {
            DropReason::FolderReset => {
                format!("{folder} was reset on the server. Read or star changes stayed in Fell")
            }
            DropReason::NotFound => {
                format!("Mail with read or star changes was missing from {folder} on the server")
            }
            _ => "The server refused to update read or star flags".to_string(),
        };
    }
    let messages = if count == 1 {
        "1 message".to_string()
    } else {
        format!("{count} messages")
    };
    match write.reason {
        DropReason::FolderReset => {
            format!("{folder} was reset on the server; {messages} moved only in Fell")
        }
        DropReason::Refused | DropReason::FlagConflict => {
            format!("The server refused to move {messages}")
        }
        DropReason::NotFound => format!("{messages} not found in {folder} on the server"),
        DropReason::NoMove => "This server can't move mail; archive stays in Fell".to_string(),
        DropReason::NoUidPlus
        | DropReason::ServerCopyKept
        | DropReason::TrashCopyUnconfirmed
        | DropReason::TrashMarkNotCleared => {
            unreachable!("handled with the Trash expunge notices")
        }
        DropReason::Abandoned => format!("{messages} left half moved in {folder} on the server"),
        DropReason::UnconfirmedMove
        | DropReason::MoveRestored
        | DropReason::MoveSourceGone
        | DropReason::UnconfirmedReverse => {
            let target = session.folder_text(&write.target_folder);
            if write.reason == DropReason::UnconfirmedReverse {
                return if count == 1 {
                    format!("Server undo unconfirmed · {folder} to {target}")
                } else {
                    format!("Server undo unconfirmed · {count} moves {folder} to {target}")
                };
            }
            let moves = if count == 1 { "move" } else { "moves" };
            let detail = match write.reason {
                DropReason::MoveRestored => format!("back in {folder}"),
                DropReason::MoveSourceGone => format!("mail gone from {folder}"),
                _ => format!("may still be in {folder} on the server"),
            };
            format!("Couldn't confirm {count} {moves} from {folder} to {target}, {detail}")
        }
        DropReason::UnconfirmedAppend => "Sent · server copy unconfirmed".to_string(),
        DropReason::DraftAppendUnavailable => DRAFT_APPEND_UNAVAILABLE.into(),
        DropReason::DraftCleanup => "An older draft copy remains on the server".to_string(),
    }
}

fn unconfirmed_move_notice(session: &Session, outcome: UnconfirmedServerMove) -> (i64, Toast) {
    let action = if outcome.reason == DropReason::UnconfirmedReverse {
        "Server undo unconfirmed"
    } else {
        "Server move unconfirmed"
    };
    let mail = match outcome.subject.as_deref().map(str::trim) {
        Some("") => " for “(no subject)”".into(),
        Some(subject) => format!(
            " for “{}”",
            subject.split_whitespace().collect::<Vec<_>>().join(" ")
        ),
        None => String::new(),
    };
    let source = session.folder_text(&outcome.source_folder);
    let target = session.folder_text(&outcome.target_folder);
    let mut toast = Toast::plain(format!("{action}{mail} · {source} to {target}"), true);
    toast.hint = Some(("Esc".into(), " to dismiss"));
    (outcome.id, toast)
}

/// Height of one thread row. Rows never change height, so the list can
/// place, scroll to and animate any row from its index.
#[cfg(test)]
const ROW_PX: f32 = 68.0;
#[cfg(test)]
const ROW_INK_PX: f32 = 44.0;
#[cfg(test)]
const ROW_INK_INSET: f32 = 12.0;
#[cfg(test)]
const TEST_ROWS: Rows = density::Density::Comfortable.rows();
use crate::motion::LONG_GLIDE_PX;

const FIRST_PREVIEW_WAIT: Duration = Duration::from_millis(1500);
const ACCOUNT_SWITCH_ENTER_QUIET: Duration = Duration::from_millis(250);
const ACCOUNT_SWITCH_ENTER_MAX_FRAME: Duration = Duration::from_millis(120);
const ACCOUNT_SWITCH_ENTER_LIMIT: Duration = Duration::from_secs(1);
const ACCOUNT_READER_WAIT: Duration = Duration::from_millis(150);

struct AccountSwitchEnterGuard {
    remaining: Duration,
    last_frame: Option<Instant>,
    deadline: Instant,
}

impl AccountSwitchEnterGuard {
    fn new(now: Instant) -> Self {
        Self {
            remaining: ACCOUNT_SWITCH_ENTER_QUIET,
            last_frame: None,
            deadline: now + ACCOUNT_SWITCH_ENTER_LIMIT,
        }
    }

    fn frame(&mut self, now: Instant) -> bool {
        // Start on the incoming inbox's first frame. A late frame cannot
        // clear the guard ahead of key events queued while the UI stalled.
        if let Some(last) = self.last_frame.replace(now) {
            let elapsed = now.saturating_duration_since(last);
            self.remaining = self
                .remaining
                .saturating_sub(elapsed.min(ACCOUNT_SWITCH_ENTER_MAX_FRAME));
        }
        self.armed(now)
    }

    fn armed(&self, now: Instant) -> bool {
        now < self.deadline && !self.remaining.is_zero()
    }
}

enum AccountReaderArrival {
    Waiting(Instant),
    Fading(Transition),
}

#[derive(Default, PartialEq, Eq)]
enum FirstPreview {
    #[default]
    Off,
    Handoff,
    Waiting(Instant),
    AllowPending,
}

impl FirstPreview {
    fn finish_handoff(&mut self, now: Instant) -> bool {
        if *self == Self::Handoff {
            *self = Self::Waiting(now + FIRST_PREVIEW_WAIT);
            return true;
        }
        false
    }

    fn waits_for_body(&self) -> bool {
        matches!(self, Self::Handoff | Self::Waiting(_))
    }

    fn allow_pending(&mut self) -> bool {
        if self.waits_for_body() {
            *self = Self::AllowPending;
            return true;
        }
        false
    }

    fn sync_changed(&mut self, sync: &SyncKind) -> bool {
        !matches!(sync, SyncKind::Connecting | SyncKind::Syncing { .. }) && self.allow_pending()
    }

    fn expire(&mut self, now: Instant) -> bool {
        matches!(self, Self::Waiting(deadline) if now >= *deadline) && self.allow_pending()
    }

    fn take(&mut self) -> bool {
        std::mem::take(self) != Self::Off
    }
}

/// A multi-click stays with its disclosure as successive releases reflow the card.
struct RecipientClick {
    message: String,
    down: MouseDownEvent,
    awaiting_release: bool,
}

impl RecipientClick {
    fn moved(&self, position: gpui::Point<Pixels>) -> bool {
        (position - self.down.position).magnitude() > 3.
    }
}

struct Inbox {
    all_inboxes: Option<all_inboxes::AllInboxes>,
    focus: FocusHandle,
    notifications: Option<crate::notifications::Queue>,
    pending_activation: Option<crate::notifications::Activation>,
    notification_toast: Option<(String, bool)>,
    window_active: bool,
    /// The mailbox connection's own thread. The window never calls SQLite.
    store: StoreClient,
    startup_crash: Option<std::path::PathBuf>,
    worker_restart_notice: Option<(Worker, u64)>,
    server_move_notices: Vec<(i64, Toast)>,
    dismissed_server_moves: HashSet<i64>,
    visible_server_move: Option<i64>,
    /// Cursor observed before the first inbox read, consumed after it paints.
    cid_repair: Option<futures::channel::oneshot::Receiver<fell_core::Result<CidRepairProgress>>>,
    account_id: AccountId,
    attachment_fetcher: Fetcher,
    attachment_busy: bool,
    attachment_retry: Option<AttachmentRequest>,
    attachment_download: Option<(String, String, Download)>,
    attachment_metadata: attachment_chips::MetadataMotion,
    failed_attachments: HashMap<(String, String), attachment_actions::FailedAction>,
    reveal_attachment: bool,
    forwarding_attachments: bool,
    note_view: agent_notes::NoteView,
    /// The agent panel's harnesses and drawing state.
    agent: agent_panel::AgentView,
    conv_note_slot: bool,
    instant_conversation_scroll: bool,
    reader_column_settle: ColumnSettle,
    note_pin: agent_notes::NotePin,
    note_band: Pixels,
    note_visit: Option<NoteVisit>,
    note_in_flight: Option<i64>,
    /// Note snapshots older than a completed local decision cannot paint.
    note_generation: u64,
    session: Session,
    theme: Theme,
    setup_exit: Option<(gpui::Entity<Onboarding>, LayerSwap)>,
    first_preview: FirstPreview,
    waiting_for_first_rows: bool,
    waiting_for_inbox_total: bool,
    status_labels: StatusLabels,
    reader_links: reader_links::ReaderLinks,
    list_scroll: UniformListScrollHandle,
    conv_scroll: ScrollHandle,
    native_scroll_adjustment: Rc<Cell<Option<gpui::Pixels>>>,
    /// Text selected in the reader.
    reader_selection: crate::render::ReaderSelection,
    recipient_click: Option<RecipientClick>,
    /// A count typed in reader visual mode, as in `3w`.
    visual_count: usize,
    /// The thread a `v` or `gv` from the list waits on, until its reader
    /// shows, and which of them it was.
    pending_visual: Option<(String, crate::render::VisualStart)>,
    /// Keys typed while a visual start waits for its text, replayed in
    /// visual mode once it starts, as Vim would have read them (#576).
    held_visual_keys: std::collections::VecDeque<KeyDownEvent>,
    /// The thread the waiting visual start is for.
    visual_start_thread: Option<String>,
    /// The conversation's scroll offset as the last frame drew it: where
    /// the reader's lines are, for paging.
    conv_drawn_y: f32,
    /// A prefix typed in visual mode, such as the `g` of `gg`, waiting for
    /// the key that completes it.
    visual_pending: reader_selection::VisualPending,
    // Keep the extra scroll range on the first preview thread after input,
    // so taking over the reader cannot clamp the viewport and jump.
    preview_padding: bool,
    preview_laid_out: bool,
    // Retain the scroll range after reader input releases the header anchor.
    // Removing it on a click or scroll would clamp the shorter card and jump.
    renderer_tail: Option<(String, gpui::Pixels)>,
    tail_card_height: Rc<Cell<gpui::Pixels>>,
    palette_scroll: ScrollHandle,
    folder_scroll: ScrollHandle,
    agents_scroll: ScrollHandle,
    agents_motion: agents::AgentMotion,
    activity_scroll: ScrollHandle,
    activity_motion: activity::ActivityMotion,
    help_scroll: help::HelpScroll,
    settings_view: settings::View,
    snooze_clock: Option<gpui::Task<()>>,
    search_view: search::SearchView,
    search_preview: gpui::Entity<search::CachedPreview>,
    search_rows: gpui::Entity<search::CachedRows>,
    conversation_revision: u64,
    /// The list's share of the window, as drawn this frame.
    split: f32,
    /// The divider moving to a split that changed in Settings.
    split_shift: Option<(f32, f32, Transition)>,
    /// Dragged splits sent to settings.toml and not yet read back.
    split_saves: usize,
    /// The divider is pressed.
    dragging: bool,
    /// The pressed divider has moved: its split is the user's until saved.
    dragged: bool,
    /// The thread rows' metrics as drawn this frame.
    rows: Rows,
    /// The rows moving to a density that changed in Settings.
    density_shift: Option<(Rows, Rows, Transition)>,
    open_thread: Option<String>,
    /// The open thread's subject when its messages arrived, for when its
    /// row has left the list (an archive) before the next thread's arrive.
    open_subject: String,
    opening_reader: Option<OpeningReader>,
    /// A body fill in a short conversation can reveal the newest message
    /// once the new bodies are laid out.
    reveal: Reveal,
    /// Latest body-only read, applied together with its scroll correction.
    body_refresh: BodyRefresh,
    pending_bodies: PendingBodies,
    body_landing: Option<(gpui::Pixels, Transition)>,
    /// The scroll handle has bounds for this conversation's current messages.
    conv_layout_current: bool,
    painted_reader: Option<ReaderLayout>,
    sent_arrival_anchor: Option<ScrollAnchor>,
    regroup_to: Option<ThreadId>,
    regroup_motion: Option<threading::RegroupMotion>,
    regroup_selection: Option<threading::RegroupSelection>,
    merge_feedback_at: Option<Instant>,
    /// Background sync for the account file. `None` for the demo mailbox.
    sync: Option<SyncHandle>,
    write_back_status: WriteBackStatus,
    dismissed_write_back_notices: HashSet<i64>,
    held_changes: usize,
    retired: bool,
    compose_ready: futures::future::Shared<futures::channel::oneshot::Receiver<()>>,
    account_arrival: Option<Transition>,
    account_header_leaving: Option<(String, String)>,
    account_reader_arrival: Option<AccountReaderArrival>,
    switch_enter_guard: Option<AccountSwitchEnterGuard>,
    legacy_account_focus: Option<usize>,
    /// Visible label rows as they looked in the last list prepaint.
    painted_list_rows: Vec<LeavingRow>,
    leaving_rows: Option<Arc<[LeavingRow]>>,
    folder_leaving_rows: Option<Arc<[LeavingRow]>>,
    /// Paint-only reader when the last rows leave a label list.
    leaving_reader: Option<Rc<LeavingReader>>,
    waiting_all_reader: Option<WaitingReader>,
    picker_reader: Option<Rc<LeavingReader>>,
    /// Keep the rendered body the reader saw before Move closed.
    picker_web: HashMap<String, web_mail::Frame>,
    /// One folder read at a time is on the store thread.
    read_in_flight: bool,
    /// The read in flight was only a sync refresh, on the background lane.
    refresh_in_flight: bool,
    /// Bumped by every folder read. A read the user superseded is dropped.
    read_gen: u64,
    /// Asked for while a read or undo was in flight. Issued when it lands.
    read_wanted: Option<ReadIntent>,
    /// An in-flight read can already see rows restored on the store thread.
    /// Wait for the undo reply so those rows arrive with their selection.
    undos_in_flight: usize,
    /// An Undo supersedes the notice for the latest picker Move.
    picker_move_undo: Option<Rc<Cell<bool>>>,
    /// Threads taken out of the list whose archive or move has not landed.
    /// A read that started before the write cannot paint them back.
    pending_removals: std::collections::HashSet<String>,
    /// Flag edits on loaded rows, kept until a page requested after the write lands.
    pending_flags: HashMap<String, PendingRowFlags>,
    pending_labels: PendingLabels,
    label_targets_read: u64,
    /// Bumped by every read or star write.
    flag_gen: u64,
    /// Names and subject widths of the rows on screen, kept so a row
    /// marked read or unread does not move.
    row_widths: RowWidths,
    /// Bumped by every conversation read. The store thread skips a read that
    /// is already stale, so holding `j` does not build a backlog.
    conv_gen: Arc<AtomicU64>,
    /// Where `c` keeps a new draft, or why the workspace is unavailable.
    draft_home: Result<DraftHome, String>,
    reviews: Option<gpui::Task<()>>,
    opening_draft: Option<OpeningServerDraft>,
    /// The compose drafts at the top of the Drafts list, as last read.
    drafts: Vec<DraftSummary>,
    /// Transitions running in this window. See [`crate::motion`].
    motion: InboxMotion,
    /// The time this frame draws at, so every part of it agrees.
    frame_now: Instant,
    /// `FELL_FRAME_LOG`: frame times, for the key-to-frame budget.
    frames: Option<SharedFrameLog>,
    frame_readout: frame_readout::FrameReadout,
    /// The folder's last rows and their thread, read ahead for a `G` and
    /// drawn unseen once ([`Self::warm_layer`]).
    warm: Option<Warm>,
    /// The folder the last rows were read ahead for.
    warmed_folder: Option<String>,
    warm_bottom_pending: bool,
    warm_selected: bool,
    warm_idle_since: Instant,
    warm_wake: Option<gpui::Task<()>>,
    /// Prepared HTML bodies by message id, so reopening prepares nothing.
    bodies: BodyCache,
    /// Each account owns its reader snapshots, consent and view overrides.
    web_mail: web_mail::Reader,
    /// Body revisions to load for the current conversation and work in flight.
    body_loads: BodyLoads,
    /// Messages whose parts were asked of sync, and what came back.
    reader_fetcher: Option<reader_body_worker::Handle>,
    reader_bodies: ReaderBodies,
    /// The reader's message to hold at the top of the conversation until
    /// they scroll it. See [`Inbox::hold_landing`].
    landing: ReaderLanding,
}

/// What a `G` will show, read ahead: the folder's last rows and the
/// conversation of the last one.
struct Warm {
    folder: String,
    rows: Vec<ThreadRow>,
    subject: String,
    messages: Vec<ConvMessage>,
    /// Draw one row or one conversation card in each idle frame.
    rows_drawn: usize,
    messages_drawn: usize,
}

const SELECTED_WARM_IDLE: Duration = Duration::from_millis(150);
const BOTTOM_WARM_IDLE: Duration = Duration::from_millis(250);
const WARM_READER_CARDS: usize = 4;

const DRAFT_MAILBOX_UNAVAILABLE: &str = "The mailbox did not open, so a draft has nowhere to go";

impl Inbox {
    fn account_setup_handoff(&mut self, setup: gpui::Entity<Onboarding>) {
        self.first_preview = FirstPreview::Handoff;
        self.waiting_for_first_rows = true;
        self.waiting_for_inbox_total = true;
        let now = self.motion.clock.now();
        self.motion
            .observe_header(&self.session.list_folder, None, None, now);
        self.setup_exit = LayerSwap::start(self.motion.motion, now, motion::QUICK, motion::FADE)
            .map(|swap| (setup, swap));
    }

    fn with_startup(
        startup: mailbox::Startup,
        demo: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_store(startup, demo, window, None, cx)
    }

    fn with_store(
        startup: mailbox::Startup,
        demo: bool,
        window: Option<&mut Window>,
        shared_store: Option<StoreClient>,
        cx: &mut Context<Self>,
    ) -> Self {
        let config = startup.config.clone();
        let legacy = crate::settings::Values {
            which_key_ms: startup.keymap.which_key_ms,
            read_dwell_ms: startup.read_dwell_ms,
            pane_split: crate::settings::split_thousandths(startup.split),
            notifications: config
                .as_ref()
                .map_or_else(Default::default, |config| config.notifications),
            ..Default::default()
        };
        let settings = crate::settings::Snapshot::read(crate::settings::path().as_deref(), legacy);
        let values = settings.values;
        let theme = theme::load_with(values);
        let path = startup.path.clone();
        let draft_home = startup
            .path
            .clone()
            .map_err(|_| DRAFT_MAILBOX_UNAVAILABLE.into())
            .and_then(|path| DraftHome::real(path).map_err(|err| err.to_string()));
        let (notices, store_restarts) = futures::channel::mpsc::unbounded();
        let (store, ready) = match shared_store {
            Some(store) => (store, None),
            None => {
                let config = config.clone();
                let (store, ready) = StoreClient::spawn(
                    move || mailbox::open_registered_store(path.clone(), config.as_ref(), demo),
                    notices,
                );
                (store, Some(ready))
            }
        };
        let (name, email) = match &config {
            Some(config) => {
                let account = config.account();
                (account.display_name, account.email)
            }
            None => (String::new(), String::new()),
        };
        let initial = if config.is_some() {
            SyncKind::Connecting
        } else {
            SyncKind::LocalOffline
        };
        let motion = Motion::for_preference(values.reduce_motion);
        let mut session = Session::new(name, email, initial, startup.keymap);
        session.loading = true;
        session.read_dwell_ms = values.read_dwell_ms;
        session.keymap.which_key_ms = values.which_key_ms;
        session.notification_mode = Some(values.notifications);
        if let Some(error) = startup.error {
            session.record_startup_error(error);
        }
        let reader = cx.entity().downgrade();
        let window_active = window
            .as_ref()
            .is_some_and(|window| window.is_window_active());
        let notifications = config.as_ref().zip(window).map(|(config, window)| {
            let (queue, invoked) = crate::notifications::start(
                window_active,
                values.notifications,
                store.clone(),
                config.account().id,
            );
            Self::watch_notifications(window.window_handle(), invoked, cx);
            cx.observe_window_activation(window, |inbox, window, cx| {
                if accounts::active_inbox(window, cx).as_ref() == Some(&cx.entity()) {
                    inbox.notification_window_activation(window, cx);
                }
            })
            .detach();
            queue
        });
        let (compose_ready_tx, compose_ready) = futures::channel::oneshot::channel();
        let mut inbox = Self {
            all_inboxes: None,
            focus: cx.focus_handle(),
            notifications,
            pending_activation: None,
            notification_toast: None,
            window_active,
            account_id: config
                .as_ref()
                .map(|config| config.account().id)
                .unwrap_or_else(|| AccountId(String::new())),
            attachment_fetcher: Fetcher::new(config.clone(), startup.path.clone().ok()),
            attachment_busy: false,
            attachment_retry: None,
            attachment_download: None,
            attachment_metadata: attachment_chips::MetadataMotion::default(),
            failed_attachments: HashMap::new(),
            reveal_attachment: false,
            forwarding_attachments: false,
            note_view: agent_notes::NoteView::default(),
            agent: agent_panel::AgentView::new(values.agent_panel_width),
            conv_note_slot: false,
            instant_conversation_scroll: false,
            reader_column_settle: ColumnSettle::default(),
            note_pin: agent_notes::NotePin::default(),
            note_band: px(0.),
            note_visit: None,
            note_in_flight: None,
            note_generation: 0,
            session,
            setup_exit: None,
            first_preview: FirstPreview::Off,
            waiting_for_first_rows: false,
            waiting_for_inbox_total: false,
            status_labels: StatusLabels::default(),
            reader_links: reader_links::ReaderLinks::default(),
            store,
            startup_crash: None,
            worker_restart_notice: None,
            server_move_notices: Vec::new(),
            dismissed_server_moves: HashSet::new(),
            visible_server_move: None,
            cid_repair: None,
            theme,
            list_scroll: UniformListScrollHandle::new(),
            conv_scroll: ScrollHandle::new(),
            native_scroll_adjustment: Rc::default(),
            reader_selection: crate::render::ReaderSelection::default(),
            recipient_click: None,
            visual_count: 0,
            pending_visual: None,
            held_visual_keys: Default::default(),
            visual_start_thread: None,
            conv_drawn_y: 0.,
            visual_pending: Default::default(),
            preview_padding: false,
            preview_laid_out: false,
            renderer_tail: None,
            tail_card_height: Rc::default(),
            palette_scroll: ScrollHandle::new(),
            folder_scroll: ScrollHandle::new(),
            agents_scroll: ScrollHandle::new(),
            agents_motion: agents::AgentMotion::default(),
            activity_scroll: ScrollHandle::new(),
            activity_motion: activity::ActivityMotion::default(),
            help_scroll: help::HelpScroll::default(),
            settings_view: settings::View::new(settings, config.as_ref()),
            snooze_clock: None,
            search_view: search::SearchView::default(),
            search_preview: cx.new(|_| search::CachedPreview::new(reader.clone())),
            search_rows: cx.new(|_| search::CachedRows(reader)),
            conversation_revision: 0,
            split: f32::from(values.pane_split) / 1000.0,
            split_shift: None,
            split_saves: 0,
            dragging: false,
            dragged: false,
            rows: values.density.rows(),
            density_shift: None,
            open_thread: None,
            open_subject: String::new(),
            opening_reader: None,
            reveal: Reveal::Waiting,
            body_refresh: BodyRefresh::default(),
            pending_bodies: PendingBodies::default(),
            body_landing: None,
            conv_layout_current: false,
            painted_reader: None,
            sent_arrival_anchor: None,
            regroup_to: None,
            regroup_motion: None,
            regroup_selection: None,
            merge_feedback_at: None,
            sync: None,
            write_back_status: WriteBackStatus::default(),
            dismissed_write_back_notices: HashSet::new(),
            held_changes: 0,
            retired: false,
            compose_ready: futures::FutureExt::shared(compose_ready),
            account_arrival: None,
            account_header_leaving: None,
            account_reader_arrival: None,
            switch_enter_guard: None,
            legacy_account_focus: None,
            painted_list_rows: Vec::new(),
            leaving_rows: None,
            folder_leaving_rows: None,
            leaving_reader: None,
            waiting_all_reader: None,
            picker_reader: None,
            picker_web: HashMap::new(),
            read_in_flight: false,
            refresh_in_flight: false,
            read_gen: 0,
            read_wanted: None,
            undos_in_flight: 0,
            picker_move_undo: None,
            pending_removals: std::collections::HashSet::new(),
            pending_flags: std::collections::HashMap::new(),
            pending_labels: PendingLabels::default(),
            label_targets_read: 0,
            flag_gen: 0,
            row_widths: RowWidths::new(motion),
            conv_gen: Arc::new(AtomicU64::new(0)),
            draft_home,
            reviews: None,
            opening_draft: None,
            drafts: Vec::new(),
            motion: InboxMotion::new(motion),
            frame_now: Instant::now(),
            frames: FrameLog::from_env(),
            frame_readout: frame_readout::FrameReadout::default(),
            warm: None,
            warmed_folder: None,
            warm_bottom_pending: false,
            warm_selected: false,
            warm_idle_since: Instant::now(),
            warm_wake: None,
            bodies: BodyCache::default(),
            web_mail: web_mail::Reader::new(values.reading),
            body_loads: BodyLoads::default(),
            reader_fetcher: None,
            reader_bodies: ReaderBodies::default(),
            landing: ReaderLanding::default(),
        };
        let sync_with = config.zip(startup.path.ok());
        cx.on_release(|inbox, app| inbox.web_mail.release(app))
            .detach();
        if let Some(ready) = ready {
            cx.spawn(async move |this, cx| {
                let Ok(opened) = ready.await else {
                    return;
                };
                let _ = this.update(cx, |inbox, cx| {
                    if !inbox.retired {
                        inbox.on_store_ready(opened, sync_with, cx);
                    }
                });
                let _ = compose_ready_tx.send(());
            })
            .detach();
            inbox.show_crash_notice(cx);
            inbox.watch_store_restarts(store_restarts, cx);
            inbox.watch_notes(cx);
        } else {
            let _ = compose_ready_tx.send(());
        }
        inbox.refresh_settings_availability();
        inbox.watch_settings(legacy, cx);
        inbox.watch_dates(cx);
        inbox
    }

    fn adopt_account_view(&mut self, previous: &Self) {
        let mut session = previous.session.clone();
        session.reset_after_account_reload();
        session.account_name = std::mem::take(&mut self.session.account_name);
        session.account_email = std::mem::take(&mut self.session.account_email);
        session.startup_error = self.session.startup_error.take();
        session.sync = self.session.sync.clone();
        self.session = session;
        self.open_thread.clone_from(&previous.open_thread);
        self.open_subject.clone_from(&previous.open_subject);
        self.list_scroll = previous.list_scroll.clone();
        self.conv_scroll = previous.conv_scroll.clone();
        self.preview_laid_out = previous.preview_laid_out;
        self.reveal = previous.reveal;
        self.split = previous.split;
        self.split_shift = previous.split_shift;
        self.rows = previous.rows;
        self.density_shift = previous.density_shift;
        self.frames.clone_from(&previous.frames);
    }

    fn account_opacity(&self, now: Instant) -> f32 {
        motion::lerp(
            motion::ARRIVE_FROM,
            1.0,
            motion::progress(self.account_arrival.as_ref(), now),
        )
    }

    fn start_account_arrival(&mut self, real: Instant) {
        self.motion.clock.idle();
        let now = self.motion.clock.now_at(real);
        self.account_arrival = self.motion.motion.start(motion::FADE, now);
        self.account_reader_arrival = self.account_arrival.map(|fade| {
            if self.account_reader_ready() {
                AccountReaderArrival::Fading(fade)
            } else {
                AccountReaderArrival::Waiting(real + ACCOUNT_READER_WAIT)
            }
        });
    }

    fn account_reader_ready(&self) -> bool {
        !self.session.loading
            && self.open_thread == self.session.cursor_id
            && !self.session.cursor_awaits_body()
            && self
                .session
                .messages
                .get(self.session.message_cursor)
                .is_none_or(|message| !self.body_loads.awaiting(&message.id))
    }

    fn account_reader_opacity(&mut self, real: Instant, now: Instant) -> Option<f32> {
        if let Some(AccountReaderArrival::Waiting(until)) = self.account_reader_arrival
            && (real >= until || self.account_reader_ready())
        {
            self.account_reader_arrival = self
                .motion
                .motion
                .start(motion::FADE, now)
                .map(AccountReaderArrival::Fading);
        }
        match self.account_reader_arrival {
            Some(AccountReaderArrival::Waiting(_)) => Some(motion::ARRIVE_FROM),
            Some(AccountReaderArrival::Fading(fade)) if fade.running(now) => {
                Some(motion::lerp(motion::ARRIVE_FROM, 1.0, fade.progress(now)))
            }
            _ => {
                self.account_reader_arrival = None;
                None
            }
        }
    }

    fn refresh_reply_checks(&self, ids: Vec<fell_core::MessageId>, cx: &mut Context<Self>) {
        if ids.is_empty() {
            return;
        }
        let account = self.account_id.clone();
        let self_account = account.clone();
        let read = self.store.call(move |store| {
            let mut verified = Vec::new();
            for id in ids {
                if store
                    .message_summary(&account, &id)?
                    .is_some_and(|parent| parent.reply_to.is_some())
                {
                    verified.push(id);
                }
            }
            Ok::<_, fell_core::Error>(verified)
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(verified)) = read.await
                && !verified.is_empty()
            {
                let _ = this.update(cx, |_, cx| {
                    cx.global_mut::<ReplyChecks>()
                        .for_account_mut(&self_account)
                        .apply(fell_core::ReplyToProgress::Verified(verified));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn on_store_ready(
        &mut self,
        opened: mailbox::Opened,
        sync_with: Option<(AccountConfig, std::path::PathBuf)>,
        cx: &mut Context<Self>,
    ) {
        if let Some(trace) = cx.try_global::<UiTrace>() {
            trace.store_opened(opened.error.as_deref());
        }
        self.web_mail.release(cx);
        self.web_mail = web_mail::Reader::new(self.web_mail.reading);
        self.account_id = opened.account.id.clone();
        cx.default_global::<crate::compose_ui::RecipientStore>()
            .0
            .insert(self.account_id.clone(), self.store.clone());
        self.web_mail.trusted_delivery = sync_with
            .as_ref()
            .is_some_and(|(config, _)| config.trust_verified_sender_header);
        if opened.sync != SyncKind::StoreError {
            let account = self.account_id.clone();
            let prefs = self.store.call(move |store| store.sender_reading(&account));
            cx.spawn(async move |this, cx| {
                if let Ok(Ok(prefs)) = prefs.await {
                    let _ = this.update(cx, |inbox, cx| {
                        for (sender, choice) in prefs {
                            inbox.web_mail.preferences.entry(sender).or_insert(choice);
                        }
                        cx.notify();
                    });
                }
            })
            .detach();
            crate::render::webview::prewarm();
        }
        self.session.account_name = opened.account.display_name.clone();
        self.session.account_email = opened.account.email.clone();
        if let Some(error) = opened.error {
            let joined = match self.session.startup_error.take() {
                Some(earlier) => format!("{earlier}\n{error}"),
                None => error,
            };
            self.session.record_startup_error(joined);
        }
        let store_failed = opened.sync == SyncKind::StoreError;
        if store_failed {
            // The window reads a stand-in; a draft kept there would be lost.
            self.draft_home = Err(DRAFT_MAILBOX_UNAVAILABLE.into());
        }
        self.session.sync = opened.sync;
        self.first_preview.sync_changed(&self.session.sync);
        cx.default_global::<ReplyChecks>()
            .for_account_mut(&self.account_id)
            .start(self.account_id.clone(), sync_with.is_none() || store_failed);
        if !store_failed {
            self.cid_repair = Some(self.store.call(fell_core::Store::cid_repair_progress));
        }
        // Sync opens its own connection only after this one finished opening
        // and migrating the file, so the two never race for the first lock.
        if !store_failed && let Some((config, path)) = sync_with {
            let write_back = config.write_back;
            self.reader_fetcher = Some(reader_body_worker::start(config.clone(), path.clone()));
            let (handle, events) = sync_worker::start(config, path, self.notifications.clone());
            if write_back && let Some(drafts) = cx.try_global::<crate::draft_host::AgentDrafts>() {
                let sync = handle.clone();
                drafts
                    .0
                    .on_server_draft_queued(self.account_id.clone(), move || sync.write_back_now());
            }
            self.sync = Some(handle);
            self.watch_sync(events, cx);
        }
        self.request_threads(ReadIntent::default(), cx);
        self.search_store_ready(cx);
        self.watch_reviews(cx);
        cx.notify();
    }

    fn repair_cached_cids(
        &self,
        start: futures::channel::oneshot::Receiver<fell_core::Result<CidRepairProgress>>,
        cx: &mut Context<Self>,
    ) {
        use std::time::Duration;

        cx.spawn(async move |this, cx| {
            let mut progress = match start.await {
                Ok(Ok(progress)) => progress,
                Ok(Err(err)) => {
                    fell_core::diagnostic!(
                        WARN,
                        "Could not check cached CID roles",
                        error = &err as &dyn std::error::Error
                    );
                    return;
                }
                Err(_) => return,
            };
            let mut retry = false;
            while !progress.is_done() {
                // Give folder reads and waiting writers a turn between slices.
                let pause = if retry {
                    Duration::from_secs(1)
                } else {
                    Duration::from_millis(16)
                };
                cx.background_executor().timer(pause).await;
                let Ok(reply) = this.update(cx, |inbox, _| {
                    inbox
                        .store
                        .call_maintenance(move |store| store.repair_cid_batch(progress))
                }) else {
                    return;
                };
                let batch = match reply.await {
                    Ok(Ok(batch)) => batch,
                    Ok(Err(err)) => {
                        if !retry {
                            fell_core::diagnostic!(
                                WARN,
                                "Could not repair cached CID roles",
                                error = &err as &dyn std::error::Error
                            );
                        }
                        retry = true;
                        continue;
                    }
                    Err(error @ MaintenanceError::BackgroundUnavailable(_)) => {
                        fell_core::diagnostic!(
                            WARN,
                            "Could not repair cached CID roles",
                            error = &error as &dyn std::error::Error
                        );
                        return;
                    }
                    Err(MaintenanceError::Canceled) => return,
                };
                progress = batch.progress;
                retry = false;
                if (batch.external_progress || !batch.changed_threads.is_empty())
                    && this
                        .update(cx, |inbox, cx| inbox.cid_roles_changed(&batch, cx))
                        .is_err()
                {
                    return;
                }
            }
        })
        .detach();
    }

    fn cid_roles_changed(&mut self, batch: &CidRepairBatch, cx: &mut Context<Self>) {
        let any_changed = |id: &str| {
            batch
                .changed_threads
                .iter()
                .any(|(account, thread)| account == &self.account_id && thread.as_str() == id)
        };
        let refresh_open =
            batch.external_progress || self.session.cursor_id.as_deref().is_some_and(any_changed);
        if refresh_open
            || self.session.threads.iter().any(|row| any_changed(&row.id))
            || (self.read_in_flight
                && batch
                    .changed_threads
                    .iter()
                    .any(|(account, _)| account == &self.account_id))
        {
            self.request_threads(
                ReadIntent {
                    refresh_open,
                    ..ReadIntent::default()
                },
                cx,
            );
        }
    }

    /// Apply sync status as soon as it arrives. The sync thread writes the
    /// store; the window only asks its store thread to reread the folder.
    fn watch_sync(
        &self,
        mut events: futures::channel::mpsc::UnboundedReceiver<sync_worker::SyncEvent>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                let alive = this
                    .update(cx, |inbox, cx| {
                        let kind = match event {
                            SyncEvent::Status(kind) => kind,
                            SyncEvent::WriteBackStatus(mut status) => {
                                // The sync thread may have read this before
                                // the store acknowledged the notices.
                                omit_dismissed_write_back_notices(
                                    &mut status,
                                    &mut inbox.dismissed_write_back_notices,
                                );
                                inbox.set_write_back_status(status);
                                cx.notify();
                                return;
                            }
                            SyncEvent::UnconfirmedServerMoves(moves) => {
                                inbox.server_move_notices = moves
                                    .into_iter()
                                    .filter(|outcome| {
                                        !inbox.dismissed_server_moves.contains(&outcome.id)
                                    })
                                    .map(|outcome| unconfirmed_move_notice(&inbox.session, outcome))
                                    .collect();
                                cx.notify();
                                return;
                            }
                            SyncEvent::HeldChanges(count) => {
                                if count > inbox.held_changes {
                                    use crate::model::settings::{Page, Section};
                                    let mut notice = accounts::held_changes_label(count);
                                    if inbox.session.overlay != Overlay::Settings
                                        || inbox.session.settings_nav.page
                                            != Page::Section(Section::Accounts)
                                    {
                                        notice.push_str(" · Settings → Accounts");
                                    }
                                    inbox.session.show_toast(notice, true);
                                }
                                inbox.held_changes = count;
                                cx.notify();
                                return;
                            }
                            SyncEvent::HeldAction { result, resend } => {
                                let (text, error) = match (result, resend) {
                                    (Ok(0), true) => {
                                        ("No matching messages found for resend".into(), true)
                                    }
                                    (Ok(1), true) => ("Resent 1 change".into(), false),
                                    (Ok(count), true) => (format!("Resent {count} changes"), false),
                                    (Ok(1), false) => ("Discarded 1 unsynced change".into(), false),
                                    (Ok(count), false) => {
                                        (format!("Discarded {count} unsynced changes"), false)
                                    }
                                    (Err(error), _) => (
                                        format!("Couldn't update unsynced changes · {error}"),
                                        true,
                                    ),
                                };
                                inbox.session.show_toast(text, error);
                                inbox.request_threads(
                                    ReadIntent {
                                        refresh_open: true,
                                        ..ReadIntent::default()
                                    },
                                    cx,
                                );
                                cx.notify();
                                return;
                            }
                            SyncEvent::Worker(event) => {
                                inbox.apply_worker_event(event, cx);
                                return;
                            }
                            SyncEvent::ReplyTo(progress) => {
                                let finished =
                                    matches!(progress, fell_core::ReplyToProgress::Finished);
                                cx.global_mut::<ReplyChecks>()
                                    .for_account_mut(&inbox.account_id)
                                    .apply(progress);
                                if finished {
                                    // Also resolve watched drafts whose parent has since become an alias.
                                    inbox.refresh_reply_checks(
                                        cx.global::<ReplyChecks>().pending(&inbox.account_id),
                                        cx,
                                    );
                                }
                                cx.notify();
                                return;
                            }
                            SyncEvent::SendsConfirmed(ids) => {
                                if let Some(drafts) =
                                    cx.try_global::<crate::draft_host::AgentDrafts>()
                                {
                                    drafts.0.confirm_synced_sends(&inbox.account_id, &ids);
                                }
                                return;
                            }
                            SyncEvent::WriteBackNotice {
                                mut dropped,
                                flag_recovery_delayed,
                                sent_append_delayed,
                                draft_append_delayed,
                                draft_append_recovered,
                                draft_copy_placed,
                            } => {
                                let sent_failed = dropped
                                    .iter()
                                    .any(|write| write.kind == OutboxKind::AppendSent);
                                let cleanup_failed = dropped
                                    .iter()
                                    .any(|write| write.reason == DropReason::DraftCleanup);
                                let draft_append_unavailable = dropped.iter().any(|write| {
                                    write.reason == DropReason::DraftAppendUnavailable
                                });
                                let draft_failed = dropped.iter().any(|write| {
                                    write.kind == OutboxKind::AppendDraft
                                        && !matches!(
                                            write.reason,
                                            DropReason::DraftCleanup
                                                | DropReason::DraftAppendUnavailable
                                        )
                                });
                                if (draft_copy_placed
                                    || draft_append_delayed
                                    || draft_failed
                                    || draft_append_unavailable)
                                    && inbox.session.in_drafts()
                                {
                                    inbox.request_threads(ReadIntent::default(), cx);
                                }
                                if dropped
                                    .iter()
                                    .any(|write| write.reason == DropReason::MoveRestored)
                                {
                                    inbox.request_threads(
                                        ReadIntent {
                                            refresh_open: true,
                                            ..ReadIntent::default()
                                        },
                                        cx,
                                    );
                                }
                                dropped.retain(|write| {
                                    write.reason != DropReason::UnconfirmedReverse
                                        && !matches!(
                                            write.kind,
                                            OutboxKind::AppendSent
                                                | OutboxKind::AppendDraft
                                                | OutboxKind::DeleteDraft
                                        )
                                });
                                let mut lines = Vec::new();
                                let local_save_failed =
                                    inbox.session.status_notice().is_some_and(|notice| {
                                        notice.text == fell_core::compose::LOCAL_SENT_COPY_FAILED
                                    });
                                if sent_failed {
                                    lines.push("Sent · server copy unconfirmed".to_string());
                                }
                                if cleanup_failed {
                                    lines.push("An older draft copy may still be in Drafts".into());
                                }
                                if draft_append_unavailable {
                                    lines.push(DRAFT_APPEND_UNAVAILABLE.into());
                                }
                                if !dropped.is_empty() || flag_recovery_delayed {
                                    lines.push(write_back_notice(
                                        &inbox.session,
                                        &dropped,
                                        flag_recovery_delayed,
                                    ));
                                }
                                let draft_status = if draft_failed {
                                    Some(fell_core::compose::DraftSaveStatus::ServerFailed)
                                } else if draft_append_delayed {
                                    Some(fell_core::compose::DraftSaveStatus::ServerRetrying)
                                } else if draft_append_recovered {
                                    Some(fell_core::compose::DraftSaveStatus::Server)
                                } else {
                                    None
                                };
                                if let Some(status) = draft_status {
                                    inbox.apply_draft_write_notice(status, lines, cx);
                                    return;
                                }
                                if !lines.is_empty() {
                                    inbox.session.show_toast(lines.join(" · "), true);
                                } else if sent_append_delayed && !local_save_failed {
                                    inbox
                                        .session
                                        .show_toast("Sent · retrying server copy", false);
                                } else {
                                    return;
                                }
                                cx.notify();
                                return;
                            }
                            // Refresh list rows and the open thread when
                            // stored parts, state or previews change.
                            SyncEvent::BodiesStored
                            | SyncEvent::FlagsChanged
                            | SyncEvent::SnippetsStored => {
                                inbox.request_threads(
                                    ReadIntent {
                                        refresh_open: true,
                                        ..ReadIntent::default()
                                    },
                                    cx,
                                );
                                return;
                            }
                            SyncEvent::TrashExpungeAvailability(available) => {
                                inbox.session.set_trash_expunge_available(available);
                                cx.notify();
                                return;
                            }
                        };
                        let wrote = matches!(kind, SyncKind::Syncing { .. })
                            || matches!(kind, SyncKind::Synced { changed: true, .. });
                        if matches!(kind, SyncKind::Failed(_)) {
                            cx.global_mut::<ReplyChecks>()
                                .for_account_mut(&inbox.account_id)
                                .set_offline(true);
                        }
                        let active =
                            matches!(kind, SyncKind::Connecting | SyncKind::Syncing { .. });
                        if !active
                            || matches!(&kind, SyncKind::Syncing {
                            progress: Some(progress),
                            ..
                        } if progress.folder == inbox.session.roles.label("INBOX"))
                        {
                            inbox.waiting_for_inbox_total = false;
                        }
                        let finishing =
                            !active && matches!(inbox.session.sync, SyncKind::Syncing { .. });
                        if finishing {
                            inbox
                                .pending_bodies
                                .wait_for_read(inbox.conv_gen.load(Ordering::SeqCst));
                        }
                        if matches!(kind, SyncKind::Synced { .. }) {
                            cx.global_mut::<ReplyChecks>()
                                .for_account_mut(&inbox.account_id)
                                .set_offline(false);
                            if wrote {
                                inbox.refresh_reply_checks(
                                    cx.global::<ReplyChecks>().pending(&inbox.account_id),
                                    cx,
                                );
                            }
                            inbox.reader_bodies.failed.retain(|_, failure| {
                                !matches!(failure, reader_body_worker::Failure::Connection)
                            });
                        }
                        let open_pending = inbox.first_preview.sync_changed(&kind);
                        let failed =
                            matches!(kind, SyncKind::Failed(_)) && inbox.session.sync != kind;
                        inbox.session.apply_sync_status(kind);
                        if finishing && inbox.session.search.is_some() {
                            inbox.read_selected_messages(true, cx);
                        } else if wrote || finishing {
                            inbox.request_threads(
                                ReadIntent {
                                    refresh_open: true,
                                    ..ReadIntent::default()
                                },
                                cx,
                            );
                        } else if open_pending {
                            inbox.read_selected_messages(true, cx);
                        } else if failed {
                            inbox.notify_merged_inboxes(cx);
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    return;
                }
            }
            let _ = this.update(cx, |inbox, cx| {
                if inbox.first_preview.allow_pending() {
                    inbox.read_selected_messages(true, cx);
                }
            });
        })
        .detach();
    }

    /// Reread the folder on screen on the store thread. While one read is in
    /// flight, further requests merge into a single follow-up, so a burst of
    /// sync batches is one read and never a queue.
    fn notify_merged_inboxes(&self, cx: &mut Context<Self>) {
        if !self.session.all_inboxes
            && !self.retired
            && let Some(window) = cx.try_global::<InboxWindow>().copied()
        {
            let account = self.account_id.clone();
            let source = cx.entity();
            cx.defer(move |cx| {
                let _ = window.0.update(cx, |_, window, cx| {
                    accounts::refresh_all(&account, &source, window, cx);
                });
            });
        }
    }

    fn request_threads(&mut self, mut intent: ReadIntent, cx: &mut Context<Self>) {
        if self.session.loading || intent.changed || intent.refresh_open {
            self.notify_merged_inboxes(cx);
        }
        if self.opening_draft.is_some() && self.session.in_drafts() && !intent.switch {
            self.defer_folder_read(intent);
            return;
        }
        if self.session.search.is_some() {
            self.search_view.defer_folder_read(intent);
            return;
        }
        // A sync refresh in flight does not make the reader wait: their read
        // starts now on the interactive lane, and the refresh is dropped
        // when it lands. This read sees everything the refresh would have.
        let supersede = self.read_in_flight && self.refresh_in_flight && !intent.is_refresh();
        if self.undo_in_progress() || (self.read_in_flight && !supersede) {
            self.defer_folder_read(intent);
            return;
        }
        if let Some(earlier) = self.read_wanted.take() {
            intent = earlier.merge(intent);
        }
        // An interactive read that replaces a refresh picks up its body reread.
        intent.refresh_open |= supersede;
        self.read_in_flight = true;
        self.refresh_in_flight = intent.is_refresh();
        self.read_gen += 1;
        if self.session.all_inboxes {
            self.request_all_inboxes(intent, cx);
            return;
        }
        let generation = self.read_gen;
        let account = self.account_id.clone();
        let folder = self.session.folder.clone();
        let me = self.session.account_email.clone();
        let label = self.session.label_scope.clone();
        let reading_label = label.clone();
        let reading = folder.clone();
        let refresh_labels = self.session.loading || intent.changed || intent.is_refresh();
        let same_scope = folder == self.session.list_folder && label == self.session.list_label;
        // A folder the rows on screen do not come from opens at its top.
        let span = if let Some(key) = intent
            .select
            .as_ref()
            .filter(|_| intent.notification_pane.is_some())
        {
            FolderSpan::Window {
                first: Some(key.clone()),
                last: key.clone(),
                before: self.session.load_rows / 2,
                after: self.session.load_rows / 2,
            }
        } else if !same_scope || self.session.threads.is_empty() {
            FolderSpan::Top {
                rows: self.session.load_rows,
            }
        } else {
            self.session
                .span(intent.fetch, intent.select.as_ref(), self.visible_rows())
        };
        // The selected thread, unless the reader took it out of the list.
        let follow = self
            .session
            .cursor_id
            .clone()
            .filter(|id| same_scope && !self.pending_removals.contains(id));
        let read = move |store: &fell_core::Store| -> ThreadsResult {
            let follow = follow.map(ThreadId);
            let (page, followed) = if let Some(label) = &reading_label {
                store
                    .label_page(&account, label, &span, follow.as_ref())
                    .map_err(|err| err.to_string())?
            } else {
                let page = store
                    .folder_page(&account, &reading, &span)
                    .map_err(|err| err.to_string())?;
                let followed = follow
                    .as_ref()
                    .filter(|id| !page.threads.iter().any(|thread| &thread.thread_id == *id))
                    .and_then(|id| store.folder_key_of(&account, &reading, id).ok().flatten());
                (page, followed)
            };
            let names = store.folder_names(&account).unwrap_or_default();
            let labels = refresh_labels
                .then(|| store.list_labels(&account).ok())
                .flatten();
            let roles = store.folder_roles(&account).unwrap_or_default();
            let mut rows = present::folder_thread_rows(
                &page.threads,
                &me,
                if reading_label.is_none() {
                    &reading
                } else {
                    ""
                },
            );
            let unread = page.unread;
            let drafts = if reading_label.is_none() && roles.is(FolderRole::Drafts, &reading) {
                // Synced drafts name who they are to, and none is unread.
                let ids: Vec<ThreadId> = page
                    .threads
                    .iter()
                    .map(|thread| thread.thread_id.clone())
                    .collect();
                let previews = store
                    .synced_draft_previews(&account, &reading, &ids)
                    .unwrap_or_default();
                // The header shows no count in Drafts; the folder's own
                // count stays, so leaving Drafts never reads "0 unread".
                present::address_draft_rows(&mut rows, &previews, &me);
                store
                    .unsent_compose_drafts(&account)
                    .map_err(|err| err.to_string())?
            } else {
                Vec::new()
            };
            Ok(ListRead {
                rows,
                more_before: page.more_before,
                more_after: page.more_after,
                unread,
                names,
                labels,
                followed,
                drafts,
                roles,
                partial_notice: None,
            })
        };
        // Only sync asked: nobody is waiting, so keep the interactive lane
        // free for the conversation the reader opens next.
        let reply = if intent.is_refresh() {
            self.store.call_background(read)
        } else {
            self.store.call(read)
        };
        cx.spawn(async move |this, cx| {
            let result = reply
                .await
                .unwrap_or_else(|_| Err("Could not read this folder".into()));
            let _ = this.update(cx, |inbox, cx| {
                if inbox.read_gen == generation {
                    let log = inbox.frames.clone();
                    FrameLog::event(log.as_ref(), "rows", || {
                        inbox.read_landed((folder, label), result, intent, cx)
                    });
                }
            });
        })
        .detach();
    }

    fn defer_folder_read(&mut self, intent: ReadIntent) {
        self.read_wanted = Some(match self.read_wanted.take() {
            Some(earlier) => earlier.merge(intent),
            None => intent,
        });
    }

    fn read_landed(
        &mut self,
        scope: (String, Option<String>),
        result: ThreadsResult,
        intent: ReadIntent,
        cx: &mut Context<Self>,
    ) {
        self.read_in_flight = false;
        self.refresh_in_flight = false;
        if self.opening_draft.is_some()
            && self.session.in_drafts()
            && scope.0 == self.session.list_folder
            && scope.1 == self.session.list_label
            && !intent.switch
        {
            self.defer_folder_read(intent);
            return;
        }
        let wanted = self.read_wanted.take();
        if self.session.search.is_some() {
            let intent = match wanted {
                Some(next) => intent.merge(next),
                None => intent,
            };
            self.search_view.defer_folder_read(intent);
            return;
        }
        // A user action (switch, archive, move, undo) since this read started
        // makes it stale. Skip it and read again with both intents, so the
        // list never flashes a folder or a row the user already left.
        let stale = self.undo_in_progress()
            || scope.0 != self.session.folder
            || scope.1 != self.session.label_scope
            || wanted.as_ref().is_some_and(|next| !next.is_refresh());
        if stale {
            let merged = match wanted {
                Some(next) => intent.merge(next),
                None => intent,
            };
            self.request_threads(merged, cx);
            return;
        }
        let follow_up_pending = wanted.is_some();
        let wanted = wanted.map(|mut next| {
            next.refresh_open |= intent.refresh_open;
            next
        });
        self.show_threads(scope, result, intent, follow_up_pending, cx);
        // Only sync wrote while that read ran. Show it first, then read once
        // more, so a fast sync cannot starve the list.
        if let Some(next) = wanted {
            self.request_threads(next, cx);
        }
    }

    fn observe_list_header(&mut self, now: Instant) {
        let waiting_for_total = self.waiting_for_inbox_total
            && self
                .session
                .roles
                .is(FolderRole::Inbox, &self.session.list_folder);
        let unread = (!self.waiting_for_first_rows && !waiting_for_total)
            .then(|| self.session.unread_threads());
        self.motion.observe_header(
            &self.session.list_folder,
            self.session.list_label.as_deref(),
            unread,
            now,
        );
    }

    fn show_threads(
        &mut self,
        scope: (String, Option<String>),
        result: ThreadsResult,
        intent: ReadIntent,
        follow_up_pending: bool,
        cx: &mut Context<Self>,
    ) {
        let (folder, label) = scope;
        // Rows land, scroll and animate in their final height.
        self.settle_density();
        self.session.loading = false;
        let ListRead {
            rows: threads,
            more_before,
            more_after,
            mut unread,
            names,
            mut labels,
            followed,
            drafts,
            roles,
            partial_notice,
        } = match result {
            Ok(found) => found,
            Err(err) => {
                let now = self.motion.clock.now();
                self.motion.resume_list(now);
                self.session.all_inboxes_read_notice = None;
                if intent.switch {
                    self.session.folder = self.session.list_folder.clone();
                    self.session
                        .label_scope
                        .clone_from(&self.session.list_label);
                }
                self.session.fail_query(QueryFault::Folder, err);
                self.settle_pending_bodies();
                cx.notify();
                return;
            }
        };
        self.session.all_inboxes_read_notice = partial_notice;
        if let Some(trace) = cx.try_global::<UiTrace>() {
            trace.folder_ready();
        }
        self.session.clear_query_fault(QueryFault::Folder);
        // The person's drafts first, as the editor has them right now. They
        // sit above the folder's first row, so they show only when the rows
        // read reach the top of the folder.
        self.drafts = self.live_drafts(drafts, cx);
        let mut rows = if more_before {
            Vec::new()
        } else {
            present::draft_rows(&self.drafts)
        };
        rows.extend(threads);
        if !names.is_empty() {
            self.session.folders = names;
        }
        self.session.roles = roles;
        let switched = folder != self.session.list_folder || label != self.session.list_label;
        let had_store_rows = !rows.is_empty();
        let edges = prepare_list_rows(
            &mut rows,
            &mut unread,
            (!switched).then_some(&self.pending_removals),
            (more_before, more_after),
            label.is_some(),
        );
        self.pending_flags
            .retain(|_, flags| flags.land(self.read_gen));
        if !switched {
            for row in &mut rows {
                let Some(flags) = self.pending_flags.get(&row.id) else {
                    continue;
                };
                if let Some(flag) = &flags.unread
                    && row.unread != flag.value
                {
                    unread = if flag.value {
                        unread + 1
                    } else {
                        unread.saturating_sub(1)
                    };
                    row.unread = flag.value;
                }
                if let Some(flag) = &flags.starred {
                    row.starred = flag.value;
                }
            }
        }
        let Some((more_before, more_after)) = edges else {
            self.request_threads(
                ReadIntent {
                    fetch: Fetch {
                        jump: Some(crate::model::Jump::Top(self.session.load_rows)),
                        ..Fetch::default()
                    },
                    ..intent
                },
                cx,
            );
            return;
        };
        // New mail moved the selected thread outside the rows read (they do
        // not reach the top of the folder). Read the rows around it, as undo
        // does, instead of selecting whichever row took its place.
        let followed = followed.filter(|key| !self.pending_removals.contains(&key.thread_id.0));
        if !switched
            && intent.select.is_none()
            && let Some(key) = self.session.moved_selection(&rows, followed)
        {
            self.request_threads(
                ReadIntent {
                    select: Some(key),
                    ..intent
                },
                cx,
            );
            return;
        }
        self.pending_labels
            .land(self.read_gen, &mut rows, labels.as_mut(), label.as_deref());
        if let Some(labels) = labels {
            self.session.set_labels(labels);
        }
        let folder_switch = switched && label.is_none() && self.session.list_label.is_none();
        let now = self.motion.clock.now();
        self.session.list_folder = folder;
        self.session.list_label = label;
        if switched {
            self.motion.finish_move_picker_hold();
            self.picker_reader = None;
            self.session.forget_window();
            self.session
                .picked
                .retain(|id, _| rows.iter().any(|row| &row.id == id));
            let painted = std::mem::take(&mut self.painted_list_rows);
            if folder_switch
                && self.motion.motion.enabled()
                && self.motion.folder_list_opacities(now).1 > 0.0
            {
                self.folder_leaving_rows = Some(painted.into());
            }
            self.row_widths.clear();
            if let Some(id) = &self.session.cursor_id
                && !rows.iter().any(|row| &row.id == id)
            {
                // A new folder opens at its top, not at the old folder's index.
                self.session.cursor_id = None;
            }
        }
        let at_top = !switched
            && !self.session.more_before
            && !more_before
            && self.list_offset().abs() < 0.5
            && self.motion.list_glide.is_none();
        let top_arrival = at_top
            && intent.is_refresh()
            && !self.session.threads.is_empty()
            && rows
                .first()
                .is_some_and(|first| !self.session.threads.iter().any(|row| row.id == first.id));
        let row_height = self.list_row_height();
        let drawn = if folder_switch {
            Vec::new()
        } else {
            self.drawn_rows()
        };
        let had_rows = !self.session.threads.is_empty();
        let emptied = !switched
            && self.session.list_label.is_some()
            && had_rows
            && rows.is_empty()
            && !had_store_rows;
        if emptied {
            let full_width = self.motion.list_emptied(now);
            if !full_width && self.motion.motion.enabled() {
                self.leaving_rows = Some(std::mem::take(&mut self.painted_list_rows).into());
            }
            if self.motion.motion.enabled() {
                self.leaving_reader = self
                    .picker_reader
                    .take()
                    .or_else(|| self.take_painted_reader().map(Rc::new));
            }
            self.session.pane = Pane::List;
            self.session.full_width = false;
            self.motion.list_glide = None;
            self.motion.list = None;
        } else if switched || !rows.is_empty() {
            self.motion.finish_empty_list_entry();
        }
        let before_id = self.session.cursor_id.clone();
        let restoration = (!switched && !intent.restored.is_empty()).then(|| {
            let present: HashSet<_> = self
                .session
                .threads
                .iter()
                .map(|row| row.id.as_str())
                .collect();
            intent
                .restored
                .iter()
                .filter(|id| !present.contains(id.as_str()))
                .map(|id| id.0.clone())
                .collect()
        });
        let regroup_previous = intent
            .hold_selection
            .then(|| self.session.cursor_thread().cloned())
            .flatten();
        let before_index = before_id
            .as_ref()
            .and_then(|id| self.session.threads.iter().position(|row| &row.id == id));
        let open_count = self.open_thread.as_ref().and_then(|id| {
            rows.iter()
                .find(|row| &row.id == id)
                .map(|row| row.message_count)
        });
        // A first sync stores rows from their headers, then their bodies.
        // While the open thread has a message whose body has not come,
        // each write is read again for it, whichever message it fills.
        let waiting =
            self.open_thread.is_some() && present::awaiting_bodies(&self.session.messages);
        for row in &rows {
            self.row_widths.observe_labels(&row.id, &row.labels, now);
            self.row_widths
                .observe_attachment(&row.id, row.has_attachment, now);
        }
        self.waiting_for_first_rows &= rows.is_empty();
        self.session.set_page(rows, more_before, more_after, unread);
        if folder_switch {
            // Retarget the label and the painted rows at the same instant.
            self.observe_list_header(now);
        }
        // Undo can fade the previous highlight if the picker had finished
        // bringing it in. Otherwise that fade would brighten the old row.
        if let Some(key) = &intent.select
            && self.session.select_if_present(key.thread_id.as_str())
            && self.session.cursor_id != before_id
            && (restoration.is_none()
                || self
                    .motion
                    .list
                    .as_ref()
                    .is_some_and(|shift| shift.cursor_fill(self.frame_now) < 1.0))
        {
            self.motion.land_selection(self.session.cursor_id.clone());
        }
        let after_index = self
            .session
            .cursor_id
            .as_ref()
            .and_then(|id| self.session.threads.iter().position(|row| &row.id == id));
        let same_thread = self.session.cursor_id == before_id;
        let landing = if intent.hold_selection
            && !switched
            && before_index.is_some()
            && after_index.is_some()
        {
            present::Landing::Hold
        } else {
            present::landing(switched, intent.holds_viewport(), same_thread)
        };
        match landing {
            present::Landing::Hold => {
                // Rows sync put above the selection, or rows loaded above
                // the first one, push it down. Scroll by the same amount so
                // the selected row stays where the reader left it.
                if !at_top
                    && let (Some(before), Some(after), Some(row)) =
                        (before_index, after_index, row_height)
                {
                    self.shift_list(after as i64 - before as i64, row);
                }
            }
            present::Landing::Glide => {
                // A `G`, `gg` or page that ran past the loaded rows landed:
                // glide there as if the rows had been loaded all along.
                let moved = before_id
                    .as_ref()
                    .and_then(|id| self.session.threads.iter().position(|row| &row.id == id))
                    .zip(after_index)
                    .map(|(from, to)| to as i64 - from as i64);
                self.glide_list_to_cursor(moved);
            }
            present::Landing::Jump => self.scroll_list_to_cursor(),
        }
        if intent.hold_selection && !switched {
            self.fade_regroup_selection(regroup_previous, now);
        }
        if folder_switch {
            // Both folder lists follow the same clock as the folder labels.
            self.motion.list = None;
        } else if !emptied && (switched || had_rows || !self.session.threads.is_empty()) {
            let change = if switched {
                ListChange::Replace
            } else {
                ListChange::Shift
            };
            self.start_list_shift(drawn, change, restoration, top_arrival);
        }
        if self.session.all_inboxes || self.session.list_label.is_some() {
            self.warm = None;
            self.warmed_folder = None;
            self.warm_bottom_pending = false;
        } else if self.warmed_folder.as_deref() != Some(self.session.list_folder.as_str()) {
            self.warm_bottom(more_after, cx);
        }
        let open_changed = self.open_thread != self.session.cursor_id;
        let grew = open_count.is_some_and(|count| count != self.session.messages.len());
        // A new selection and draft edits load immediately. Give a queued
        // folder refresh the opportunity to resolve the open thread's key
        // before starting another body-only read.
        let new_selection = open_changed && self.session.cursor_id.is_some();
        let refresh_open = open_changed || grew || waiting || intent.refresh_open;
        if emptied
            || new_selection
            || self.session.cursor_draft().is_some()
            || (refresh_open && !follow_up_pending)
        {
            self.read_selected_messages(true, cx);
        }
        // A cursor move that waited for these rows may need more.
        self.issue_fetch(cx);
        if intent.notification_pane == Some(Pane::Conversation)
            && let Some(key) = intent.select
            && self.session.cursor_id.as_deref() == Some(key.thread_id.as_str())
        {
            self.open_notification_selection(cx);
        }
        cx.notify();
    }

    /// Read the folder's last rows and their thread's conversation ahead,
    /// on the background lane, for [`Self::warm_layer`] to draw unseen
    /// while nothing moves. A folder whose rows all fit on screen has
    /// nothing a `G` would show for the first time.
    fn warm_bottom(&mut self, more_after: bool, cx: &mut Context<Self>) {
        let row_px = self.rows.height;
        self.warmed_folder = Some(self.session.list_folder.clone());
        self.warm = None;
        let shown = (self.list_viewport().unwrap_or(760.0) / row_px).ceil() as usize + 1;
        self.warm_bottom_pending = more_after || self.session.threads.len() > shown;
        if self.warm_bottom_pending {
            self.schedule_warm_frames(cx);
        }
    }

    fn schedule_warm_frames(&mut self, cx: &mut Context<Self>) {
        let idle_since = self.warm_idle_since;
        let selected = self.warm_selected.then_some(SELECTED_WARM_IDLE);
        let bottom = (self.warm_bottom_pending || self.warm.is_some()).then_some(BOTTOM_WARM_IDLE);
        self.warm_wake = Some(cx.spawn(async move |this, cx| {
            for after in [selected, bottom].into_iter().flatten() {
                let deadline = idle_since + after;
                cx.background_executor()
                    .timer(deadline.saturating_duration_since(Instant::now()))
                    .await;
                let _ = this.update(cx, |_, cx| cx.notify());
            }
        }));
    }

    fn read_bottom_for_warm(&mut self, cx: &mut Context<Self>) {
        let row_px = self.rows.height;
        let folder = self.session.list_folder.clone();
        let shown = (self.list_viewport().unwrap_or(760.0) / row_px).ceil() as usize + 1;
        // A `G` glides in over the last viewport from one viewport above
        // it ([`motion::GLIDE_MAX_VIEWPORTS`]): its first frames show those
        // rows, its last ones the folder's end.
        let reach = 2 * shown;
        let account = self.account_id.clone();
        let me = self.session.account_email.clone();
        let roles = self.session.roles.clone();
        let names = self.session.folders.clone();
        let reading = folder.clone();
        // Speculative work can wait for a dedicated connection.
        let reply = self
            .store
            .call_maintenance(move |store: &fell_core::Store| {
                let page = store
                    .folder_page(&account, &reading, &FolderSpan::Bottom { rows: reach })
                    .ok()?;
                let last = page.threads.last()?;
                let messages = read_conversation(
                    store,
                    &account,
                    &last.thread_id,
                    (&me, &roles, &names, &reading),
                )
                .ok()?;
                Some((
                    present::folder_thread_rows(&page.threads, &me, &reading),
                    messages,
                ))
            });
        cx.spawn(async move |this, cx| {
            let Ok(Some((rows, messages))) = reply.await else {
                return;
            };
            let _ = this.update(cx, |inbox, cx| {
                if inbox.warmed_folder.as_deref() != Some(folder.as_str())
                    || inbox.session.list_folder != folder
                    || inbox.session.list_label.is_some()
                    || inbox.session.all_inboxes
                {
                    return;
                }
                let subject = rows
                    .last()
                    .map(|row| row.subject.clone())
                    .unwrap_or_default();
                inbox.warm = Some(Warm {
                    folder,
                    rows,
                    subject,
                    messages,
                    rows_drawn: 0,
                    messages_drawn: 0,
                });
                if inbox.warm_idle_since.elapsed() < BOTTOM_WARM_IDLE {
                    inbox.schedule_warm_frames(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// What a `G` will show, drawn unseen under the panes so the frame
    /// that shows it does not shape and rasterize it cold: once per
    /// folder, one row or conversation card per idle frame, read ahead by
    /// [`Self::warm_bottom`]. Their shaping stays in the row cache and
    /// their glyphs in the atlas.
    ///
    /// Drawn at opacity 0, and taking no pointer input ([`Live`]).
    fn warm_layer(
        &mut self,
        width: f32,
        (show_list, show_conv): (bool, bool),
        animating: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let row_px = self.rows.height;
        if animating
            || self.session.search.is_some()
            || self.session.overlay != Overlay::None
            || self.dragging
        {
            return None;
        }
        let theme = self.theme.clone();
        let now = self.frame_now;
        let idle = self.warm_idle_since.elapsed();
        let conv_width = if show_list && show_conv {
            width - list_width(width, self.split) - SPLITTER_PX
        } else {
            width
        };
        let part = if self.warm_selected
            && show_list
            && !show_conv
            && idle >= SELECTED_WARM_IDLE
            && self.open_thread.is_some()
            && self.open_thread == self.session.cursor_id
        {
            self.warm_selected = false;
            if self.warm_bottom_pending || self.warm.is_some() {
                window.request_animation_frame();
            }
            let index = self.session.message_cursor;
            self.session.messages.get(index).map(|message| {
                let frame = warm_card(index, message);
                conversation(
                    &theme,
                    &self.session,
                    self.shown_subject(),
                    &self.motion,
                    now,
                    None,
                    ReaderColumns::split(conv_width, theme.ui_px),
                    Live(false),
                    &frame,
                    window,
                    cx,
                )
                .into_any_element()
            })
        } else if idle >= BOTTOM_WARM_IDLE {
            if std::mem::take(&mut self.warm_bottom_pending) {
                self.read_bottom_for_warm(cx);
            }
            self.warm.take().and_then(|mut warm| {
                if warm.folder != self.session.list_folder {
                    return None;
                }
                let part = if let Some(row) = warm.rows.get(warm.rows_drawn).cloned() {
                    let list_width = if show_list && show_conv {
                        list_width(width, self.split)
                    } else {
                        width
                    };
                    let text_width = row_text_width(list_width);
                    let row_theme = theme.clone();
                    let entity = cx.entity();
                    // Built where the list builds its rows, in prepaint, so they
                    // shape in the UI font the list's text style sets: built
                    // here in render they would use GPUI's default text style,
                    // and their shaping would never be the list's.
                    warm.rows_drawn += 1;
                    let metrics = self.rows;
                    fixed_inbox_rows("warm-rows", 1, row_px, move |range, window, app| {
                        entity.update(app, |_, cx| {
                            range
                                .map(|index| {
                                    let look = RowLook {
                                        content_only: false,
                                        selected: false,
                                        fading: None,
                                        ghost: true,
                                        bar_dx: 0.0,
                                        date_slot: None,
                                        frame: still_frame(&row, window),
                                        previous_labels: None,
                                        label_scope: None,
                                        unread_note: false,
                                        attachment_alpha: 1.0,
                                        rows: metrics,
                                    };
                                    thread_row(
                                        &row_theme, &row, index, &look, text_width, window, cx,
                                    )
                                })
                                .collect::<Vec<_>>()
                        })
                    })
                    .w(px(list_width))
                    .h(px(row_px))
                    .flex_none()
                    .into_any_element()
                } else {
                    let index = warm.messages.len().checked_sub(warm.messages_drawn + 1)?;
                    let frame = warm_card(index, &warm.messages[index]);
                    warm.messages_drawn += 1;
                    std::mem::swap(&mut self.session.messages, &mut warm.messages);
                    let cursor = std::mem::replace(
                        &mut self.session.message_cursor,
                        self.session.messages.len().saturating_sub(1),
                    );
                    let part = conversation(
                        &theme,
                        &self.session,
                        warm.subject.clone(),
                        &self.motion,
                        now,
                        None,
                        ReaderColumns::split(conv_width, theme.ui_px),
                        Live(false),
                        &frame,
                        window,
                        cx,
                    )
                    .into_any_element();
                    std::mem::swap(&mut self.session.messages, &mut warm.messages);
                    self.session.message_cursor = cursor;
                    part
                };
                if warm.rows_drawn < warm.rows.len()
                    || warm.messages_drawn < warm.messages.len().min(WARM_READER_CARDS)
                {
                    self.warm = Some(warm);
                    window.request_animation_frame();
                }
                Some(part)
            })
        } else {
            None
        };
        part.map(|part| {
            if let Some(log) = &self.frames {
                log.borrow_mut().note("read_ahead", 1.0);
            }
            div()
                .id("warm")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .overflow_hidden()
                .opacity(0.0)
                .flex()
                .flex_row()
                .child(part)
                .into_any_element()
        })
    }

    /// Read the rows the list asked for. While the reader's own read is in
    /// flight the ask is dropped: when that read lands, the list asks again
    /// for whatever it still lacks.
    fn issue_fetch(&mut self, cx: &mut Context<Self>) {
        let Some(fetch) = self.session.take_fetch() else {
            return;
        };
        // A jump the reader cancelled must reach the read in flight, or its
        // rows would replace the ones the reader moved in.
        if self.read_in_flight && !self.refresh_in_flight && !fetch.drop_jump {
            return;
        }
        self.request_threads(
            ReadIntent {
                fetch,
                ..ReadIntent::default()
            },
            cx,
        );
    }

    /// Rows the list viewport shows, from its scroll offset and row height.
    fn visible_rows(&self) -> Option<std::ops::Range<usize>> {
        let row = self.list_row_height()?;
        let state = self.list_scroll.0.borrow();
        let size = state.last_item_size?;
        let top = (-f32::from(state.base_handle.offset().y)).max(0.0);
        let start = (top / row).floor() as usize;
        let shown = (f32::from(size.item.height) / row).ceil() as usize + 1;
        let end = start.saturating_add(shown).min(self.session.threads.len());
        (start < end).then_some(start..end)
    }

    /// Rows the list viewport shows whole: a row cut off at an edge is not
    /// one the reader can be expected to see change.
    fn whole_rows_in_view(&self) -> Option<std::ops::Range<usize>> {
        let row = self.list_row_height()?;
        let state = self.list_scroll.0.borrow();
        let size = state.last_item_size?;
        let top = (-f32::from(state.base_handle.offset().y)).max(0.0);
        let bottom = top + f32::from(size.item.height);
        // A hair of slack, so float error never drops a row that fits.
        let start = ((top - 0.5) / row).ceil().max(0.0) as usize;
        let end = (((bottom + 0.5) / row).floor() as usize).min(self.session.threads.len());
        (start < end).then_some(start..end)
    }

    /// One row's height, once the list has been laid out with rows. It is
    /// the density's height: a density change settles before rows land.
    fn list_row_height(&self) -> Option<f32> {
        let state = self.list_scroll.0.borrow();
        state.last_item_size?;
        (!self.session.threads.is_empty()).then_some(self.rows.height)
    }

    /// Move the list viewport by `rows` rows of `row` pixels without moving
    /// the selection. GPUI offsets grow more negative further down the list.
    fn shift_list(&mut self, rows: i64, row: f32) {
        if rows == 0 {
            return;
        }
        let state = self.list_scroll.0.borrow();
        let handle = &state.base_handle;
        let offset = handle.offset();
        // From the rows now in the list, not the last layout, which may
        // predate both the new rows and a density change.
        let max = state.last_item_size.map_or_else(
            || f32::from(handle.max_offset().height) + rows.max(0) as f32 * row,
            |size| (self.session.threads.len() as f32 * row - f32::from(size.item.height)).max(0.0),
        );
        let next = (f32::from(offset.y) - rows as f32 * row).clamp(-max, 0.0);
        handle.set_offset(point(offset.x, px(next)));
        // A glide in flight moves with the rows, so it still lands on the
        // selection.
        if let Some(glide) = &mut self.motion.list_glide {
            glide.from = (glide.from - rows as f32 * row).clamp(-max, 0.0);
            glide.to = (glide.to - rows as f32 * row).clamp(-max, 0.0);
        }
        // Rows that left move down with the rows put above them.
        self.motion.move_ghosts(rows as f32 * row);
    }

    /// The list's scroll offset as last drawn (0 at the top, negative below).
    fn list_offset(&self) -> f32 {
        f32::from(self.list_scroll.0.borrow().base_handle.offset().y)
    }

    fn set_list_offset(&self, y: f32) {
        let state = self.list_scroll.0.borrow();
        let offset = state.base_handle.offset();
        state.base_handle.set_offset(point(offset.x, px(y)));
    }

    /// Height of the list viewport, once the list has been laid out.
    fn list_viewport(&self) -> Option<f32> {
        let state = self.list_scroll.0.borrow();
        let height = f32::from(state.last_item_size?.item.height);
        (height > 0.0).then_some(height)
    }

    /// The rows on screen and two past each edge, with their top in the
    /// viewport as the last frame painted them: where a list change
    /// animates them from. A key that settled a glide has already moved
    /// the offset to its target, so the painted offset is used instead.
    fn drawn_rows(&self) -> Vec<Drawn> {
        let row_px = self.rows.height;
        let Some(view) = self.list_viewport() else {
            return Vec::new();
        };
        let offset = self
            .motion
            .painted_list_offset()
            .unwrap_or_else(|| self.list_offset());
        let first = ((-offset / row_px).floor() as usize).saturating_sub(2);
        let last = ((-offset + view) / row_px).ceil() as usize + 2;
        let overscan = self.motion.list.as_ref().map_or(0, |s| s.overscan(row_px));
        let rows = &self.session.threads;
        let highlighted = self.session.highlighted();
        (first.saturating_sub(overscan)..(last + overscan).min(rows.len()))
            .filter_map(|index| {
                let row = &rows[index];
                let slot = index as f32 * row_px + offset;
                let top = slot + self.motion.row_offset(&row.id, slot, self.frame_now);
                ((first..last).contains(&index) || (top < view && top + row_px > 0.0)).then(|| {
                    Drawn {
                        top,
                        slot,
                        selected: highlighted.contains(&row.id),
                        row: row.clone(),
                    }
                })
            })
            .collect()
    }

    /// Animate the rows from where `drawn` had them to where they are now.
    /// Rows among them that left the list fade out where they were, and
    /// scroll with the list from there. A different folder fades in.
    fn start_list_shift(
        &mut self,
        drawn: Vec<Drawn>,
        change: ListChange,
        restoration: Option<HashSet<String>>,
        top_arrival: bool,
    ) {
        let row_px = self.rows.height;
        let now = self.motion.clock.now();
        let painted = if self.motion.resume_list(now) {
            now
        } else {
            self.frame_now
        };
        let replace = matches!(change, ListChange::Replace);
        // Ghosts keep their place in the list's content, as of the offset
        // the next frame draws at.
        let offset = self.list_offset();
        let slots: std::collections::HashMap<&str, usize> = self
            .session
            .threads
            .iter()
            .enumerate()
            .map(|(index, row)| (row.id.as_str(), index))
            .collect();
        let viewport = self.list_viewport().unwrap_or(640.0);
        // Keep the current shift if all drawn rows stayed in place and no
        // row arrived below them in the viewport (undo at the end of a list).
        let end = self.session.threads.len() as f32 * row_px;
        let same_visible_end = drawn.last().is_some_and(|last| {
            let old_end = last.slot + row_px;
            old_end >= viewport || end + offset <= old_end + 0.5
        });
        let kept = !replace
            && same_visible_end
            && drawn.iter().all(|old| {
                slots
                    .get(old.row.id.as_str())
                    .is_some_and(|index| (*index as f32 * row_px + offset - old.slot).abs() < 0.5)
            });
        if kept {
            return;
        }
        let ids = slots;
        let interrupted = self
            .motion
            .list
            .as_ref()
            .filter(|s| !replace && s.running(now));
        let hidden_departure = |id: &str| {
            !ids.contains_key(id) && interrupted.is_some_and(|shift| shift.hidden_arrival(id))
        };
        let stable = self.regroup_selection.as_ref().and_then(|selection| {
            let index = ids.get(selection.selected.as_str())?;
            Some((selection.selected.as_str(), *index as f32 * row_px + offset))
        });
        let mut before: Vec<_> = drawn
            .iter()
            .filter(|old| !stable.is_some_and(|(id, _)| old.row.id == id))
            .filter(|old| !hidden_departure(&old.row.id))
            .map(|old| (old.row.id.clone(), old.top))
            .chain(stable.map(|(id, top)| (id.to_owned(), top)))
            .collect();
        let left: Vec<_> = drawn
            .iter()
            .filter(|old| !ids.contains_key(old.row.id.as_str()) && !hidden_departure(&old.row.id))
            .map(|old| {
                let ghost = ThreadGhost {
                    row: old.row.clone(),
                    selected: old.selected
                        && !self
                            .regroup_selection
                            .as_ref()
                            .is_some_and(|selection| selection.previous.id == old.row.id),
                };
                (ghost, old.top - offset)
            })
            .collect();
        let mut reach = viewport;
        let change = match change {
            ListChange::Shift if left.len() > 1 => ListChange::BatchLeave { row_height: row_px },
            _ => change,
        };
        let batch_leave = matches!(change, ListChange::BatchLeave { .. });
        let batch = batch_leave
            || interrupted.is_some_and(|shift| shift.batch_arrivals() || shift.has_batch_ghosts());
        let mut waiting = interrupted.map_or_else(HashSet::new, |shift| {
            let arrivals = drawn
                .iter()
                .filter(|old| !stable.is_some_and(|(selected, _)| selected == old.row.id))
                .filter_map(|old| {
                    let id = old.row.id.as_str();
                    Some((id, shift.in_place_visibility(id, old.slot)?))
                })
                .collect();
            keep_ordered_starts(&mut before, &ids, &arrivals, self.rows)
        });
        let undo = restoration.is_some();
        let mut restored_marks = HashSet::new();
        let mut sliding_arrivals = HashMap::new();
        if let Some(mut restored) = restoration {
            // Undo during the picker exit or on the first slide frame can
            // carry departing rows' painted positions and opacity.
            if let Some(shift) = interrupted {
                let old_offset = self.motion.painted_list_offset().unwrap_or(offset);
                for ghost in shift.ghosts() {
                    let id = &ghost.row.row.id;
                    let top = ghost.top + old_offset;
                    if ids.contains_key(id.as_str())
                        && ghost.can_restore(painted)
                        && !drawn.iter().any(|live| {
                            overlaps_ink(live.top, live.top, top, self.rows)
                                && shift.in_place_visibility(&live.row.id, live.slot) != Some(false)
                        })
                        && restored.remove(id)
                    {
                        before.push((id.clone(), top));
                        let opacity = ghost.ink_opacity(painted);
                        if opacity < 1.0 {
                            sliding_arrivals.insert(id.clone(), opacity);
                        }
                        if ghost.row.selected && self.session.cursor_id.as_ref() != Some(id) {
                            restored_marks.insert(id.clone());
                        }
                    }
                }
            }
            waiting.extend(
                restored
                    .into_iter()
                    .filter(|id| ids.contains_key(id.as_str())),
            );
        }
        if !replace && batch {
            let threads = &self.session.threads;
            let visible_start = (-offset / row_px).floor() as usize;
            let visible_end = (((viewport - offset) / row_px).ceil() as usize).min(threads.len());
            let slot = |index: usize| index as f32 * row_px + offset;
            let tracked =
                |(id, top): &(String, f32)| ids.get(id.as_str()).map(|&index| (index, *top));
            let first_tracked = before
                .iter()
                .filter_map(tracked)
                .min_by_key(|&(index, _)| index);
            let last_tracked = before
                .iter()
                .filter_map(tracked)
                .max_by_key(|&(index, _)| index);
            let waiting = &waiting;
            let arrivals = |range: std::ops::Range<usize>, dy| {
                range.filter_map(move |index| {
                    let id = &threads[index].id;
                    (!waiting.contains(id)).then(|| (id.clone(), slot(index) + dy))
                })
            };
            if let Some((index, top)) = first_tracked {
                let dy = InboxMotion::batch_top_arrival_offset(top, slot(index));
                before.extend(arrivals(visible_start..index.min(visible_end), dy));
                reach = reach.max(-dy);
            }
            if let Some((index, top)) = last_tracked {
                let first = (index + 1).max(visible_start);
                let start_slot = if interrupted.is_some() {
                    index + 1
                } else {
                    first
                };
                let dy = InboxMotion::batch_bottom_arrival_offset(
                    interrupted.is_none().then_some(viewport),
                    top + row_px,
                    slot(start_slot),
                );
                let tail = arrivals(first..visible_end, dy);
                if interrupted.is_some() {
                    sliding_arrivals.extend(tail.clone().map(|(id, _)| (id, motion::ARRIVE_FROM)));
                }
                before.extend(tail);
                // The last tracked row can itself start past the viewport.
                reach = reach.max(dy.abs());
            }
        }
        let after_picker = self.motion.move_picker_exit_end().filter(|&end| end > now);
        // A survivor can cross several marked rows in the same viewport.
        // Sliding it keeps its painted slot clear of in-place arrivals.
        let batch_viewport = batch_leave.then_some(viewport);
        let slide_offsets: Vec<_> = before
            .iter()
            .filter_map(|(id, top)| {
                let slot = *ids.get(id.as_str())? as f32 * row_px + offset;
                Some(top - slot)
            })
            .collect();
        // A row that is back (a quick undo) stops fading where it was.
        let mut carried = self.motion.carried_ghosts();
        carried.retain(|ghost| !ids.contains_key(ghost.row.row.id.as_str()));
        // Rows of a list this one replaced that sat below its last row:
        // nothing arrives over them, so they fade out where they were.
        let below = drawn
            .into_iter()
            .map(|old| {
                let top = old.top - offset;
                let ghost = ThreadGhost {
                    row: old.row,
                    selected: !replace && old.selected,
                };
                (ghost, top)
            })
            .filter(|(_, top)| end == 0.0 || *top >= end)
            .collect();
        self.motion.list = ListShift::start(
            &self.motion.motion,
            before,
            left,
            carried,
            reach,
            change,
            now,
        )
        .map(|shift| {
            let mut shift = shift
                .fading_below(below)
                .with_restored_marks(restored_marks, now)
                .with_waiting_arrivals(waiting)
                .with_sliding_arrivals(sliding_arrivals)
                .with_slide_offsets(row_px, batch_viewport, slide_offsets.into_iter());
            if let Some(start) = after_picker {
                shift = shift.after_overlay(start, !undo);
            }
            if top_arrival && !batch_leave {
                shift.top_arrival()
            } else {
                shift
            }
        });
    }

    /// Move each glide one frame along, and end the ones that arrived.
    /// Offsets land on whole device pixels, so text stays crisp and its
    /// glyphs come from the atlas instead of being rasterized again.
    fn advance_glides(&mut self, now: Instant, scale: f32) {
        self.apply_native_scroll_adjustment();
        if let Some(glide) = self.motion.list_glide {
            self.set_list_offset(motion::snap(glide.value(now), scale));
            if !glide.running(now) {
                self.motion.list_glide = None;
            }
        }
        if let Some(glide) = self.motion.conv_glide {
            let offset = self.conv_scroll.offset();
            self.conv_scroll
                .set_offset(point(offset.x, px(motion::snap(glide.value(now), scale))));
            if !glide.running(now) {
                self.motion.conv_glide = None;
            }
        }
    }

    /// A key goes straight to the destination while outgoing paint fades.
    fn settle_motion(&mut self) {
        self.web_mail.settle_pans();
        if let Some(opening) = &mut self.opening_reader {
            opening.title = None;
        }
        self.apply_native_scroll_adjustment();
        self.reveal.cancel_pending();
        self.setup_exit = None;
        let now = self.motion.clock.now();
        let settled = self.motion.settle(now);
        self.row_widths.settle();
        self.agents_motion.settle();
        self.activity_motion.settle();
        self.settings_view.settle();
        self.settle_search_match();
        self.search_view.image_key_fade = None;
        if let Some(y) = settled.list {
            self.set_list_offset(y);
        }
        self.settle_layout_shifts();
        if let Some(y) = settled.conversation {
            self.instant_conversation_scroll = true;
            let offset = self.conv_scroll.offset();
            self.conv_scroll.set_offset(point(offset.x, px(y)));
        }
    }

    /// Move the rows and the divider one frame toward a density or split
    /// that changed in Settings.
    fn advance_layout_shifts(&mut self, now: Instant, scale: f32) {
        if let Some((from, to, transition)) = self.density_shift {
            let rows = if transition.running(now) {
                from.lerp(to, transition.progress(now), scale)
            } else {
                self.density_shift = None;
                to
            };
            self.set_rows(rows);
        }
        if let Some((from, to, transition)) = self.split_shift {
            self.split = if transition.running(now) {
                motion::lerp(from, to, transition.progress(now))
            } else {
                self.split_shift = None;
                to
            };
        }
    }

    fn settle_layout_shifts(&mut self) {
        self.settle_density();
        if let Some((_, to, _)) = self.split_shift.take() {
            self.split = to;
        }
    }

    fn settle_density(&mut self) {
        if let Some((_, to, _)) = self.density_shift.take() {
            self.set_rows(to);
        }
    }

    fn layout_shifting(&self) -> bool {
        self.density_shift.is_some() || self.split_shift.is_some()
    }

    /// Draw the rows at `next` from now on. The selected row keeps its
    /// centre where it is on screen, or, with the selection out of view,
    /// the row at the top keeps its place: only the rows around it move.
    /// A list at its top stays there while the selection still fits, so
    /// switching back and forth never leaves it scrolled.
    fn set_rows(&mut self, next: Rows) {
        let previous = std::mem::replace(&mut self.rows, next);
        if previous == next {
            return;
        }
        let count = self.session.threads.len();
        let Some(viewport) = self.list_viewport().filter(|_| count > 0) else {
            return;
        };
        let offset = self.list_offset();
        if offset > -0.5
            && self
                .session
                .selected_index()
                .is_none_or(|index| (index + 1) as f32 * next.height <= viewport)
        {
            self.set_list_offset(0.0);
            return;
        }
        let centre = |index: usize| (index as f32 + 0.5) * previous.height + offset;
        let anchor = self
            .session
            .selected_index()
            .map(centre)
            .filter(|y| (0.0..=viewport).contains(y))
            .unwrap_or(0.0);
        self.set_list_offset(density::anchored_offset(
            anchor,
            offset,
            (previous.height, next.height),
            count,
            viewport,
        ));
    }

    /// A press that never moved the divider saves nothing.
    fn end_divider_drag(&mut self, cx: &mut Context<Self>) {
        self.dragging = false;
        if std::mem::take(&mut self.dragged) {
            self.save_dragged_split(cx);
        }
    }

    fn apply_native_scroll_adjustment(&mut self) {
        let Some(adjustment) = self.native_scroll_adjustment.take() else {
            return;
        };
        let adjustment = f32::from(adjustment);
        if let Some(glide) = &mut self.motion.conv_glide {
            glide.from += adjustment;
            glide.to += adjustment;
        }
    }

    /// An explicit selection can open a conversation while bodies download.
    fn request_messages(&mut self, force: bool, cx: &mut Context<Self>) {
        self.first_preview.take();
        self.read_selected_messages(force, cx);
    }

    /// Read the selected thread on the store thread. A read that is stale
    /// by the time the store thread reaches it is skipped there.
    fn read_selected_messages(&mut self, force: bool, cx: &mut Context<Self>) {
        let Some(id) = self.session.cursor_id.clone() else {
            self.conv_gen.fetch_add(1, Ordering::SeqCst);
            self.clear_open_message();
            self.waiting_all_reader = None;
            self.settle_pending_bodies();
            return;
        };
        if self
            .opening_draft
            .as_ref()
            .is_some_and(|open| open.thread.as_str() == id)
            || (!force && self.open_thread.as_deref() == Some(id.as_str()))
        {
            return;
        }
        if !self.session.search_results_current() {
            if self
                .session
                .search
                .as_ref()
                .is_some_and(|search| search.pending)
            {
                self.search_view.refresh_open_after_reply |= self.pending_bodies.after.is_some();
            } else {
                self.settle_pending_bodies();
            }
            return;
        }
        let thread = if self.session.all_inboxes {
            let Some((account, thread)) = all_inboxes::owner_and_thread(&id) else {
                return;
            };
            if !self.bind_all_reader(cx) || self.account_id != account {
                self.conv_gen.fetch_add(1, Ordering::SeqCst);
                self.clear_open_message();
                self.waiting_all_reader = None;
                self.settle_pending_bodies();
                return;
            }
            thread
        } else {
            ThreadId(id.clone())
        };
        if self.open_thread.as_deref() != Some(id.as_str()) {
            self.reader_bodies.active = None;
        }
        if let Some(draft) = self.session.cursor_draft() {
            self.first_preview.take();
            // A draft is shown from the drafts list, not read as a thread.
            self.conv_gen.fetch_add(1, Ordering::SeqCst);
            self.body_loads.clear();
            let shown = self
                .drafts
                .iter()
                .find(|item| item.id == draft)
                .map(|item| {
                    present::draft_conversation(item, &self.session.account_email, now_unix())
                })
                .unwrap_or_default();
            let same = self.open_thread.as_deref() == Some(id.as_str());
            if same {
                if present::same_messages(&self.session.messages, &shown) {
                    if self.session.messages != shown {
                        let generation = self.conv_gen.fetch_add(1, Ordering::SeqCst) + 1;
                        self.queue_conversation_refresh(shown, generation);
                    }
                } else {
                    self.session.refresh_messages(shown, true);
                }
            } else {
                self.retain_picker_reader();
                self.invalidate_conversation_layout();
                // Fades in as a synced draft's messages do, so `j` between
                // the two kinds never pops.
                self.reveal = Reveal::Waiting;
                let fade = self.picker_reader_fade(&id, &shown, motion::QUICK);
                self.motion.show_thread(&mut self.session, shown, fade);
                self.scroll_conversation();
            }
            self.session.clear_query_fault(QueryFault::Message);
            self.mark_open(id, None);
            self.settle_pending_bodies();
            return;
        }
        let opening = self.open_thread.as_deref() != Some(&id);
        let opened_at = Instant::now();
        let generation = self.conv_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let note_generation = self.note_generation;
        let current = self.conv_gen.clone();
        let account = self.account_id.clone();
        let me = self.session.account_email.clone();
        let (roles, names, viewing) = self.all_reader_scope(cx);
        let read_notes = !self.session.all_inboxes;
        let query = self.session.search.as_ref().and_then(|search| {
            let generation = search.accepted_generation()?;
            Some((generation, search.effective_query().to_owned()))
        });
        // Small search previews can arrive formatted within the existing
        // local read budget, without first showing the stored plain text.
        let prepare_latest = !opening || (query.is_some() && self.session.pane == Pane::List);
        let cached = self.bodies.stamps();
        let sender_preferences = self.web_mail.preferences.clone();
        let web_view_for_bulk = self.web_mail.reading.web_view_for_bulk;
        let web_width = self.web_mail.viewport_width;
        let wait_for_body = self.first_preview.waits_for_body();
        let expanded: HashSet<_> = self
            .session
            .messages
            .iter()
            .filter(|message| !opening && message.expanded)
            .map(|message| message.id.clone())
            .collect();
        let reply = self.store.call(move |store| {
            if current.load(Ordering::SeqCst) != generation {
                return Ok(None);
            }
            let shown = store
                .read_snapshot(|| {
                    let mut view = read_conversation(
                        store,
                        &account,
                        &thread,
                        (&me, &roles, &names, &viewing),
                    )?;
                    // The automatic preview after setup waits for the last message.
                    if wait_for_body && !present::newest_body_ready(&view) {
                        return Ok(None);
                    }
                    for message in &mut view {
                        message.expanded |= expanded.contains(&message.id);
                    }
                    let reads = mail_body::read_bodies_with_latest(
                        store,
                        &account,
                        &mut view,
                        &cached,
                        prepare_latest,
                        |message| {
                            web_mail::sender_address(&message.email)
                                .and_then(|sender| sender_preferences.get(&sender)?.0)
                                .or_else(|| (!web_view_for_bulk).then_some(false))
                        },
                    );
                    Ok(Some((view, reads)))
                })
                .map_err(|err| err.to_string())?;
            let Some((view, reads)) = shown else {
                return Ok(None);
            };
            let matches = query.as_ref().map(|(accepted, query)| {
                (
                    *accepted,
                    store
                        .search_thread_matches(&account, query, &thread)
                        .unwrap_or_default(),
                )
            });
            let latest_note = (read_notes && opening)
                .then(|| {
                    store
                        .latest_thread_note_id(&account, &thread)
                        .ok()
                        .flatten()
                })
                .flatten();
            let notes = read_notes
                .then(|| store.thread_notes(&account, &thread).ok())
                .flatten();
            Ok(Some(ConversationRead {
                view,
                reads,
                matches,
                notes,
                latest_note,
                note_generation,
            }))
        });
        cx.spawn(async move |this, cx| {
            let mut result = reply
                .await
                .unwrap_or_else(|_| Err("Mailbox store stopped".into()));
            if let Ok(Some(read)) = &mut result
                && read.reads.has_jobs()
            {
                let mut reads = std::mem::take(&mut read.reads);
                read.reads = cx
                    .background_spawn(async move {
                        reads.prepare_jobs(web_width);
                        reads
                    })
                    .await;
            }
            let _ = this.update(cx, |inbox, cx| {
                inbox.receive_conversation(id, generation, opened_at, result, cx)
            });
        })
        .detach();
    }

    fn receive_conversation(
        &mut self,
        id: String,
        generation: u64,
        opened_at: Instant,
        result: Result<Option<ConversationRead>, String>,
        cx: &mut Context<Self>,
    ) {
        if self.conv_gen.load(Ordering::SeqCst) != generation
            || self.session.cursor_id.as_deref() != Some(id.as_str())
            || self
                .opening_draft
                .as_ref()
                .is_some_and(|open| open.thread.as_str() == id)
        {
            return;
        }
        if self
            .active_opening_reader()
            .is_some_and(|open| open.first_frame)
            && let Some(opening) = &mut self.opening_reader
        {
            opening.reply = Some(OpeningReaderReply {
                generation,
                opened_at,
                result,
            });
            cx.notify();
            return;
        }
        let inbox = self;
        let log = inbox.frames.clone();
        FrameLog::event(log.as_ref(), "messages", || match result {
            Ok(None) => inbox.finish_body_refresh(generation, true),
            Ok(Some(read)) if read.view.is_empty() && inbox.session.search.is_some() => {
                // A hit may disappear between the two reads. Search
                // has its own list, so a folder read cannot replace it.
                inbox.clear_open_message();
                inbox.settle_pending_bodies();
                inbox.session.cancel_read_delay();
                inbox.session.clear_query_fault(QueryFault::Message);
                if inbox.session.search_results_current() {
                    inbox.refresh_search(cx);
                }
            }
            Ok(Some(read)) if read.view.is_empty() && !inbox.session.messages.is_empty() => {
                // The open thread key can disappear between the folder
                // and message reads. Keep the conversation until a
                // folder read confirms where its messages belong.
                if !inbox.read_in_flight {
                    inbox.request_threads(ReadIntent::default(), cx);
                }
            }
            Ok(Some(ConversationRead {
                mut view,
                reads,
                matches,
                notes,
                latest_note,
                note_generation,
            })) => {
                let empty_open = view.is_empty() && inbox.active_opening_reader().is_some();
                inbox.waiting_all_reader = None;
                if let Some(notes) = notes {
                    inbox.update_agent_notes(note_generation, &id, notes);
                }
                let automatic = inbox.first_preview.take();
                inbox.body_loads.accept(reads, &mut inbox.bodies, &mut view);
                if inbox.session.search.is_some() {
                    let attached = view.iter().any(|message| !message.attachments.is_empty());
                    if let Some(row) = inbox.session.threads.iter_mut().find(|row| row.id == id)
                        && row.has_attachment != attached
                    {
                        inbox
                            .row_widths
                            .observe_attachment(&id, attached, inbox.frame_now);
                        row.has_attachment = attached;
                        inbox.search_view.invalidate_row_previews();
                    }
                }
                inbox.session.clear_query_fault(QueryFault::Message);
                let same = inbox.open_thread.as_deref() == Some(id.as_str());
                // Sync may rekey the thread as its bodies arrive.
                // A read of the same messages still belongs to the reader.
                let in_place = (same || !view.is_empty())
                    && present::same_messages(&inbox.session.messages, &view);
                if same || in_place {
                    inbox
                        .reader_bodies
                        .recheck_moved_parts(&inbox.session.messages, &view);
                }
                let regroup_target = inbox
                    .regroup_to
                    .as_ref()
                    .is_some_and(|target| target.as_str() == id);
                if regroup_target {
                    inbox.regroup_to = None;
                }
                let regrouping = regroup_target
                    && inbox
                        .session
                        .messages
                        .get(inbox.session.message_cursor)
                        .is_some_and(|focused| view.iter().any(|message| message.id == focused.id));
                let follow = if regrouping && !in_place {
                    inbox.keep_shown_text(&mut view);
                    inbox.regroup_conversation(view, &id, generation);
                    false
                } else if in_place {
                    inbox.keep_shown_text(&mut view);
                    inbox.queue_conversation_refresh(view, generation);
                    false
                } else if same {
                    inbox.keep_shown_text(&mut view);
                    let preview = inbox.reveal == Reveal::Preview;
                    let bottom = preview || inbox.conversation_at_bottom();
                    let padding = inbox.preview_padding;
                    let laid_out = inbox.preview_laid_out;
                    let renderer_tail = inbox.renderer_tail.take();
                    inbox.invalidate_conversation_layout();
                    inbox.preview_padding = padding;
                    inbox.preview_laid_out = laid_out;
                    inbox.renderer_tail = renderer_tail;
                    let follow = inbox.session.refresh_messages(view, bottom);
                    inbox.finish_body_refresh(generation, true);
                    if preview {
                        inbox.land_on_first_preview();
                    }
                    follow && !preview
                } else {
                    inbox.retain_picker_reader();
                    inbox.invalidate_conversation_layout();
                    inbox.reveal = Reveal::Waiting;
                    let fade = if view
                        .last()
                        .is_some_and(|message| inbox.web_mail.prefers_message_web(message))
                    {
                        motion::FADE
                    } else {
                        motion::QUICK
                    };
                    let fade = inbox.picker_reader_fade(&id, &view, fade);
                    inbox.motion.show_thread(&mut inbox.session, view, fade);
                    if inbox.web_mail.open_thread(
                        &inbox.session.messages,
                        inbox.motion.motion,
                        opened_at,
                        cx,
                    ) {
                        inbox.motion.hold_thread_arrival();
                    }
                    inbox.finish_body_refresh(generation, false);
                    // Keep the initial header landing while the
                    // preview's pending bodies fill in.
                    if automatic
                        || (inbox.session.cursor_awaits_body()
                            && inbox.pending_bodies.downloading(&inbox.session.sync))
                    {
                        inbox.land_on_first_preview();
                    } else {
                        inbox.land_on_reader();
                    }
                    false
                };
                let landing = if regrouping || inbox.quiet_search_preview() {
                    crate::model::search::MatchLanding::KeepReader
                } else if same {
                    crate::model::search::MatchLanding::CurrentMatch
                } else {
                    crate::model::search::MatchLanding::Best
                };
                if let Some((accepted, matches)) = matches
                    && inbox
                        .session
                        .set_search_matches(accepted, &id, matches, landing)
                {
                    inbox.land_on_reader();
                }
                inbox.mark_open(id, latest_note);
                if empty_open {
                    // This read has finished. Keep its subject while the
                    // folder confirms whether the row still belongs here.
                    inbox.opening_reader = None;
                    inbox.request_threads(ReadIntent::default(), cx);
                }
                if follow {
                    inbox.scroll_conversation();
                }
            }
            Err(err) => {
                // Never leave another thread's body under this row.
                if inbox.open_thread.as_deref() != Some(id.as_str()) {
                    inbox.clear_open_message();
                }
                inbox.waiting_all_reader = None;
                inbox.settle_pending_bodies();
                inbox.session.fail_query(QueryFault::Message, err);
            }
        });
        cx.notify();
    }

    /// Keep an existing body visible while its stored HTML is prepared.
    fn keep_shown_text(&self, view: &mut [ConvMessage]) {
        for message in view.iter_mut().filter(|m| m.rich.is_pending()) {
            if let Some(old) = self
                .session
                .messages
                .iter()
                .find(|old| old.id == message.id)
                && old.body_state == fell_core::BodyState::Stored
                && message.body_state == fell_core::BodyState::Stored
            {
                if !old.rich.is_pending() && old.reader_parts == fell_core::ReaderParts::Ready {
                    message.rich = old.rich.clone();
                } else if self.reader_bodies.fallback_since.contains_key(&old.id) {
                    message.body = old.body.clone();
                }
            }
        }
    }

    fn queue_conversation_refresh(&mut self, messages: Vec<ConvMessage>, generation: u64) {
        // Newly downloaded bodies can push the latest message below a short
        // pane. An already scrollable pane keeps the reader where they are.
        let downloaded =
            self.session
                .messages
                .iter()
                .zip(&messages)
                .enumerate()
                .any(|(index, (old, new))| {
                    (index == self.session.message_cursor
                        || matches!(self.reveal, Reveal::Following(_)))
                        && old.body_state == fell_core::BodyState::Pending
                        && old.body_state != new.body_state
                });
        if downloaded && self.reveal != Reveal::Preview && self.body_landing.is_none() {
            self.reveal.body_changed(
                self.conv_layout_current
                    && present::conversation_fits(f32::from(self.conv_scroll.max_offset().height)),
            );
        }
        self.body_refresh.messages = Some((messages, generation));
        // The new store read already consulted the cache at its accepted revision.
        self.body_refresh.rich.clear();
    }

    /// Prepare one body on the background executor. It lands in the cache
    /// and, if its thread is still open, fades in under its header.
    fn prepare_body(&mut self, job: BodyJob, load: BodyLoad, cx: &mut Context<Self>) {
        let web_width = self.web_mail.viewport_width;
        let task = cx.background_executor().spawn(async move {
            let prepared = job.prepare();
            if let Some(width) = web_width {
                prepared.body.web.prepare_width(width);
            }
            prepared
        });
        cx.spawn(async move |this, cx| {
            let prepared = task.await;
            let _ = this.update(cx, |inbox, cx| {
                if inbox.body_loads.finish(&prepared.id, load) {
                    inbox.body_ready(prepared);
                }
                // A stale completion has freed the slot for a newer revision.
                cx.notify();
            });
        })
        .detach();
    }

    fn body_ready(&mut self, prepared: PreparedBody) {
        let rich = prepared.rich();
        self.bodies.insert(&prepared);
        self.body_refresh.rich.insert(prepared.id, rich);
    }

    /// Show the stored text for `id` from now on if it has no prepared body.
    fn body_is_plain(&mut self, id: &str) {
        let messages = self
            .body_refresh
            .messages
            .as_ref()
            .map(|(messages, _)| messages.as_slice())
            .unwrap_or(&self.session.messages);
        if messages.iter().any(|message| {
            message.id == id && (message.rich.is_pending() || message.rich == Rich::Missing)
        }) {
            self.body_refresh.rich.insert(id.to_owned(), Rich::Plain);
        }
    }

    /// Prepare local HTML and ask the foreground worker for any missing
    /// parts. Both are driven by the expanded messages in the visible pane.
    fn want_bodies(&mut self, visible: bool, cx: &mut Context<Self>) {
        self.want_reader_parts(visible, cx);
        let mut read = Vec::new();
        for message in self.session.messages.iter().filter(|m| m.expanded) {
            if let Some(load) = self.body_loads.begin(&message.id) {
                read.push((message.id.clone(), load, message.mail_headers.clone()));
            }
        }
        if read.is_empty() {
            return;
        }
        let pending: Vec<_> = read
            .iter()
            .map(|(id, load, _)| (id.clone(), *load))
            .collect();
        let account = self.account_id.clone();
        let reply = self.store.call_body_read(move |store| {
            read.into_iter()
                .map(|(id, load, headers)| {
                    mail_body::read_job_at_stamp(store, &account, &id, load.stamp, &headers)
                })
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let mut jobs = reply.await.unwrap_or_default().into_iter();
            let _ = this.update(cx, |inbox, cx| {
                let mut reread = false;
                for (id, load) in pending {
                    match jobs.next() {
                        Some(Ok(Some(job))) if inbox.body_loads.is_wanted(&id, load) => {
                            inbox.prepare_body(job, load, cx);
                        }
                        result if inbox.body_loads.finish(&id, load) => {
                            inbox.body_is_plain(&id);
                            reread |= matches!(result, Some(Ok(None)));
                        }
                        _ => {}
                    }
                }
                if reread {
                    inbox.reread_open_thread(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn want_reader_parts(&mut self, visible: bool, cx: &mut Context<Self>) {
        let fetcher = self
            .all_inboxes
            .as_ref()
            .and_then(all_inboxes::AllInboxes::reader)
            .and_then(|view| view.read(cx).reader_fetcher.as_ref())
            .or(self.reader_fetcher.as_ref());
        let Some(fetcher) = fetcher else {
            return;
        };
        if !visible || self.open_thread != self.session.cursor_id {
            self.reader_bodies.active = None;
            return;
        }
        let expanded = || {
            self.session
                .messages
                .iter()
                .filter(|message| message.expanded)
        };
        if self.reader_bodies.active.as_ref().is_some_and(|active| {
            active
                .ids
                .iter()
                .any(|id| !expanded().any(|message| message.id == id.as_str()))
        }) {
            self.reader_bodies.active = None;
        }
        if self.reader_bodies.active.is_some() {
            return;
        }
        let ids: Vec<_> = expanded()
            .filter(|message| {
                message.needs_reader_parts()
                    && !self.reader_bodies.failed.contains_key(&message.id)
                    && !self.reader_bodies.completed.contains(&message.id)
            })
            .map(|message| MessageId(message.id.clone()))
            .collect();
        if ids.is_empty() {
            return;
        }

        self.reader_bodies.generation = self.reader_bodies.generation.wrapping_add(1);
        let generation = self.reader_bodies.generation;
        let started = Instant::now();
        for id in &ids {
            self.reader_bodies
                .started
                .entry(id.0.clone())
                .or_insert(started);
        }
        let (job, mut events) = fetcher.fetch(ids.clone());
        self.reader_bodies.active = Some(ReaderRequest {
            ids,
            generation,
            _job: job,
        });
        cx.spawn(async move |this, cx| {
            for delay in [reader_body_worker::SHOW_AFTER, READER_CHIPS_AFTER] {
                cx.background_executor()
                    .timer(delay.saturating_sub(started.elapsed()))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                let finished = matches!(event, reader_body_worker::Event::Finished(..));
                let live = this.update(cx, |inbox, cx| {
                    if !inbox.reader_bodies.is_active(generation) {
                        return false;
                    }
                    match event {
                        reader_body_worker::Event::Stored => {
                            inbox.reread_open_thread(cx);
                            inbox.request_threads(ReadIntent::default(), cx);
                        }
                        reader_body_worker::Event::Finished(result, at) => {
                            inbox.finish_reader_parts(result, at, cx);
                        }
                    }
                    true
                });
                if finished || !matches!(live, Ok(true)) {
                    return;
                }
            }
            let _ = this.update(cx, |inbox, cx| {
                if inbox.reader_bodies.is_active(generation) {
                    inbox.finish_reader_parts(
                        Err(reader_body_worker::Failure::Failed),
                        Instant::now(),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    fn finish_reader_parts(
        &mut self,
        result: Result<Vec<MessageId>, reader_body_worker::Failure>,
        at: Instant,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.reader_bodies.active.take() else {
            return;
        };
        for id in active.ids {
            match &result {
                Ok(failed) if !failed.contains(&id) => {
                    if self
                        .reader_bodies
                        .started
                        .get(&id.0)
                        .is_some_and(|started| {
                            at.saturating_duration_since(*started) < reader_body_worker::SHOW_AFTER
                        })
                    {
                        self.reader_bodies.fast_completed.insert(id.0.clone());
                    }
                    self.reader_bodies.completed.insert(id.0);
                }
                outcome => {
                    let failure = outcome
                        .as_ref()
                        .err()
                        .copied()
                        .unwrap_or(reader_body_worker::Failure::Failed);
                    self.reader_bodies.failed.insert(id.0, failure);
                }
            }
        }
        self.reread_open_thread(cx);
        if self.session.search.is_some() {
            if let Some(message) = self.session.messages.get(self.session.message_cursor) {
                self.refresh_search_snippet(MessageId(message.id.clone()), cx);
            }
        } else {
            self.request_threads(ReadIntent::default(), cx);
        }
        cx.notify();
    }

    /// Read the open thread again, for parts that were written since.
    fn reread_open_thread(&mut self, cx: &mut Context<Self>) {
        if self.open_thread.is_some() && self.open_thread == self.session.cursor_id {
            self.request_messages(true, cx);
        }
    }

    /// Run a mailbox change on the store thread, then reread the folder.
    fn change_mailbox<T: Send + 'static>(
        &mut self,
        change: impl FnOnce(&fell_core::Store) -> Result<T, fell_core::Error> + Send + 'static,
        done: impl FnOnce(
            &mut Self,
            Result<T, fell_core::Error>,
            &mut Context<Self>,
        ) -> Option<ReadIntent>
        + 'static,
        cx: &mut Context<Self>,
    ) {
        self.picker_move_undo = None;
        // Retain the current view while the write runs. It will be
        // reread once the store can see the change.
        self.begin_search_refresh(cx);
        let reply = self.store.call(change);
        cx.spawn(async move |this, cx| {
            finish_mailbox_change(reply, |result| {
                let _ = this.update(cx, |inbox, cx| {
                    if result.is_ok()
                        && let Some(queue) = &inbox.notifications
                    {
                        queue.refresh();
                    }
                    let after = done(inbox, result, cx);
                    if inbox.session.search.is_some() {
                        let select = after
                            .as_ref()
                            .and_then(|intent| intent.select.as_ref())
                            .map(|key| key.thread_id.0.clone());
                        inbox.refresh_saved_search_folder(select, cx);
                        inbox.refresh_search(cx);
                    }
                    if let Some(after) = after {
                        inbox.request_threads(after, cx);
                    }
                    cx.notify();
                });
            })
            .await;
        })
        .detach();
    }

    fn apply_draft_write_notice(
        &mut self,
        status: fell_core::compose::DraftSaveStatus,
        mut lines: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(warning) = status.warning() {
            lines.insert(0, warning.into());
        }
        if !lines.is_empty() {
            self.session
                .set_toast(draft_notice(&self.session.keymap, lines.join(" · "), true));
            cx.notify();
        } else if self
            .session
            .status_notice()
            .is_some_and(|notice| present::is_pending_draft_save_warning(&notice.text))
        {
            self.session.show_toast("Draft saved", false);
            cx.notify();
        }
    }

    fn set_write_back_status(&mut self, status: WriteBackStatus) {
        self.session.write_back_notice = persistent_write_back_notice(&self.session, &status);
        self.write_back_status = status;
    }

    fn dismiss_write_back_notices(&mut self, cx: &mut Context<Self>) {
        let Some(sync) = &self.sync else {
            return;
        };
        if self.write_back_status.notices.is_empty() {
            return;
        }
        let append_sent = sync.append_sent();
        let account = self.account_id.clone();
        let ids: Vec<_> = self
            .write_back_status
            .notices
            .iter()
            .map(|(id, _)| *id)
            .collect();
        let reply = self.store.call(move |store| {
            store.acknowledge_write_back(&account, &ids)?;
            Ok((ids, store.write_back_status(&account, append_sent)?))
        });
        cx.spawn(async move |this, cx| {
            finish_mailbox_change(reply, |result| {
                let _ = this.update(cx, |inbox, cx| match result {
                    Ok((ids, status)) if !inbox.retired => {
                        inbox.dismissed_write_back_notices.extend(ids);
                        if inbox
                            .write_back_status
                            .notices
                            .iter()
                            .any(|(id, _)| inbox.dismissed_write_back_notices.contains(id))
                        {
                            inbox.set_write_back_status(status);
                            cx.notify();
                        }
                    }
                    Ok(_) => {}
                    Err(error) => fell_core::diagnostic!(
                        WARN,
                        "Could not dismiss write-back notices",
                        error = &error as &dyn std::error::Error
                    ),
                });
            })
            .await;
        })
        .detach();
    }

    /// Say so in the status bar when a review window an agent opened closes,
    /// so the person knows the draft was kept and nothing was sent.
    fn watch_reviews(&mut self, cx: &mut Context<Self>) {
        let Some(hub) = cx
            .try_global::<crate::draft_host::AgentDrafts>()
            .map(|drafts| drafts.0.clone())
        else {
            return;
        };
        let (tx, mut events) = futures::channel::mpsc::unbounded::<()>();
        hub.subscribe_with(move || tx.unbounded_send(()).is_ok());
        let store = self.store.clone();
        let account = self.account_id.clone();
        self.reviews = Some(cx.spawn(async move |this, cx| {
            while events.next().await.is_some() {
                while events.try_recv().is_ok() {}
                let closed = if let Some(notice) = hub.take_close_notices_for(&account).pop() {
                    let notice = if notice.needs_local_write() {
                        cx.background_executor()
                            .spawn(async move { notice.after_local_write() })
                            .await
                    } else {
                        notice
                    };
                    if notice.server_save().is_some() {
                        store.call(move |store| notice.resolve(store)).await.ok()
                    } else {
                        Some(notice.into_line())
                    }
                } else {
                    None
                };
                let alive = this
                    .update(cx, |inbox, cx| {
                        // A draft changed, was sent, or is new: the drafts
                        // list on screen follows.
                        if inbox.session.in_drafts() {
                            inbox.request_threads(ReadIntent::default(), cx);
                        }
                        if let Some((mut line, warn)) = closed {
                            if inbox.session.in_drafts()
                                && let Some(trimmed) = line.strip_suffix("  ·  gd drafts")
                            {
                                line = trimmed.to_owned();
                            }
                            let handoff = present::is_draft_save_warning(&line);
                            let notice = draft_notice(&inbox.session.keymap, line, warn);
                            if handoff {
                                inbox.motion.hand_off_notice(notice.clone());
                            }
                            inbox.session.set_toast(notice);
                            if handoff {
                                inbox.expire_action_notice(cx);
                            }
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        }));
    }

    fn show_sent_copy(
        &mut self,
        thread: ThreadId,
        mut message: fell_core::Message,
        rich: Rich,
        cx: &App,
    ) {
        let row = if self.session.all_inboxes {
            all_inboxes::row_id(&message.account_id, &thread)
        } else {
            thread.0
        };
        if self.open_thread.as_deref() != Some(row.as_str())
            || self.session.cursor_id != self.open_thread
            || !self.search_preview_current()
            || self
                .session
                .messages
                .iter()
                .any(|shown| shown.id == message.headers.message_id.as_str())
        {
            return;
        }
        let (roles, names, viewing) = self.all_reader_scope(cx);
        let parts = message.parts.take();
        let mut shown = present::conversation(
            std::slice::from_ref(&message),
            &self.session.account_email,
            &roles,
            &names,
            &viewing,
        )
        .remove(0);
        shown.rich = rich;
        if let Some(parts) = parts {
            shown.attachments = attachments::visible_parts(parts.mime_parts);
        }
        // A stale read must not replace the just-committed reply. Keep the
        // reader's existing cursor and viewport, and fade in the new body.
        self.conv_gen.fetch_add(1, Ordering::SeqCst);
        let follow = self.conversation_at_bottom()
            && self.session.message_cursor + 1 == self.session.messages.len();
        let anchor = if self.conv_layout_current && self.motion.conv_glide.is_none() {
            ScrollAnchor::capture(&self.conv_scroll, usize::from(self.conv_note_slot))
        } else {
            None
        };
        self.invalidate_conversation_layout();
        self.motion.message_arrived(&shown.id);
        let messages = &mut self.session.messages;
        let at = messages.partition_point(|old| old.date_unix <= shown.date_unix);
        messages.insert(at, shown);
        self.sent_arrival_anchor = anchor.map(|mut anchor| {
            anchor.index += usize::from(at <= anchor.index);
            anchor
        });
        if follow && at + 1 == messages.len() {
            self.session.message_cursor = at;
            self.reveal = Reveal::Following(RevealPhase::Laying);
        } else if at <= self.session.message_cursor && messages.len() > 1 {
            self.session.message_cursor += 1;
        }
    }

    fn watch_dates(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(15))
                    .await;
                let alive = this.update(cx, |_, cx| cx.notify()).is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    fn apply_move(&mut self, edit: crate::model::MoveEdit, cx: &mut Context<Self>) {
        if self.session.all_inboxes {
            self.all_move(edit, cx);
            return;
        }
        let search = self.session.search.is_some();
        let account = self.account_id.clone();
        let crate::model::MoveEdit {
            scopes,
            destination,
        } = edit;
        let ids: Vec<_> = scopes.iter().map(|(id, _)| id.0.clone()).collect();
        let to = destination.clone();
        let key = self.selected_key();
        let picker_move = (!search && !self.session.roles.is_view(&self.session.list_folder))
            .then(|| self.start_picker_move());
        if picker_move.is_some() {
            self.take_out_of_list(&ids, cx);
        }
        let undo_requested = picker_move.clone();
        self.change_mailbox(
            move |store| store.move_scoped_threads(&account, &scopes, &to),
            move |inbox, result, _| {
                for id in &ids {
                    inbox.pending_removals.remove(id);
                }
                match result {
                    Ok((_, count)) => {
                        if !undo_requested
                            .as_ref()
                            .is_some_and(|requested| requested.get())
                        {
                            let label = inbox.session.folder_text(&destination);
                            inbox.session.show_toast(moved_notice(count, &label), false);
                        }
                        inbox.send_to_server();
                        Some(ReadIntent {
                            changed: true,
                            ..ReadIntent::default()
                        })
                    }
                    Err(err) => {
                        inbox.session.show_toast(err.to_string(), true);
                        Some(ReadIntent {
                            changed: true,
                            select: key,
                            ..ReadIntent::default()
                        })
                    }
                }
            },
            cx,
        );
        self.picker_move_undo = picker_move;
    }

    fn start_picker_move(&mut self) -> Rc<Cell<bool>> {
        let now = self.motion.clock.now();
        self.motion.accept_move_picker(now);
        Rc::new(Cell::new(false))
    }

    fn begin_picker_move_undo(&mut self) {
        if let Some(requested) = self.picker_move_undo.take() {
            requested.set(true);
            if let Some(shift) = self.motion.list.as_mut() {
                shift.pause_for_picker_undo(self.frame_now);
            }
            self.session.show_toast("Undoing…", false);
        }
    }

    fn undo_in_progress(&self) -> bool {
        self.undos_in_flight > 0
            || self
                .all_inboxes
                .as_ref()
                .is_some_and(|all| all.undo_queued())
    }

    /// Local actions may have queued a server write: send it now
    /// rather than at the next pass.
    fn send_to_server(&self) {
        if let Some(sync) = &self.sync {
            sync.write_back_now();
        }
    }

    /// Remove the selected threads in this frame and select the row that
    /// takes the cursor's place.
    fn remove_threads(&mut self, ids: Vec<String>, removal: Removal, cx: &mut Context<Self>) {
        if self.session.all_inboxes {
            self.all_removal(ids, removal, cx);
            return;
        }
        let (ids, drafts) = self.session.split_removal_targets(ids);
        if ids.is_empty() && !drafts.is_empty() {
            self.session.show_toast(DRAFT_NOT_THREAD, true);
            return;
        }
        if self.session.search.is_some() {
            self.remove_search_threads(ids, removal, cx);
            return;
        }
        if self.session.folder != self.session.list_folder {
            self.session
                .show_toast("The folder is still loading", false);
            return;
        }
        if ids.is_empty() {
            self.session.show_toast("No conversation", true);
            return;
        }
        let key = ids.iter().find_map(|id| {
            self.session
                .threads
                .iter()
                .find(|row| &row.id == id)
                .map(row_key)
        });
        let roles = &self.session.roles;
        let folder = self.session.list_folder.clone();
        let spam_to = if roles.is(FolderRole::Junk, &folder) {
            FolderRole::Inbox
        } else {
            FolderRole::Junk
        };
        let destination = self
            .session
            .folder_text(roles.name(if removal == Removal::Delete {
                FolderRole::Trash
            } else {
                spam_to
            }));
        let account = self.account_id.clone();
        let threads: Vec<ThreadId> = ids.iter().cloned().map(ThreadId).collect();
        self.session.picked.clear();
        self.session.visual = false;
        self.session.anchor_id = None;
        if key.is_some() && !roles.is_view(&folder) {
            self.take_out_of_list(&ids, cx);
        }
        self.change_mailbox(
            move |store| removal.in_folder(store, &account, threads, folder),
            move |inbox, result, _| {
                for id in &ids {
                    inbox.pending_removals.remove(id);
                }
                match result {
                    Ok(count) => {
                        let done_text = match removal {
                            Removal::Archive => archived_notice(count, ids.len()),
                            Removal::Delete | Removal::Spam => moved_notice(count, &destination),
                            Removal::Purge { .. } if count == 1 => "Removed from Fell".to_owned(),
                            Removal::Purge { .. } => format!("Removed {count} from Fell"),
                        };
                        inbox.session.show_toast(done_text, false);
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
                        Some(ReadIntent {
                            changed: true,
                            select: key,
                            ..ReadIntent::default()
                        })
                    }
                }
            },
            cx,
        );
    }

    /// Remove `ids` from the rows on screen before their write lands and
    /// open the row that took their place. Rows below slide up together.
    fn take_out_of_list(&mut self, ids: &[String], cx: &mut Context<Self>) {
        self.pending_removals.extend(ids.iter().cloned());
        self.remove_list_rows(ids, cx);
    }

    /// Slide departed rows away and open the next conversation.
    fn remove_list_rows(&mut self, ids: &[String], cx: &mut Context<Self>) {
        self.settle_density();
        let row_px = self.rows.height;
        let mut drawn = self.drawn_rows();
        // The action may have cleared visual mode or the marks already.
        for row in &mut drawn {
            row.selected |= ids.contains(&row.row.id);
        }
        for id in ids {
            self.session.remove_thread(id);
        }
        self.scroll_list_to_cursor();
        let change = if ids.len() > 1 {
            ListChange::BatchLeave { row_height: row_px }
        } else {
            ListChange::Shift
        };
        self.start_list_shift(drawn, change, None, false);
        self.request_messages(true, cx);
        // The removed row was the last one loaded: load the row after it.
        self.issue_fetch(cx);
    }

    /// List position of the selected row, to recover it if a move fails.
    fn selected_key(&self) -> Option<ListKey> {
        let id = self.session.cursor_id.as_ref()?;
        self.session
            .threads
            .iter()
            .find(|row| &row.id == id)
            .map(row_key)
    }

    fn read_label_targets(&mut self, cx: &mut Context<Self>) {
        if self.session.all_inboxes {
            self.read_all_label_targets(cx);
            return;
        }
        use futures::future::{Either, select};

        self.label_targets_read += 1;
        self.motion.reset_label_marks();
        let generation = self.label_targets_read;
        let account = self.account_id.clone();
        let ids = self.session.label_target_ids().to_vec();
        let reply = self
            .store
            .call(move |store| store.thread_labels(&account, &ids));
        let deadline = cx.background_executor().timer(Duration::from_millis(50));
        cx.spawn(async move |this, cx| {
            let result = match select(reply, deadline).await {
                Either::Left((result, _)) => result,
                Either::Right((_, reply)) => {
                    let _ = this.update(cx, |inbox, cx| {
                        if inbox.label_targets_read == generation {
                            inbox.session.open_label_picker();
                            cx.notify();
                        }
                    });
                    reply.await
                }
            };
            let result = result
                .map_err(|_| "The mailbox store is unavailable".into())
                .and_then(|result| result.map_err(|err| err.to_string()));
            let _ = this.update(cx, |inbox, cx| {
                if inbox.label_targets_read != generation || !inbox.session.label_picker_active() {
                    return;
                }
                let late = inbox.session.visible_overlay() == Overlay::Folders;
                let before = inbox.before_step();
                let step = inbox.session.load_label_targets(result, &[]);
                if late && inbox.session.label_picker_active() {
                    let now = inbox.motion.clock.now();
                    inbox.motion.fade_label_marks(now);
                }
                inbox.apply_step(step, before, cx);
            });
        })
        .detach();
    }

    fn apply_labels(&mut self, edit: LabelEdit, cx: &mut Context<Self>) {
        if self.session.all_inboxes {
            self.all_labels(edit, cx);
            return;
        }
        let now = self.motion.clock.now();
        let leaving_scope = !edit.add
            && self.session.list_label.as_deref() == Some(&edit.name)
            && self.session.search.is_none();
        self.session.label_rows(&edit, leaving_scope);
        let pending = self.pending_labels.start(edit.clone());
        for row in self
            .session
            .threads
            .iter()
            .filter(|row| edit.ids.contains(&row.id))
        {
            self.row_widths.observe_labels(&row.id, &row.labels, now);
        }
        let account = self.account_id.clone();
        let threads: Vec<_> = edit.ids.into_iter().map(ThreadId).collect();
        let count = threads.len();
        let notice = present::LabelNotice {
            verb: if edit.add { "Applied" } else { "Removed" },
            label: present::display_safe(&edit.name),
            relation: if edit.add { "to" } else { "from" },
            subject: self
                .session
                .label_target_subject()
                .map(present::display_safe),
            count,
            undo: !edit.add,
        };
        let change = if edit.add {
            fell_core::LabelChange::Add(edit.name)
        } else {
            fell_core::LabelChange::Remove(edit.name)
        };
        self.change_mailbox(
            move |store| store.label_threads(&account, &threads, change),
            move |inbox, result, cx| {
                inbox
                    .pending_labels
                    .finish(pending, result.is_ok().then_some(inbox.read_gen));
                match result {
                    Ok(_) => {
                        inbox.session.show_label_toast(notice);
                        inbox.expire_action_notice(cx);
                        inbox.send_to_server();
                    }
                    Err(err) => inbox.session.show_toast(err.to_string(), true),
                }
                Some(ReadIntent {
                    changed: true,
                    ..ReadIntent::default()
                })
            },
            cx,
        );
    }

    fn apply_undo(&mut self, cx: &mut Context<Self>) {
        if self.session.all_inboxes {
            self.undo_all(cx);
            return;
        }
        self.undo_mailbox(None, cx);
    }

    fn undo_mailbox(
        &mut self,
        notice: Option<(crate::notifications::Receipt, i64)>,
        cx: &mut Context<Self>,
    ) {
        let account = self.account_id.clone();
        let folder = self.session.folder.clone();
        let reading = folder.clone();
        let label = self.session.label_scope.clone();
        let reading_label = label.clone();
        let cursor = self.session.cursor_id.clone();
        let focused = self
            .session
            .messages
            .get(self.session.message_cursor)
            .map(|message| MessageId(message.id.clone()));
        let expected = notice.as_ref().map(|(_, action_id)| *action_id);
        if expected.is_none() {
            self.begin_picker_move_undo();
        }
        self.undos_in_flight += 1;
        self.change_mailbox(
            move |store| {
                let (action, note_notice, restored) = match expected {
                    Some(id) => store
                        .undo_notification(&account, id)
                        .map(|(action, restored)| (action, None, restored)),
                    None => store.undo_with_note(&account),
                }?;
                let grouping = matches!(
                    action.kind,
                    fell_core::ActionKind::SplitThread | fell_core::ActionKind::MergeThreads
                );
                let regroup_to = if grouping && let Some(focused) = focused {
                    store
                        .thread_for_message(&account, &focused)?
                        .filter(|id| restored.contains(id))
                } else {
                    None
                };
                let select = if grouping {
                    regroup_to.as_ref().and_then(|id| {
                        store
                            .threading_list_key(&account, id, &reading, reading_label.as_deref())
                            .ok()
                            .flatten()
                    })
                } else {
                    restored_folder_key(store, &account, &reading, &restored)
                };
                Ok((action, note_notice, restored, select, grouping, regroup_to))
            },
            move |inbox, result, cx| {
                inbox.undos_in_flight -= 1;
                match result {
                    Ok((action, note_notice, mut restored, select, grouping, regroup_to)) => {
                        if note_notice.is_some() || grouping {
                            inbox.note_generation = inbox.note_generation.wrapping_add(1);
                        }
                        if action.kind == fell_core::ActionKind::DiscardDrafts {
                            inbox.send_to_server();
                            inbox.session.show_toast(action.summary, false);
                            return Some(ReadIntent {
                                changed: true,
                                ..ReadIntent::default()
                            });
                        }
                        let text = undo_notice(action.kind, notice.is_some());
                        if let Some((receipt, _)) = notice {
                            inbox.forget_notification_undo(action.id, cx);
                            inbox.notification_feedback(receipt, text.into(), None, false);
                        } else if let Some(notice) = note_notice {
                            inbox.session.show_toast(notice, false);
                        } else if let Some(target) = action.label_undo_target {
                            let (count, subject) = match target {
                                LabelUndoTarget::Conversation(subject) => {
                                    (1, Some(present::display_safe(&subject)))
                                }
                                LabelUndoTarget::Conversations(count) => (count, None),
                            };
                            let (verb, label, relation) =
                                action.summary.strip_prefix("removed label ").map_or_else(
                                    || {
                                        (
                                            "Removed",
                                            action
                                                .summary
                                                .strip_prefix("added label ")
                                                .unwrap_or(&action.summary),
                                            "from",
                                        )
                                    },
                                    |label| ("Restored", label, "to"),
                                );
                            inbox.session.show_label_toast(present::LabelNotice {
                                verb,
                                label: present::display_safe(label),
                                relation,
                                subject,
                                count,
                                undo: false,
                            });
                        } else {
                            inbox.session.show_toast(text, false);
                        }
                        inbox.expire_action_notice(cx);
                        inbox.send_to_server();
                        let still_viewing =
                            inbox.session.folder == folder && inbox.session.label_scope == label;
                        let follow_group =
                            grouping && still_viewing && inbox.session.cursor_id == cursor;
                        if follow_group
                            && let Some(target) = regroup_to
                            && (select.is_some() || inbox.session.search.is_some())
                        {
                            inbox.regroup_to = Some(target.clone());
                            if inbox.session.search.is_some() {
                                inbox.search_view.prefer = vec![target];
                            }
                        } else if !grouping
                            && inbox.session.search.is_some()
                            && !restored.is_empty()
                        {
                            inbox.search_view.prefer = std::mem::take(&mut restored);
                        }
                        let select =
                            select.filter(|_| still_viewing && (!grouping || follow_group));
                        Some(ReadIntent {
                            changed: true,
                            refresh_open: grouping,
                            hold_selection: follow_group,
                            select,
                            restored: if still_viewing && !grouping {
                                restored
                            } else {
                                Vec::new()
                            },
                            ..ReadIntent::default()
                        })
                    }
                    Err(err) => {
                        let raw = err.to_string();
                        let (text, alert) = if raw == "nothing to undo" {
                            ("Nothing to undo".into(), false)
                        } else {
                            (raw, true)
                        };
                        if let Some((receipt, _)) = notice {
                            inbox.notification_feedback(receipt, text, None, alert);
                        } else {
                            inbox.session.show_toast(text, alert);
                        }
                        // An earlier undo may still have a read to land.
                        // Keep its painted rows steady until that read returns.
                        let ready = inbox.undos_in_flight == 0 && !inbox.read_in_flight;
                        if ready && inbox.read_wanted.is_none() {
                            let now = inbox.motion.clock.now();
                            inbox.motion.resume_list(now);
                        }
                        ready.then(|| inbox.read_wanted.take()).flatten()
                    }
                }
            },
            cx,
        );
    }

    fn discard_drafts(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        let Some(hub) = cx
            .try_global::<crate::draft_host::AgentDrafts>()
            .map(|drafts| drafts.0.clone())
        else {
            return;
        };
        let account = self.account_id.clone();
        self.change_mailbox(
            move |store| hub.discard(store, &account, &ids),
            |inbox, result, _| {
                match result {
                    Ok(()) => {
                        inbox.session.picked.clear();
                        inbox.session.visual = false;
                    }
                    Err(err) => inbox.session.show_toast(err.to_string(), true),
                }
                Some(ReadIntent {
                    changed: true,
                    ..ReadIntent::default()
                })
            },
            cx,
        );
    }

    /// Write a read, unread, or star the rows already show. A failure says
    /// so and rereads the folder, so the rows go back to what is stored.
    fn apply_flags(&mut self, edit: FlagEdit, cx: &mut Context<Self>) {
        if self.session.all_inboxes {
            self.all_flags(edit, cx);
            return;
        }
        if self.session.search.is_some() {
            let Some(scopes) = self.session.search_scopes(&edit.ids) else {
                return;
            };
            let account = self.account_id.clone();
            self.change_mailbox(
                move |store| store.flag_scoped_threads(&account, &scopes, edit.change),
                |inbox, result, _| {
                    match result {
                        Ok(Some(_)) => inbox.send_to_server(),
                        Ok(None) => {}
                        Err(err) => inbox.session.show_toast(err.to_string(), true),
                    }
                    Some(ReadIntent {
                        changed: true,
                        ..ReadIntent::default()
                    })
                },
                cx,
            );
            return;
        }
        self.flag_gen += 1;
        let generation = self.flag_gen;
        for id in &edit.ids {
            self.protect_flag(id, edit.change, generation, None);
        }
        let account = self.account_id.clone();
        let folder = if self.session.list_label.is_some()
            || matches!(
                self.session.list_folder.as_str(),
                fell_core::store::MUTED | fell_core::store::SNOOZED
            ) {
            String::new()
        } else {
            self.session.list_folder.clone()
        };
        let threads: Vec<ThreadId> = edit.ids.iter().cloned().map(ThreadId).collect();
        let change = edit.change;
        let ids = edit.ids;
        self.change_mailbox(
            move |store| store.flag_threads(&account, &threads, &folder, change),
            move |inbox, result, _| {
                for id in ids {
                    if let Some(flags) = inbox.pending_flags.get_mut(&id) {
                        let slot = flags.slot(change);
                        if let Some(flag) = slot.as_mut().filter(|flag| flag.write == generation) {
                            if result.is_ok() {
                                flag.through = Some(inbox.read_gen);
                            } else {
                                *slot = None;
                            }
                        }
                    }
                }
                match result {
                    Ok(Some(_)) => inbox.send_to_server(),
                    Ok(None) => {}
                    Err(err) => inbox.session.show_toast(err.to_string(), true),
                }
                Some(ReadIntent {
                    changed: true,
                    ..ReadIntent::default()
                })
            },
            cx,
        );
    }

    fn protect_flag(
        &mut self,
        id: &str,
        change: FlagChange,
        write: u64,
        through: Option<u64>,
    ) -> bool {
        let slot = self
            .pending_flags
            .entry(id.into())
            .or_default()
            .slot(change);
        if slot.as_ref().is_some_and(|flag| flag.write > write) {
            return false;
        }
        *slot = Some(PendingFlag {
            write,
            value: matches!(change, FlagChange::Unread | FlagChange::Star),
            through,
        });
        true
    }

    fn toggle_off_page_flags(&mut self, ids: Vec<String>, star: bool, cx: &mut Context<Self>) {
        if self.session.all_inboxes {
            self.toggle_all_flags(ids, star, cx);
            return;
        }
        if self.session.folder != self.session.list_folder
            || self.session.label_scope != self.session.list_label
        {
            self.session
                .show_toast("The folder is still loading", false);
            return;
        }
        let account = self.account_id.clone();
        let folder = self.session.list_folder.clone();
        let label = self.session.list_label.clone();
        let selected = ids.len();
        self.flag_gen += 1;
        let generation = self.flag_gen;
        let targets = ids.clone();
        let scope = (folder.clone(), label.clone());
        self.change_mailbox(
            move |store| {
                use fell_core::store::ListSource;
                let source = label
                    .as_deref()
                    .map_or(ListSource::Folder(&folder), ListSource::Label);
                store.toggle_selected_flags(&account, &ids, source, star)
            },
            move |inbox, result, _| match result {
                Ok((change, count)) => {
                    // The transaction decides the direction using every
                    // selected row, including the ones we cannot see yet.
                    if inbox.session.search.is_none()
                        && inbox.session.list_folder == scope.0
                        && inbox.session.list_label == scope.1
                    {
                        let mut loaded: Vec<_> = inbox
                            .session
                            .threads
                            .iter()
                            .filter(|row| targets.contains(&row.id))
                            .map(|row| row.id.clone())
                            .collect();
                        loaded.retain(|id| {
                            inbox.protect_flag(id, change, generation, Some(inbox.read_gen))
                        });
                        inbox.session.mark_rows(loaded, change);
                    }
                    inbox.session.show_flag_notice(change, selected, count);
                    inbox.send_to_server();
                    Some(ReadIntent {
                        changed: true,
                        ..ReadIntent::default()
                    })
                }
                Err(err) => {
                    inbox.session.show_toast(err.to_string(), true);
                    None
                }
            },
            cx,
        );
    }

    /// Opened with a read delay: mark the thread read if it is still open
    /// when the delay runs out.
    fn read_after(&mut self, read: ReadDwell, cx: &mut Context<Self>) {
        let delay = self.session.read_dwell_ms;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(delay))
                .await;
            let _ = this.update(cx, |inbox, cx| {
                if let Some(edit) = inbox.session.read_after_dwell(read) {
                    inbox.apply_flags(edit, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn watch_reply_check(&self, id: fell_core::MessageId, cx: &mut Context<Self>) {
        if cx
            .global_mut::<ReplyChecks>()
            .for_account_mut(&self.account_id)
            .watch(id.clone())
        {
            self.refresh_reply_checks(vec![id], cx);
            cx.notify();
        }
    }

    fn watch_held_draft(
        &self,
        hub: &fell_core::compose::DraftHub,
        id: &str,
        cx: &mut Context<Self>,
    ) {
        let parent = hub.with_session(id, |session| {
            if session.account_id() == &self.account_id && session.reply_parts().reply_to_unverified
            {
                session
                    .fields()
                    .in_reply_to
                    .as_ref()
                    .map(fell_core::MessageId::new)
            } else {
                None
            }
        });
        if let Some(Some(parent)) = parent {
            self.watch_reply_check(parent, cx);
        }
    }

    /// `c` (no id) or Enter on a draft row: bring the compose window up on
    /// the draft. A live draft shows at once; otherwise it is created or read
    /// from the mailbox off this thread, then shown.
    fn open_draft(
        &mut self,
        id: Option<String>,
        remote: Option<(ThreadId, fell_core::RemoteId)>,
        cx: &mut Context<Self>,
    ) {
        let Some(hub) = cx
            .try_global::<crate::draft_host::AgentDrafts>()
            .map(|drafts| drafts.0.clone())
        else {
            self.session
                .show_toast("Compose is not available here", true);
            return;
        };
        if let Some(id) = &id
            && crate::draft_host::show_draft(&hub, id)
        {
            self.watch_held_draft(&hub, id, cx);
            return;
        }
        let home = match self.draft_home.clone() {
            Ok(home) => home,
            Err(err) => {
                self.session.show_toast(err, true);
                return;
            }
        };
        let remote_open = remote.is_some();
        if let Some((thread, _)) = &remote {
            if self.opening_draft.is_some() {
                return;
            }
            let started = Instant::now();
            self.opening_draft = Some(OpeningServerDraft {
                thread: thread.clone(),
                started,
                ready: None,
            });
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(DRAFT_OPEN_FEEDBACK).await;
                let _ = this.update(cx, |inbox, cx| {
                    if inbox
                        .opening_draft
                        .as_ref()
                        .is_some_and(|open| open.started == started)
                    {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        let account = self.account_id.clone();
        let from = fell_core::compose::configured_from(
            &self.session.account_name,
            &self.session.account_email,
        );
        let creating = id.is_none() && remote.is_none();
        // The draft goes live in the hub off this thread; only showing it
        // happens here.
        let task = cx.background_executor().spawn({
            let hub = hub.clone();
            async move {
                match (id, remote) {
                    (Some(id), _) => home
                        .open(&hub, &id, &account)
                        .map(|()| id)
                        .map_err(fell_core::Error::Action),
                    (None, Some((_, source))) => home.open_server_draft(&hub, &account, &source),
                    (None, None) => home
                        .new_draft(&hub, &account, &from)
                        .map_err(fell_core::Error::Action),
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |inbox, cx| {
                match result {
                    Ok(id) => {
                        if remote_open && let Some(open) = &mut inbox.opening_draft {
                            open.ready = Some(id.clone());
                        }
                        inbox.watch_held_draft(&hub, &id, cx);
                        if !crate::draft_host::show_draft(&hub, &id) && remote_open {
                            inbox.finish_server_draft_open(None, cx);
                            inbox.session.show_toast("Couldn't open the draft.", true);
                        }
                    }
                    Err(err) => {
                        if remote_open {
                            inbox.finish_server_draft_open(None, cx);
                        }
                        fell_core::diagnostic!(
                            WARN,
                            "Could not open compose draft",
                            error = &err as &dyn std::error::Error
                        );
                        let text = if remote_open {
                            fell_core::compose::server_draft_open_notice(&err)
                        } else if creating {
                            format!("Couldn't start a draft. {err}")
                        } else {
                            format!("Couldn't open the draft. {err}")
                        };
                        inbox.session.show_toast(text, true);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn finish_server_draft_open(&mut self, local_id: Option<&str>, cx: &mut Context<Self>) {
        let Some(open) = self.opening_draft.take() else {
            return;
        };
        if self.session.in_drafts() {
            if let Some(id) = local_id
                && self.session.cursor_id.as_deref() == Some(open.thread.as_str())
            {
                self.session.cursor_id = Some(present::draft_row_id(id));
            }
            self.request_threads(
                ReadIntent {
                    refresh_open: true,
                    ..ReadIntent::default()
                },
                cx,
            );
        }
        cx.notify();
    }

    fn refresh_closing_draft(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.session.cursor_draft() == Some(id)
            && let Some(index) = self.drafts.iter().position(|draft| draft.id == id)
            && let Some(draft) = self.live_drafts(vec![self.drafts[index].clone()], cx).pop()
        {
            if let Some(row) = self
                .session
                .threads
                .iter_mut()
                .find(|row| row.draft.as_deref() == Some(id))
                && let Some(updated) = present::draft_rows(std::slice::from_ref(&draft)).pop()
            {
                *row = updated;
            }
            self.drafts[index] = draft;
            self.read_selected_messages(true, cx);
        }
        self.request_threads(
            ReadIntent {
                refresh_open: true,
                ..ReadIntent::default()
            },
            cx,
        );
        cx.notify();
    }

    /// `r`, `R`, `f`: start a reply, reply all, or forward of the message
    /// the model picked, and bring the compose window up on it. The parent
    /// is read on the store thread and the draft is written off this one.
    fn start_reply(
        &mut self,
        kind: ReplyKind,
        suggestion: Option<crate::model::NoteRequest>,
        cx: &mut Context<Self>,
    ) {
        if !self.bind_all_reader(cx) {
            self.session.show_toast("The mailbox is unavailable", true);
            return;
        }
        let forwarding = kind == ReplyKind::Forward;
        if forwarding && (self.forwarding_attachments || self.attachment_busy) {
            self.session
                .show_toast("An attachment action is already in progress", false);
            return;
        }
        // The conversation on screen must be the selected row's: right
        // after a move, it can still be the last row's.
        let loaded = self.open_thread.is_some() && self.open_thread == self.session.cursor_id;
        let Some(target) = self.session.reply_target().filter(|_| loaded) else {
            self.session
                .show_toast("The conversation is still loading", false);
            return;
        };
        let parent_id = fell_core::MessageId::new(&target.id);
        self.reader_selection.close_menu();
        // Selected text in the message being answered: the reply quotes
        // just that.
        let excerpt = (!forwarding)
            .then(|| self.reply_excerpt(&target.id))
            .flatten();
        let whole_reply = !forwarding && excerpt.is_none();
        let Some(hub) = cx
            .try_global::<crate::draft_host::AgentDrafts>()
            .map(|drafts| drafts.0.clone())
        else {
            self.session
                .show_toast("Compose is not available here", true);
            return;
        };
        let home = match self.draft_home.clone() {
            Ok(home) => home,
            Err(err) => {
                self.session.show_toast(err, true);
                return;
            }
        };
        if let Some(note) = &suggestion {
            self.note_in_flight = Some(note.id);
        }
        self.forwarding_attachments |= forwarding;
        let account = self.account_id.clone();
        let email = self.session.account_email.clone();
        let (roles, _, _) = self.all_reader_scope(cx);
        let source = self.attachment_source();
        let read = self.store.call({
            let account = account.clone();
            move |store| {
                let mut parent = store.message(&account, &parent_id)?;
                if whole_reply && let Some(parent) = parent.as_mut() {
                    match store.message_body(&account, &parent.headers.message_id) {
                        Ok(parts) => parent.parts = parts,
                        Err(error) => fell_core::diagnostic!(
                            DEBUG,
                            "Could not read the formatted reply source",
                            error = &error as &dyn std::error::Error
                        ),
                    }
                }
                let parts =
                    if forwarding && parent.as_ref().is_some_and(|parent| parent.has_attachment) {
                        store.message_attachments(&account, &parent_id)?
                    } else {
                        None
                    };
                Ok::<_, fell_core::Error>((parent, parts))
            }
        });
        let configured = cx.background_executor().spawn({
            let account = account.clone();
            async move {
                crate::mailbox::send_account_config(&account)
                    .ok()
                    .flatten()
                    .filter(|config| !config.identities.is_empty())
                    .map(|config| config.compose_identities())
                    .unwrap_or_default()
            }
        });
        cx.spawn(async move |this, cx| {
            let reply_note = suggestion.clone();
            let result = match read.await {
                Ok(Ok((Some(mut parent), parts))) => {
                    let mut files = Vec::new();
                    if let Some(parts) = parts {
                        let parts = attachments::visible_parts(parts);
                        let omitted;
                        (files, omitted) = source
                            .forward_files(&this, cx, parent.headers.message_id.as_str(), parts)
                            .await;
                        // The existing quote and compose warning name just
                        // the files that could not be carried.
                        parent.has_attachment = !omitted.is_empty();
                        parent.attachment_names = omitted;
                    }
                    let identities = configured.await;
                    let mut own = fell_core::compose::own_addresses(&parent, &email, &roles);
                    own.extend(identities.iter().map(|identity| identity.address.clone()));
                    let from = fell_core::compose::reply_identity(&parent, &identities)
                        .map(fell_core::Identity::from_header)
                        .unwrap_or(email);
                    let (start, id) = cx
                        .background_executor()
                        .spawn(async move {
                            let offset = crate::present::local_offset(parent.headers.date_unix);
                            let mut start = fell_core::compose::start_reply_in_zone(
                                kind, &parent, &from, &own, offset, &roles,
                            );
                            if let Some((lines, blocks)) = &excerpt {
                                start
                                    .parts
                                    .set_quote_excerpt(&parent, offset, lines, blocks);
                            }
                            (start, parent.headers.message_id)
                        })
                        .await;
                    if start.parts.reply_to_unverified {
                        let _ = this.update(cx, |inbox, cx| {
                            if let Some(owner) = inbox
                                .all_inboxes
                                .as_ref()
                                .and_then(|all| all.members.get(account.as_str()))
                            {
                                owner.update(cx, |inbox, cx| inbox.watch_reply_check(id, cx));
                            } else if inbox.account_id == account {
                                inbox.watch_reply_check(id, cx);
                            }
                        });
                    }
                    let hub = hub.clone();
                    cx.background_executor()
                        .spawn(async move {
                            match reply_note {
                                Some(note) => {
                                    home.new_suggested_reply(&hub, &account, start, &note)
                                }
                                None => home.new_reply_with_files(&hub, &account, start, files),
                            }
                        })
                        .await
                }
                Ok(Ok((None, _))) => Err("the message is no longer in the mailbox".to_string()),
                Ok(Err(err)) => Err(err.to_string()),
                Err(_) => Err("the mailbox reader stopped".into()),
            };
            let _ = this.update(cx, |inbox, cx| {
                if forwarding {
                    inbox.forwarding_attachments = false;
                }
                match result {
                    Ok(id) => {
                        if let Some(note) = suggestion {
                            inbox.agent_note_resolved(&note);
                        }
                        crate::draft_host::show_draft(&hub, &id);
                    }
                    Err(err) => {
                        if suggestion.is_some() {
                            inbox.finish_note_decision();
                        }
                        let what = if kind == ReplyKind::Forward {
                            "start the forward"
                        } else {
                            "start the reply"
                        };
                        inbox
                            .session
                            .show_toast(format!("Couldn't {what}: {err}"), true);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn expire_action_notice(&mut self, cx: &mut Context<Self>) {
        self.dismiss_notice_after(self.session.toast_generation(), Duration::from_secs(3), cx);
    }

    fn dismiss_notice_after(
        &mut self,
        notice: u64,
        delay: std::time::Duration,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |inbox, cx| {
                if inbox.session.clear_toast_if(notice) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The drafts the store listed, with what the editor holds for any that
    /// are live: unsaved typing, and a send that just went out.
    fn live_drafts(&self, stored: Vec<DraftSummary>, cx: &mut Context<Self>) -> Vec<DraftSummary> {
        let Some(hub) = cx
            .try_global::<crate::draft_host::AgentDrafts>()
            .map(|drafts| drafts.0.clone())
        else {
            return stored;
        };
        let write_back = hub.server_drafts_enabled(&self.account_id);
        stored
            .into_iter()
            .filter_map(|draft| {
                match hub.with_session(&draft.id, |session| {
                    (
                        session.snapshot(),
                        session.send_lock(),
                        session.save_receipt(),
                    )
                }) {
                    Some((snap, lock, receipt)) => {
                        overlay_live_draft(draft, snap, lock, receipt, write_back)
                    }
                    None => Some(draft),
                }
            })
            .collect()
    }

    fn clear_open_message(&mut self) {
        self.retain_picker_reader();
        self.conversation_revision = self.conversation_revision.wrapping_add(1);
        self.body_loads.clear();
        self.reader_bodies.clear();
        self.invalidate_conversation_layout();
        self.session.messages.clear();
        if self.open_thread.take().is_some() {
            self.web_mail.close_thread();
        }
        self.open_subject.clear();
        self.opening_reader = None;
        self.note_pin = agent_notes::NotePin::default();
    }

    fn retain_picker_reader(&mut self) {
        if self.picker_reader.is_none()
            && self.session.search.is_none()
            && let Some(end) = self.motion.move_picker_exit_end()
            && self.motion.clock.now() < end
            && let Some(mut reader) = self.take_painted_reader()
        {
            reader.web = std::mem::take(&mut self.picker_web);
            self.picker_reader = Some(Rc::new(reader));
        }
    }

    fn picker_reader_fade(
        &self,
        id: &str,
        messages: &[ConvMessage],
        duration: Duration,
    ) -> Duration {
        if self.picker_reader.as_ref().is_some_and(|reader| {
            reader.thread == id
                && reader.at_default_landing
                && reader.quotes.is_empty()
                && reader.recipients.is_empty()
                && present::same_messages(&reader.messages, messages)
                && reader
                    .messages
                    .iter()
                    .zip(messages)
                    .all(|(held, incoming)| held.expanded == incoming.expanded)
        }) {
            Duration::ZERO
        } else {
            duration
        }
    }

    fn take_painted_reader(&mut self) -> Option<LeavingReader> {
        if !self.conv_layout_current || self.session.messages.is_empty() {
            return None;
        }
        let thread = self.open_thread.clone()?;
        let layout = self.painted_reader?;
        let disclosures = self.motion.disclosures(&self.session, self.frame_now);
        let offset = f32::from(clamped_offset(&self.conv_scroll));
        let max = f32::from(self.conv_scroll.max_offset().height);
        let at_default_landing = layout.message_cursor
            == self.session.messages.len().saturating_sub(1)
            && (present::conversation_fits(max)
                || self
                    .conv_scroll
                    .bounds_for_item(layout.message_cursor + usize::from(self.conv_note_slot))
                    .is_some_and(|item| {
                        let target = present::offset_to_message_top(
                            item.top().into(),
                            self.conv_scroll.bounds().top().into(),
                            max,
                        );
                        (offset - target).abs() <= 0.5
                    }));
        Some(LeavingReader {
            thread,
            subject: self.shown_subject(),
            messages: std::mem::take(&mut self.session.messages),
            offset,
            at_default_landing,
            layout,
            quotes: self.session.quotes_open.clone(),
            recipients: self.session.recipients_open.clone(),
            arrival: self.motion.arrival(self.frame_now),
            alphas: self.motion.body_alphas(self.frame_now),
            disclosures,
            feedback: self.reader_bodies.painted.clone(),
            web: HashMap::new(),
        })
    }

    /// The conversation now shows thread `id`'s messages.
    fn mark_open(&mut self, id: String, latest_note: Option<i64>) {
        self.conversation_revision = self.conversation_revision.wrapping_add(1);
        if self.open_thread.as_deref() != Some(&id) {
            self.web_mail.close_thread();
            self.reader_bodies.clear();
            self.reader_selection.reset();
            self.recipient_click = None;
            let notes = &self.session.agent_notes;
            self.note_pin = agent_notes::NotePin::opened(
                notes.current(Some(&id)).map(|note| note.id),
                latest_note.max(notes.newest(&id)),
            );
            self.note_visit = None;
        }
        self.open_subject = self
            .session
            .threads
            .iter()
            .find(|row| row.id == id)
            .map(|row| row.subject.clone())
            .unwrap_or_default();
        if self
            .opening_reader
            .as_ref()
            .is_some_and(|opening| opening.id != id)
        {
            self.opening_reader = None;
        }
        self.open_thread = Some(id);
    }

    fn start_opening_reader(&mut self, cx: &mut Context<Self>) {
        if self.active_opening_reader().is_some()
            && let Some(opening) = &mut self.opening_reader
        {
            // The reader may have closed before the original reply arrived.
            opening.first_frame = true;
            return;
        }
        if self.open_thread == self.session.cursor_id || !self.session.can_open_selection() {
            return;
        }
        let Some(row) = self.session.cursor_thread() else {
            return;
        };
        let id = row.id.clone();
        let subject = row.subject.clone();
        let query = self
            .session
            .search
            .as_ref()
            .map(|search| search.query.clone());
        self.retain_picker_reader();
        let previous = std::mem::take(&mut self.session.messages);
        self.clear_open_message();
        if !previous.is_empty() {
            cx.background_executor()
                .spawn(async move { drop(previous) })
                .detach();
        }
        self.motion
            .show_thread(&mut self.session, Vec::new(), motion::QUICK);
        self.motion.conv_glide = None;
        let notice_delay = Duration::from_millis(100);
        let notice_after = Instant::now() + notice_delay;
        self.opening_reader = Some(OpeningReader {
            id,
            subject,
            query,
            title: self
                .motion
                .motion
                .start(motion::QUICK, self.motion.clock.now()),
            first_frame: true,
            notice_after,
            notice: None,
            reply: None,
        });
        let timer = cx.background_executor().timer(notice_delay);
        cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |inbox, cx| {
                if inbox.open_thread.is_none()
                    && inbox
                        .active_opening_reader()
                        .is_some_and(|open| open.notice_after == notice_after)
                {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn active_opening_reader(&self) -> Option<&OpeningReader> {
        let opening = self.opening_reader.as_ref()?;
        let query = self
            .session
            .search
            .as_ref()
            .map(|search| search.query.as_str());
        // Marking a search hit read refreshes the same query. The title
        // belongs to the selected hit even while that refresh is pending.
        (self.session.cursor_id.as_deref() == Some(opening.id.as_str())
            && opening.query.as_deref() == query
            && !self.session.search_editing())
        .then_some(opening)
    }

    /// Give the selected row a frame before any ready reply lays out its body.
    fn release_opening_reader_reply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(opening) = &mut self.opening_reader else {
            return;
        };
        opening.first_frame = false;
        let Some(reply) = opening.reply.take() else {
            return;
        };
        let this = cx.entity().downgrade();
        let id = opening.id.clone();
        window.on_next_frame(move |_, cx| {
            let _ = this.update(cx, |inbox, cx| {
                inbox.receive_conversation(id, reply.generation, reply.opened_at, reply.result, cx);
            });
        });
        window.request_animation_frame();
    }

    /// The open thread's title, or the selected row's title while it loads.
    fn shown_subject(&self) -> String {
        let Some(open) = &self.open_thread else {
            return self
                .active_opening_reader()
                .map_or_else(String::new, |opening| opening.subject.clone());
        };
        self.session
            .threads
            .iter()
            .find(|row| &row.id == open)
            .map_or_else(|| self.open_subject.clone(), |row| row.subject.clone())
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.recipient_click = None;
        let started = Instant::now();
        self.web_mail.key_started(started);
        let key = key_from(&event.keystroke);
        self.warm_idle_since = started;
        self.warm_selected = f32::from(window.viewport_size().width) < present::NARROW_WIDTH
            && self.session.pane == Pane::List
            && self.session.overlay == Overlay::None
            && self.session.chord.is_empty()
            && matches!(key, Some(KeyId::Char('j' | 'k') | KeyId::Down | KeyId::Up));
        if self.warm_selected || self.warm_bottom_pending || self.warm.is_some() {
            self.schedule_warm_frames(cx);
        }
        if key == Some(KeyId::Enter) && self.swallow_switch_enter(event.is_held, started) {
            cx.stop_propagation();
            return;
        }
        if self.reveal == Reveal::Preview {
            self.reader_took_over(false);
            cx.notify();
        }
        // Keys held for a visual start go first, even into a field one of
        // them opened.
        if self.queue_visual_key(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        if self.session.search_editing() && self.search_edit_key(event, started, cx) {
            if let Some(trace) = cx.try_global::<UiTrace>() {
                trace.key(started, "Edit search");
            }
            cx.stop_propagation();
            // Prepare the edited field as soon as input dispatch has
            // released the inbox entity. GPUI presents the prepared scene
            // on its normal frame callback.
            window.defer(cx, |window, cx| window.draw(cx).clear());
            return;
        }
        if self.agent_panel_key(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        if self.reader_selection_key(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        let stroke = &event.keystroke;
        if self.session.overlay == Overlay::None
            && self.session.sync == SyncKind::StoreError
            && self.settings_view.broken_legacy_path().is_some()
            && self.session.chord.is_empty()
            && !stroke.modifiers.control
            && !stroke.modifiers.alt
            && !stroke.modifiers.platform
        {
            let activate = match stroke.key.as_str() {
                "tab" => {
                    self.legacy_account_focus = Some(
                        self.legacy_account_focus
                            .map_or(usize::from(stroke.modifiers.shift), |index| 1 - index),
                    );
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "a" => Some(0),
                "e" => Some(1),
                "enter" | "space" => self.legacy_account_focus,
                _ => None,
            };
            if let Some(index) = activate {
                if !event.is_held {
                    self.settings_request(settings::LEGACY_ACCOUNT_REQUESTS[index], false, cx);
                }
                cx.stop_propagation();
                return;
            }
        }
        if self.legacy_account_focus.take().is_some() {
            cx.notify();
        }
        let mut pan_action = None;
        if self.session.pane == Pane::Conversation
            && self.session.overlay == Overlay::None
            && self.session.chord.is_empty()
            && let Some(key) = key
        {
            if key == KeyId::Escape && self.web_mail.pan_focused() {
                self.web_mail.pan_focus = None;
                self.web_mail.settle_pans();
                window.focus(&self.focus);
                cx.notify();
                cx.stop_propagation();
                return;
            }
            if key == self.session.keymap.leader {
                self.web_mail.pan_focus = None;
            } else {
                pan_action = self.web_mail.pan_key(key);
            }
        }
        if self.session.pane == Pane::Conversation
            && self.session.overlay == Overlay::None
            && self.session.chord.is_empty()
            && !stroke.modifiers.control
            && !stroke.modifiers.alt
            && !stroke.modifiers.platform
        {
            match stroke.key.as_str() {
                "tab" => {
                    self.web_mail.settle_pans();
                    self.focus_message_links(stroke.modifiers.shift, window, cx);
                    cx.stop_propagation();
                    return;
                }
                "escape" if !self.focus.is_focused(window) => {
                    self.reader_links.pending = None;
                    self.reader_links.clear_hover();
                    window.focus(&self.focus);
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }
        let Some(mut key) = key else {
            return;
        };
        if key == KeyId::Escape && !event.is_held {
            self.dismiss_visible_server_move(cx);
        }
        if self.session.pane == Pane::Conversation
            && self.session.overlay == Overlay::None
            && self.session.chord.is_empty()
        {
            key = self.web_mail.pan_scroll_key(key);
        }
        self.reader_links.pending = None;
        self.pending_visual = None;
        self.reader_selection.cancel_visual_request();
        self.reader_links.clear_hover();
        // A held key that started before a prompt appeared cannot confirm it.
        if key == KeyId::Char('y') && event.is_held {
            return;
        }
        let trace = cx.try_global::<UiTrace>().cloned();
        if let Some(log) = &self.frames {
            log.borrow_mut().key(started, event.keystroke.unparse());
        }
        // Input never waits on an animation.
        self.account_arrival = None;
        self.account_reader_arrival = None;
        self.settle_motion();
        self.regroup_motion = None;
        self.regroup_selection = None;
        if self.session.overlay == Overlay::None && self.session.chord.is_empty() {
            self.remember_focused_link(window, cx);
        }
        window.focus(&self.focus);
        if self.session.overlay == Overlay::Help {
            let now = self.motion.clock.now();
            self.help_scroll.prepare(now, || {
                help::Layout::for_window(&self.theme, &self.session, window)
            });
            if self.help_scroll.on_key(key, &self.motion.motion, now) {
                self.motion.end_key();
                self.account_arrival = None;
                cx.notify();
                cx.stop_propagation();
                return;
            }
        }
        self.session.message_cursor = self.message_cursor_for_key(key);
        // A command can re-target the message on screen before it runs.
        let before = self.before_step();
        let page = self.page_rows();
        // `U` and `s` say what they did only when the row is not on screen.
        let width = f32::from(window.viewport_size().width);
        let (show_list, _) = present::visible_panes(
            width,
            self.session.pane,
            self.session.full_width,
            self.session.agent_pair,
        );
        self.session.rows_in_view = if show_list {
            self.whole_rows_in_view()
        } else {
            None
        };
        let previous_notice = self.session.toast_generation();
        // When the note has scrolled away, the ordinary mail shortcuts
        // belong to the message the reader can see.
        let note_visible = self.note_in_view();
        self.refresh_settings_availability();
        let step = if let Some(action) = pan_action {
            self.session.count.clear();
            Step {
                action: Some(action),
                ..Step::default()
            }
        } else {
            self.session.on_key_in_view(key, page, note_visible)
        };
        self.session
            .dismiss_key_notice(previous_notice, step.undo || self.undo_in_progress());
        if step.action == Some(Action::CopySelection)
            || matches!(step.reply, Some(ReplyKind::Reply | ReplyKind::ReplyAll))
        {
            self.reader_selection.refresh_block(window);
        }
        if let Some(trace) = trace {
            trace.key(started, step.action.map_or("Inbox input", Action::label));
        }
        self.apply_step_with_input(step, before, key == KeyId::Enter, Some(window), cx);
        cx.stop_propagation();
    }

    fn dismiss_visible_server_move(&mut self, cx: &mut Context<Self>) {
        if self.session.overlay != Overlay::None
            || !self.session.chord.is_empty()
            || !self.session.count.is_empty()
            || self.session.status_notice().is_some()
            || self.session.worker_outage().is_some()
        {
            return;
        }
        let Some(id) = self.visible_server_move.take() else {
            return;
        };
        let account = self.account_id.clone();
        let reply = self
            .store
            .call(move |store| store.dismiss_unconfirmed_server_move(&account, id));
        cx.spawn(async move |this, cx| {
            finish_mailbox_change(reply, |result| {
                let _ = this.update(cx, |inbox, cx| {
                    if result.is_ok() {
                        inbox.dismissed_server_moves.insert(id);
                        inbox
                            .server_move_notices
                            .retain(|(notice_id, _)| *notice_id != id);
                    } else {
                        inbox
                            .session
                            .show_toast("Couldn't dismiss the server notice", true);
                    }
                    cx.notify();
                });
            })
            .await;
        })
        .detach();
    }

    fn swallow_switch_enter(&self, held: bool, now: Instant) -> bool {
        held || self
            .switch_enter_guard
            .as_ref()
            .is_some_and(|guard| guard.armed(now))
    }

    fn advance_switch_enter_guard(&mut self, now: Instant) -> bool {
        let armed = self
            .switch_enter_guard
            .as_mut()
            .is_some_and(|guard| guard.frame(now));
        if !armed {
            self.switch_enter_guard = None;
        }
        armed
    }

    /// Where the reader was before a key or action: [`Inbox::apply_step`]
    /// compares it with where they are after.
    fn before_step(&self) -> StepBefore {
        StepBefore {
            message: self.session.message_cursor,
            thread: self.session.cursor_id.clone(),
            folder: self.session.folder.clone(),
            label: self.session.label_scope.clone(),
            pane: self.session.pane,
            searching: self.session.search.is_some(),
            search_editing: self
                .session
                .search
                .as_ref()
                .is_some_and(|search| search.editing),
            search_generation: self.session.search_generation,
            overlay: self.session.overlay.clone(),
            settings_page: (self.session.overlay == Overlay::Settings)
                .then_some(self.session.settings_nav.page),
        }
    }

    fn apply_step(&mut self, step: Step, before: StepBefore, cx: &mut Context<Self>) {
        self.apply_step_with_input(step, before, false, None, cx);
    }

    fn toggle_frame_times(&mut self, cx: &mut Context<Self>) {
        let now = self.motion.clock.now();
        self.frame_readout.toggle(self.motion.motion, now);
        cx.notify();
    }

    fn apply_step_with_input(
        &mut self,
        mut step: Step,
        before: StepBefore,
        confirmed_with_enter: bool,
        window: Option<&Window>,
        cx: &mut Context<Self>,
    ) {
        let agent = std::mem::take(&mut step.agent);
        if !agent.is_empty() {
            self.apply_agent_effects(agent, cx);
        }
        let StepBefore {
            message: message_before,
            thread: thread_before,
            folder: folder_before,
            label: label_before,
            pane: pane_before,
            searching,
            search_editing,
            search_generation,
            overlay,
            settings_page,
        } = before;
        if let Some(action) = step.single_account_action
            && let Some(window) = cx.try_global::<InboxWindow>().copied()
        {
            cx.defer(move |cx| {
                let _ = window.0.update(cx, |_, window, cx| {
                    accounts::perform_in_account(action, window, cx);
                });
            });
            return;
        }
        if self.session.all_inboxes
            && self.session.overlay == Overlay::Folders
            && self.session.folder_intent == FolderIntent::Move
            && overlay != Overlay::Folders
        {
            self.prepare_all_move(cx);
        }
        if let Some(id) = step.switch_account.clone()
            && let Some(window) = cx.try_global::<InboxWindow>().copied()
        {
            cx.defer(move |cx| {
                let _ = window.0.update(cx, |_, window, cx| {
                    accounts::switch(&id, confirmed_with_enter, window, cx)
                });
            });
        }
        if pane_before != Pane::Conversation && self.session.pane == Pane::Conversation {
            self.reader_entered_conversation();
            self.start_opening_reader(cx);
        }
        if self.session.pane != Pane::Conversation {
            self.web_mail.pan_focus = None;
        }
        if step.action == Some(Action::FocusLinks)
            && self.session.pane == Pane::Conversation
            && self.session.overlay == Overlay::None
        {
            self.queue_link_focus(false);
        }
        // Focus on a message's files takes the keys from visual mode at
        // once; the selection stays.
        if self.session.focused_attachment().is_some() && self.reader_selection.visual().is_some() {
            self.reader_selection.leave_visual();
            self.session.visual = false;
        }
        let visual_start = match step.action {
            Some(Action::ReaderVisual) => Some(crate::render::VisualStart::Char),
            Some(Action::ReaderVisualLine) => Some(crate::render::VisualStart::Line),
            Some(Action::ReaderVisualBlock) => Some(crate::render::VisualStart::Block),
            Some(Action::ReselectText) => Some(crate::render::VisualStart::Reselect),
            _ => None,
        };
        if let Some(start) = visual_start
            && self.session.pane == Pane::Conversation
            && self.session.overlay == Overlay::None
        {
            self.start_reader_visual(start, cx);
        }
        match step.action {
            Some(Action::CopySelection) => {
                if !self.copy_reader_selection(cx) {
                    self.nothing_selected(cx);
                }
            }
            Some(Action::CopySenderAddress) => self.copy_sender_address(cx),
            Some(Action::CopyRecipients) => self.copy_recipients(cx),
            Some(Action::CopySubject) => self.copy_subject(cx),
            Some(Action::CopyLink) => self.copy_reader_link(window, cx),
            Some(Action::CopyAddressPicker) => {
                // Right after a row move, the reader still holds the last
                // conversation's people.
                if self.open_thread.is_some() && self.open_thread == self.session.cursor_id {
                    self.session.open_address_picker();
                } else {
                    self.nothing_to_copy("No conversation open", cx);
                }
            }
            _ => {}
        }
        if self.session.chord.is_empty() && self.session.overlay != Overlay::Palette {
            self.reader_links.command_target = None;
        }
        if step.toggle_frame_times {
            self.toggle_frame_times(cx);
        }
        if let Some(action @ (Action::PanWebLeft | Action::PanWebRight)) = step.action {
            self.pan_web(
                if action == Action::PanWebLeft {
                    -1.
                } else {
                    1.
                },
                cx,
            );
        }
        if let Some(
            action @ (Action::ToggleWebView
            | Action::AllowMessageImages
            | Action::AllowSenderImages
            | Action::BlockSenderImages),
        ) = step.action
        {
            self.html_reading_key_action(action, cx);
        }
        if overlay != Overlay::Help && self.session.overlay == Overlay::Help {
            self.help_scroll = help::HelpScroll::default();
        }
        if (overlay == Overlay::Snooze) != (self.session.overlay == Overlay::Snooze) {
            self.snooze_clock =
                (self.session.overlay == Overlay::Snooze).then(|| Self::watch_snooze_clock(cx));
        }
        if step.search_merge_targets {
            self.search_merge_targets(cx);
        }
        if let Some(edit) = step.threading.clone() {
            self.edit_threading(edit, cx);
        }
        if let Some(request) = step.agents.clone() {
            self.request_agent_access(request, cx);
        }
        if let Some(request) = step.activity.clone() {
            self.request_agent_activity(request, cx);
        }
        if self.session.search.is_some()
            || self.session.folder != folder_before
            || self.session.label_scope != label_before
        {
            self.motion.finish_empty_list_entry();
        }
        let search_changed = self.after_search_step(&step, searching, search_generation, cx);
        if let Some((address, notice)) = step
            .copy_address
            .as_deref()
            .and_then(crate::present::address_copy)
        {
            self.copy_text(address, notice, cx);
        }
        if search_editing
            && self
                .session
                .search
                .as_ref()
                .is_some_and(|search| !search.editing)
        {
            self.fade_search_image_keys();
        }
        if self.open_thread.is_some() && self.open_thread == self.session.cursor_id {
            if step.reveal_attachment {
                self.reveal_selected_attachment();
            }
            if let Some(request) = step.attachment {
                self.start_attachment_action(request, false, cx);
            }
            if let Some(target) = step.confirmed_attachment {
                self.start_attachment_action(AttachmentRequest::Open(target), true, cx);
            }
        } else if step.reveal_attachment || step.attachment.is_some() {
            self.session.leave_attachments();
            self.session
                .show_toast("The conversation is still loading", false);
        }
        if let Some(note) = step.note {
            self.choose_agent_note(note, cx);
        }
        if step.note_scroll != 0 {
            self.note_view.scroll(step.note_scroll);
        }
        if step.toggle_agent_note {
            self.toggle_pinned_note();
        }
        if step.retry_attachment {
            if let Some(request) = self.attachment_to_retry() {
                self.start_attachment_action(request, false, cx);
            } else {
                self.session
                    .show_toast("No attachment action to retry", false);
            }
        }
        if let Some(edit) = step.move_edit {
            self.apply_move(edit, cx);
        }
        if let Some(edit) = step.labels {
            self.apply_labels(edit, cx);
        }
        if step.read_label_targets {
            self.read_label_targets(cx);
        }
        if step.expire_notice {
            self.expire_action_notice(cx);
        }
        if let Some(edit) = step.triage {
            self.apply_triage(edit, cx);
        }
        if step.undo {
            self.apply_undo(cx);
        }
        if let Some(edit) = step.flags.clone() {
            self.apply_flags(edit, cx);
        }
        if let Some((ids, star)) = step.off_page_flags {
            self.toggle_off_page_flags(ids, star, cx);
        }
        if let Some(read) = step.read_after {
            self.read_after(read, cx);
        }
        if step.archive {
            let ids = self.session.action_targets();
            self.remove_threads(ids, Removal::Archive, cx);
        }
        if step.delete {
            let ids = self.session.action_targets();
            self.remove_threads(ids, Removal::Delete, cx);
        }
        if !step.discard.is_empty() {
            self.discard_drafts(step.discard, cx);
        }
        if step.spam {
            let ids = self.session.action_targets();
            self.remove_threads(ids, Removal::Spam, cx);
        }
        if step.purge
            && let Some((ids, server_expunge)) = self.session.take_purge()
        {
            self.remove_threads(ids, Removal::Purge { server_expunge }, cx);
        }
        if step.dismiss_write_back {
            self.dismiss_write_back_notices(cx);
        }
        if let Some(file) = step.open_diagnostic {
            self.open_diagnostic(file, cx);
        }
        if step.reopen_review {
            let reopened = cx
                .try_global::<crate::draft_host::AgentDrafts>()
                .is_some_and(|drafts| drafts.0.reopen_last());
            if !reopened {
                self.session.show_toast("No agent review to reopen", false);
            }
        }
        if step.compose {
            if self.bind_all_reader(cx) {
                self.open_draft(None, None, cx);
            } else {
                self.session.show_toast("The mailbox is unavailable", true);
            }
        }
        if step.open_draft
            && let Some(row) = self.session.cursor_thread()
        {
            let id = row.draft.clone();
            let server = row
                .server_draft
                .clone()
                .map(|source| (ThreadId(row.id.clone()), source));
            if id.is_some() || server.is_some() {
                self.open_draft(id, server, cx);
            } else {
                self.session
                    .show_toast(fell_core::Error::DraftNoLongerInFolder.to_string(), true);
            }
        }
        if let Some(kind) = step.reply {
            self.start_reply(kind, None, cx);
        }
        if step.sync_now {
            self.reader_bodies.failed.clear();
            self.reader_bodies.completed.clear();
            self.reader_bodies.fast_completed.clear();
            match &self.sync {
                Some(handle) => {
                    handle.sync_now();
                    self.session.show_sync_requested();
                }
                None => self
                    .session
                    .show_toast("No account is set up · run fell account setup", true),
            }
        }
        if let Some(mode) = step.notification_mode {
            self.settings_request(
                crate::model::settings::Request::Save(crate::settings::Edit::Notifications(mode)),
                false,
                cx,
            );
        }
        if let Some(request) = step.settings {
            self.settings_request(request, confirmed_with_enter, cx);
        }
        if self.session.overlay == Overlay::Settings {
            use crate::model::settings::Page;
            self.validate_settings_step(cx);
            let page = self.session.settings_nav.page;
            if settings_page != Some(page) {
                self.settings_view.reset_scroll();
                self.refresh_settings_identities(cx);
            }
            if matches!(page, Page::Section(_) | Page::IdentityImport) {
                self.settings_view
                    .scroll_to(self.session.settings_nav.selected);
            }
            self.update_settings_notice(false, cx);
        }
        // Reads go to the store thread. The list moves on this frame; the
        // conversation follows when its read lands.
        if step.reload_threads
            && (self.session.folder != folder_before || self.session.label_scope != label_before)
        {
            self.request_threads(
                ReadIntent {
                    switch: true,
                    ..ReadIntent::default()
                },
                cx,
            );
        } else if step.reload_threads {
            self.request_threads(ReadIntent::default(), cx);
        } else if step.reload_messages {
            self.request_messages(true, cx);
        } else if (searching && self.session.search.is_none())
            || (self.first_preview != FirstPreview::Off
                && pane_before == Pane::List
                && self.session.pane == Pane::Conversation)
        {
            self.request_messages(false, cx);
        }
        if self.session.search.is_none()
            && let Some(intent) = self.search_view.take_folder_read()
            && self.session.folder == folder_before
            && self.session.label_scope == label_before
        {
            self.request_threads(intent, cx);
        }
        // A move past the loaded rows, or near their end, asks for more.
        self.issue_fetch(cx);
        if step.arm_which {
            self.arm_which(cx);
        }
        let thread_moved = self.session.cursor_id != thread_before;
        if thread_moved && !search_changed {
            // Rows the selection moved by, when both rows are on the list.
            let moved = thread_before
                .as_ref()
                .and_then(|id| self.session.threads.iter().position(|row| &row.id == id))
                .zip(self.session.selected_index())
                .map(|(from, to)| to as i64 - from as i64);
            match moved {
                Some(rows) => self.glide_list_to_cursor(Some(rows)),
                None => self.scroll_list_to_cursor(),
            }
        }
        if step.message_disclosure_changed {
            self.reader_took_over(true);
        }
        if step.scroll_pages != 0 || step.scroll_lines != 0 {
            self.reader_took_over(false);
            self.nudge_conversation(step.scroll_pages, step.scroll_lines);
        } else if step.reveal_search_hit {
            self.scroll_conversation();
        } else if !step.reveal_attachment
            && !self.session.messages.is_empty()
            && (step.jump_to_message || self.session.message_cursor != message_before)
        {
            if self.session.cursor_id == thread_before {
                self.reader_took_over(true);
                self.glide_conversation_to_cursor();
            } else {
                self.scroll_conversation();
            }
        }
        if self.session.overlay == Overlay::Palette {
            self.palette_scroll
                .scroll_to_item(self.session.palette_index);
        }
        if self.session.overlay == Overlay::Folders {
            self.folder_scroll.scroll_to_item(self.session.folder_index);
        }
        if self.session.overlay == Overlay::Agents {
            self.agents_scroll
                .scroll_to_item(self.session.agents.selected);
        }
        if self.session.overlay == Overlay::AgentActivity {
            self.activity_scroll
                .scroll_to_item(self.session.activity.selected);
        }
        self.motion.end_key();
        cx.notify();
    }

    /// The wheel can move the viewport without moving the message cursor.
    /// Keys that act on the visible message resolve their target here.
    fn message_cursor_for_key(&self, key: KeyId) -> usize {
        let cursor = self.session.message_cursor;
        if self.session.messages.is_empty()
            || key == self.session.keymap.leader
            || !self.search_conversation_live()
            || self.session.focused_attachment().is_some()
            || !should_follow_visible(
                &self.session.overlay,
                self.session.chord.is_empty(),
                self.session.pane,
                key,
            )
        {
            return cursor;
        }
        let scrolled = self.reveal == (Reveal::Reading { selected: false });
        // A key settles an in-flight scroll before it acts. The menu
        // predicts that same destination while the reader is still moving.
        let offset = self
            .motion
            .conv_glide
            .map_or_else(|| self.conv_scroll.offset().y, |glide| px(glide.to));
        if !scrolled
            && ScrollAnchor::capture_message_at(
                &self.conv_scroll,
                cursor,
                usize::from(self.conv_note_slot),
                offset,
            )
            .is_some()
        {
            return cursor;
        }
        ScrollAnchor::capture_at(&self.conv_scroll, usize::from(self.conv_note_slot), offset)
            .filter(|anchor| anchor.index < self.session.messages.len())
            .map_or(cursor, |anchor| anchor.index)
    }

    /// The conversation viewport is scrolled to its end (or does not scroll).
    fn conversation_at_bottom(&self) -> bool {
        let max = f32::from(self.conv_scroll.max_offset().height);
        let offset = f32::from(self.conv_scroll.offset().y);
        present::conversation_fits(max) || offset <= -max + 24.0
    }

    fn focus_message(&mut self, index: usize) {
        if self.web_mail.pan_focus.as_deref()
            != self
                .session
                .messages
                .get(index)
                .map(|message| message.id.as_str())
        {
            self.web_mail.pan_focus = None;
        }
        self.reader_took_over(true);
        self.session.leave_attachments();
        if self.session.pane != Pane::Conversation {
            self.reader_entered_conversation();
        }
        self.session.pane = Pane::Conversation;
        self.session.message_cursor = index;
    }

    fn search_conversation_live(&self) -> bool {
        !self.session.search_editing() && self.search_preview_current()
    }

    fn recipient_press(&mut self, event: &MouseDownEvent, window: &Window, cx: &mut Context<Self>) {
        let Some(mut click) = self.recipient_click.take() else {
            return;
        };
        if click.awaiting_release
            || event.button != MouseButton::Left
            || event.modifiers.shift
            || event.click_count != click.down.click_count + 1
            || self.session.overlay != Overlay::None
            || self.session.pane != Pane::Conversation
            || !self.search_conversation_live()
        {
            return;
        }
        // The first click can move the row before the next press arrives.
        // Keep this press out of the controls and body text that moved under it.
        // Over recipient text, normal selection still handles a drag.
        if !self
            .reader_selection
            .on_recipient(&click.message, event.position, window)
        {
            cx.stop_propagation();
        }
        click.down = event.clone();
        click.awaiting_release = true;
        self.recipient_click = Some(click);
    }

    fn recipient_release(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if self
            .recipient_click
            .as_ref()
            .is_none_or(|click| !click.awaiting_release)
        {
            return;
        }
        let Some(mut click) = self.recipient_click.take() else {
            return;
        };
        if click.moved(event.position)
            || selection_consumed_click()
            || self.session.overlay != Overlay::None
            || self.session.pane != Pane::Conversation
            || !self.search_conversation_live()
        {
            return;
        }
        if let Some(index) = self.session.messages.iter().position(|message| {
            message.id == click.message && message.expanded && message.recipients.is_some()
        }) {
            self.session.toggle_recipients(index);
            click.awaiting_release = false;
            self.recipient_click = Some(click);
            cx.notify();
        }
    }

    fn note_in_view(&self) -> bool {
        self.session
            .note()
            .is_some_and(|note| self.note_view.visible(note.id))
    }

    fn search_preview_current(&self) -> bool {
        self.session.search.as_ref().is_none_or(|search| {
            self.open_thread == self.session.cursor_id
                && search.matches_thread(self.session.cursor_id.as_deref())
        })
    }

    fn reader_took_over(&mut self, selected: bool) {
        self.web_mail.interrupt_continuation();
        self.reveal = Reveal::Reading { selected };
        self.note_visit = None;
        self.note_pin.release_reader();
        self.instant_conversation_scroll = false;
        self.release_landing();
    }

    fn message_selected(&self) -> bool {
        self.reveal != (Reveal::Reading { selected: false })
    }

    fn renderer_tail_y(&self) -> Option<gpui::Pixels> {
        let (id, y) = self.renderer_tail.as_ref()?;
        (&self.session.messages.last()?.id == id).then_some(*y)
    }

    fn invalidate_conversation_layout(&mut self) {
        self.native_scroll_adjustment.set(None);
        self.body_refresh = BodyRefresh::default();
        self.note_visit = None;
        self.instant_conversation_scroll = false;
        self.sent_arrival_anchor = None;
        self.regroup_motion = None;
        self.preview_padding = false;
        self.preview_laid_out = false;
        self.renderer_tail = None;
        if self.reveal == Reveal::Preview {
            self.reveal = Reveal::Waiting;
        }
        self.release_landing();
        self.conv_layout_current = false;
        self.reveal.cancel_pending();
    }

    fn apply_body_refresh(&mut self, now: Instant) -> Option<ScrollAnchor> {
        // Let a keyboard glide finish in the geometry it was calculated from.
        if self.motion.conv_glide.is_some() {
            return None;
        }
        if self.body_refresh.is_empty() && !self.motion.has_body_growth() {
            return None;
        }
        let refresh = std::mem::take(&mut self.body_refresh);
        if !refresh.is_empty() {
            self.conversation_revision = self.conversation_revision.wrapping_add(1);
        }
        if !refresh.rich.is_empty() && self.body_landing.is_none() {
            self.reveal.body_changed(false);
        }
        if self.reveal.pending() {
            self.release_landing();
        }
        let anchor = if self.conv_layout_current && self.reveal != Reveal::Preview {
            self.reveal.body_anchor(
                &self.conv_scroll,
                self.session.message_cursor,
                usize::from(self.conv_note_slot),
            )
        } else {
            None
        };
        if refresh.is_empty() {
            return anchor;
        }
        let selected = self.session.message_cursor;
        let rich_arrived = self
            .session
            .messages
            .get(selected)
            .is_some_and(|message| refresh.rich.contains_key(&message.id));
        let layout_current = self.conv_layout_current;
        let scroll = &self.conv_scroll;
        let padded_last = (self.preview_padding || self.renderer_tail_y().is_some())
            .then(|| self.session.messages.len().saturating_sub(1));
        let height = |index| {
            if !layout_current {
                return None;
            }
            let height = if padded_last == Some(index) {
                self.tail_card_height.get()
            } else {
                scroll
                    .bounds_for_item(index + usize::from(self.conv_note_slot))?
                    .size
                    .height
            };
            (height > px(0.)).then(|| f32::from(height))
        };
        let generation = refresh.messages.as_ref().map(|(_, generation)| *generation);
        let downloading = self.pending_bodies.downloading(&self.session.sync);
        refresh.apply(
            &mut self.session,
            &mut self.motion,
            now,
            height,
            downloading,
            &mut self.reader_bodies,
        );
        if let Some(generation) = generation {
            self.finish_body_refresh_at(generation, true, now);
        }
        if self.reveal.pending()
            && self.motion.body_growth_running(now)
            && layout_current
            && let Some(placeholder) = ScrollAnchor::capture_message(
                &self.conv_scroll,
                selected,
                usize::from(self.conv_note_slot),
            )
            && let Some(slide) = self.motion.motion.start(motion::PANE, now)
        {
            self.body_landing = Some((self.conv_scroll.bounds().top() + placeholder.y, slide));
            self.reveal.cancel_pending();
        }
        if rich_arrived && self.session.reveal_matching_quote(selected) {
            self.land_on_reader();
        }
        anchor
    }

    fn finish_body_refresh(&mut self, generation: u64, crossfade: bool) {
        let now = self.motion.clock.now();
        self.finish_body_refresh_at(generation, crossfade, now);
    }

    fn finish_body_refresh_at(&mut self, generation: u64, crossfade: bool, now: Instant) {
        let animate = crossfade && self.has_missing_bodies();
        self.pending_bodies
            .applied(generation, animate, self.motion.motion, now);
    }

    fn settle_pending_bodies(&mut self) {
        let animate = self.has_missing_bodies();
        self.pending_bodies
            .settle(animate, self.motion.motion, self.motion.clock.now());
    }

    fn has_missing_bodies(&self) -> bool {
        !matches!(self.session.sync, SyncKind::Syncing { .. })
            && present::awaiting_bodies(&self.session.messages)
    }

    /// Once the new bodies are laid out, glide to the reader's message
    /// if it is clipped. The first-run preview follows its growing cards
    /// directly through its per-frame landing.
    fn reveal_reader(&mut self, window: &mut Window) {
        match self.reveal {
            Reveal::Waiting
            | Reveal::Preview
            | Reveal::Following(RevealPhase::Idle)
            | Reveal::Reading { .. } => {}
            Reveal::Following(RevealPhase::Laying) => {
                self.reveal = Reveal::Following(RevealPhase::Ready);
                window.request_animation_frame();
            }
            Reveal::Following(RevealPhase::Ready) => {
                self.reveal = Reveal::Following(RevealPhase::Idle);
                let Some(item) = self.conv_scroll.bounds_for_item(
                    self.session.message_cursor + usize::from(self.conv_note_slot),
                ) else {
                    return;
                };
                let view = self.conv_scroll.bounds();
                let offset = f32::from(self.conv_scroll.offset().y);
                let max = f32::from(self.conv_scroll.max_offset().height);
                if let Some(to) = present::offset_to_show_message(
                    (item.top().into(), item.bottom().into()),
                    (view.top().into(), view.bottom().into()),
                    offset,
                    max,
                ) {
                    self.glide_conversation(offset, to);
                    window.request_animation_frame();
                }
            }
        }
    }

    /// Bring the reader's message to the top of the viewport. Scrolling
    /// only far enough to show it would pin a tall message by its end and
    /// hide its header.
    fn scroll_conversation(&mut self) {
        self.conv_layout_current = false;
        if !self.session.messages.is_empty() {
            self.motion.conv_glide = None;
            self.land_on_reader();
        }
    }

    /// Hold the reader's message using each frame's own layout bounds.
    fn land_on_reader(&mut self) {
        self.body_landing = None;
        self.landing.hold(
            self.session
                .messages
                .get(self.session.message_cursor)
                .map(|message| message.id.as_str()),
        );
    }

    fn land_on_first_preview(&mut self) {
        self.preview_padding = !self.session.messages.is_empty();
        if self.preview_padding {
            self.reveal = Reveal::Preview;
            self.session.message_cursor = self.session.messages.len() - 1;
            self.land_on_reader();
        }
    }

    /// A narrow inbox can receive its first preview while the reader is
    /// hidden. Opening that pane still gets its initial landing after the
    /// key takes over, including the frame that learns its viewport height.
    fn first_preview_layout(&mut self, visible: bool) -> Option<ScrollAnchor> {
        if !visible || !self.preview_padding || self.preview_laid_out {
            return None;
        }
        self.preview_laid_out = self.conv_scroll.bounds().size.height > px(0.);
        Some(ScrollAnchor::landing(&self.session, self.reveal))
    }

    /// Hold this message until the reader scrolls or moves to another one.
    fn hold_landing(&mut self) -> Option<ScrollAnchor> {
        let index = self.session.message_cursor;
        let current = self
            .session
            .messages
            .get(index)
            .map(|message| message.id.as_str());
        self.landing.anchor(
            current,
            ScrollAnchor::landing(&self.session, self.reveal),
            self.motion.conv_glide.is_some(),
        )
    }

    /// The reader took over: stop holding their message in place.
    fn release_landing(&mut self) {
        self.body_landing = None;
        self.landing.hold(None);
    }

    fn growing_body_landing(&mut self, now: Instant) -> Option<ScrollAnchor> {
        let (from, slide) = self.body_landing?;
        let moving = slide.running(now);
        if !moving {
            self.body_landing = None;
        }
        let mut anchor = ScrollAnchor::landing(&self.session, self.reveal);
        anchor.snap_headers = false;
        if moving {
            anchor.body_scroll = Some((from, motion::ease_out_quad(slide.linear(now))));
        }
        Some(anchor)
    }

    /// Message navigation aligns the selected header using laid-out bounds.
    fn glide_conversation_to_cursor(&mut self) {
        let index = self.session.message_cursor;
        self.land_on_reader();
        if self.motion.reading_sliding() {
            return;
        }
        let Some(item) = self
            .conv_layout_current
            .then(|| {
                self.conv_scroll
                    .bounds_for_item(index + usize::from(self.conv_note_slot))
            })
            .flatten()
        else {
            self.scroll_conversation();
            return;
        };
        let view = self.conv_scroll.bounds();
        let offset = f32::from(self.conv_scroll.offset().y);
        let max = f32::from(self.conv_scroll.max_offset().height);
        let target =
            present::offset_to_message_top(f32::from(item.top()), f32::from(view.top()), max);
        self.glide_conversation(offset, target);
    }

    /// Set the conversation's offset to `to`, gliding there from where it
    /// is drawn. `offset` is the offset the key saw.
    fn glide_conversation(&mut self, offset: f32, to: f32) {
        let reach = f32::from(self.conv_scroll.bounds().size.height) * motion::GLIDE_MAX_VIEWPORTS;
        self.glide_conversation_for(offset, to, motion::SLIDE, reach);
    }

    fn glide_conversation_for(&mut self, offset: f32, to: f32, duration: Duration, reach: f32) {
        self.apply_native_scroll_adjustment();
        let from = self.motion.glide_from_conversation(offset);
        let x = self.conv_scroll.offset().x;
        self.conv_scroll.set_offset(point(x, px(to)));
        let now = self.motion.clock.now();
        self.motion.conv_glide = Glide::start(&self.motion.motion, from, to, reach, duration, now)
            .map(|glide| glide.gentle_beyond(LONG_GLIDE_PX));
        if let Some(glide) = self.motion.conv_glide {
            self.conv_scroll.set_offset(point(x, px(glide.from)));
        } else {
            self.instant_conversation_scroll = from != to;
        }
    }

    fn nudge_conversation(&mut self, pages: i32, lines: i32) {
        let viewport = f32::from(self.conv_scroll.bounds().size.height);
        let viewport = if viewport < 1.0 { 640.0 } else { viewport };
        let delta = pages as f32 * viewport + lines as f32 * 24.0;
        let measured = self.conv_scroll.offset();
        let scrollport_top = f32::from(self.conv_scroll.bounds().top());
        let mut item_bounds = Vec::new();
        let mut index = usize::from(self.conv_note_slot);
        while let Some(bounds) = self.conv_scroll.bounds_for_item(index) {
            item_bounds.push((f32::from(bounds.top()), f32::from(bounds.bottom())));
            index += 1;
        }
        let max = f32::from(self.conv_scroll.max_offset().height);
        let measured_y = f32::from(measured.y);
        let mut next_y = (measured_y - delta).clamp(-max, 0.0);
        let top = present::message_after_page(&item_bounds, scrollport_top, measured_y, next_y)
            .filter(|index| *index < self.session.messages.len());
        if pages > 0
            && next_y < 0.
            && self.note_band == px(0.)
            && self.note_pin.matches(self.session.note())
            && let Some(index) = top
            && !self.session.messages[index].expanded
        {
            // Put the first page's destination header below the band.
            // A page into an open body keeps its offset.
            next_y = present::offset_to_message_top(item_bounds[index].0, scrollport_top, max);
        }
        self.session.message_cursor = present::cursor_after_nudge(
            self.session.message_cursor,
            top,
            next_y < measured_y,
            next_y != measured_y,
        );
        if self.session.focused_attachment().is_none() {
            self.session.leave_attachments();
        }
        self.glide_conversation(measured_y, next_y);
    }

    fn arm_which(&mut self, cx: &mut Context<Self>) {
        let generation = self.session.chord_gen;
        let delay = self.session.keymap.which_key_ms;
        if self.session.chord.is_empty() {
            self.session.which_visible = false;
            return;
        }
        if delay == 0 {
            self.session.which_visible = true;
            return;
        }
        self.session.which_visible = false;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(delay))
                .await;
            let _ = this.update(cx, |inbox, cx| {
                if inbox.session.chord_gen == generation && !inbox.session.chord.is_empty() {
                    inbox.session.which_visible = true;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn page_rows(&self) -> usize {
        let height = match self.session.pane {
            Pane::List => f32::from(self.list_scroll.0.borrow().base_handle.bounds().size.height),
            Pane::Conversation => f32::from(self.conv_scroll.bounds().size.height),
        };
        let height = if height < 1.0 { 640.0 } else { height };
        let row = match self.session.pane {
            Pane::List => self.rows.height,
            Pane::Conversation => 160.0,
        };
        ((height / row).floor() as usize).max(1)
    }

    /// Bring the selection into view at once: a row off screen goes to the
    /// top. Nothing selected (the row after an archived one is loading): stay.
    fn scroll_list_to_cursor(&mut self) {
        let row_px = self.rows.height;
        let Some(index) = self.session.selected_index() else {
            return;
        };
        let Some(view) = self.list_viewport() else {
            self.list_scroll.scroll_to_item(index, ScrollStrategy::Top);
            return;
        };
        let current = self
            .motion
            .list_glide
            .map_or_else(|| self.list_offset(), |glide| glide.to);
        let rows = self.session.threads.len();
        let target = present::list_scroll_target(current, index, None, rows, row_px, view);
        self.motion.list_glide = None;
        self.set_list_offset(target);
    }

    /// The selection moved by `moved` rows: glide the list so the
    /// selection shows, moving the view by as many rows when the selection
    /// would leave it (`Ctrl-d`, `G`), so it stays where the eye is. A
    /// glide still running is aimed again from where it is drawn.
    fn glide_list_to_cursor(&mut self, moved: Option<i64>) {
        let row_px = self.rows.height;
        let Some(index) = self.session.selected_index() else {
            return;
        };
        let Some(view) = self.list_viewport() else {
            self.list_scroll.scroll_to_item(index, ScrollStrategy::Top);
            return;
        };
        let drawn = self.list_offset();
        let offset = self.motion.list_glide.map_or(drawn, |glide| glide.to);
        let rows = self.session.threads.len();
        let target = present::list_scroll_target(offset, index, moved, rows, row_px, view);
        let (from, previous) = self.motion.glide_from_list(drawn);
        let now = self.motion.clock.now();
        let reach = view * motion::GLIDE_MAX_VIEWPORTS;
        self.motion.list_glide =
            Glide::start(&self.motion.motion, from, target, reach, motion::SLIDE, now).map(
                |glide| {
                    let glide = glide.gentle_beyond(LONG_GLIDE_PX);
                    previous.map_or(glide, |previous| glide.continue_landing(previous, reach))
                },
            );
        self.set_list_offset(self.motion.list_glide.map_or(target, |glide| glide.from));
    }

    /// [`Session::cancel_pending_keys`], and the read that drops a jump it
    /// cancelled.
    fn cancel_pending_keys(&mut self, cx: &mut Context<Self>) {
        self.session.cancel_pending_keys();
        self.issue_fetch(cx);
    }

    fn select_thread(&mut self, id: String, cx: &mut Context<Self>) {
        if self
            .session
            .search
            .as_ref()
            .is_some_and(|search| !search.results_current() || !search.hits.contains_key(&id))
        {
            return;
        }
        self.cancel_pending_keys(cx);
        self.session.leave_attachments();
        let changed = self.session.cursor_id.as_deref() != Some(id.as_str());
        if changed || self.session.pane != Pane::List {
            self.session.cancel_read_delay();
        }
        self.session.cursor_id = Some(id);
        self.session.pane = Pane::List;
        if let Some(search) = self.session.search.as_mut() {
            let was_editing = std::mem::replace(&mut search.editing, false);
            self.session.remember_search();
            if was_editing {
                self.fade_search_image_keys();
            }
        }
        if changed || self.first_preview != FirstPreview::Off {
            self.request_messages(true, cx);
        }
        self.scroll_list_to_cursor();
    }

    fn fade_search_image_keys(&mut self) {
        let now = self.motion.clock.now();
        self.search_view.image_key_fade = self.motion.motion.start(motion::FADE, now);
    }
}

impl Render for Inbox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.web_mail.device_scale = window.scale_factor();
        self.track_inbox_visibility(window);
        if !self.session.loading
            && let Some(start) = self.cid_repair.take()
        {
            let this = cx.entity().downgrade();
            window.on_next_frame(move |_, cx| {
                let _ = this.update(cx, |inbox, cx| inbox.repair_cached_cids(start, cx));
            });
        }
        self.bodies
            .release_unused_images(|image| cx.drop_image(image, Some(window)));
        let real = Instant::now();
        let guarding_switch = self.advance_switch_enter_guard(real);
        // Motion time: a frame the compositor held back moves what is
        // moving one step on, not to its end.
        let now = self.motion.clock.frame(real);
        let previous_reading = self.motion.reading_target();
        self.frame_now = now;
        self.reader_selection.frame_started();
        let window_width = f32::from(window.viewport_size().width);
        // The agent panel takes its slot first; the mail panes lay out in
        // what's left, as in a narrower window.
        self.observe_agent_panel(now, cx);
        let agent_arrangement =
            self.agent_arrangement(window_width, list_width(window_width, self.split));
        self.sync_agent_pair(
            agent_arrangement,
            list_width(window_width, self.split) + SPLITTER_PX,
            now,
        );
        let mail_shift = self.agent_mail_shift(now);
        let panel_dx = self.agent_panel_dx(now);
        let agent_panel =
            self.agent_panel_element(agent_arrangement, window_width, now, window, cx);
        // Beside the mail panes the panel takes its slot; alone, or while it
        // fades out, it lies over them.
        let agent_beside = agent_arrangement.panel_visible()
            && !matches!(agent_arrangement, agent_layout::Arrangement::AgentOnly)
            && !self.agent_entering_pair();
        let width = match &agent_panel {
            Some((slot, _)) if agent_beside => (window_width - slot).max(0.0),
            _ => window_width,
        };
        if self.agent_animating(now) {
            window.request_animation_frame();
        }
        let panes = present::visible_panes(
            width,
            self.session.pane,
            self.session.full_width,
            self.session.agent_pair,
        );
        let picker_exiting = self.motion.motion.enabled()
            && self.session.search.is_none()
            && self
                .motion
                .move_picker_exit_end()
                .is_some_and(|end| now < end);
        let picker_holds_reader = self.picker_reader.is_some() && picker_exiting;
        if picker_holds_reader {
            self.motion.hold_thread_arrival();
        } else {
            self.picker_reader = None;
        }
        if panes.1 && !picker_holds_reader && self.active_opening_reader().is_some() {
            self.release_opening_reader_reply(window, cx);
        }
        let scrolling_to_target = self.motion.conv_glide.is_some()
            || std::mem::take(&mut self.instant_conversation_scroll);
        self.advance_glides(now, window.scale_factor());
        self.advance_layout_shifts(now, window.scale_factor());
        let row_px = self.rows.height;
        let refreshing_body = !self.body_refresh.is_empty();
        let reader_current =
            self.open_thread.is_some() && self.open_thread == self.session.cursor_id;
        let regroup_anchor = self
            .regroup_motion
            .as_ref()
            .and_then(|regroup| regroup.anchor);
        let anchor = self
            .sent_arrival_anchor
            .take()
            .or(regroup_anchor)
            .or_else(|| {
                if reader_current {
                    self.apply_body_refresh(now)
                } else {
                    None
                }
            });
        let reveal_attachment = std::mem::take(&mut self.reveal_attachment);
        self.want_bodies(panes.1, cx);
        self.motion.narrow_status = width < present::NARROW_WIDTH;
        let composing = compose_open(cx);
        let viewport = (window.viewport_size(), window.scale_factor());
        let waiting_for_resize = self.motion.waiting_for_uncover(viewport.0, composing, now);
        let uncovered = panes.1 && !composing && !waiting_for_resize;
        if let Some(frame) = self
            .motion
            .stage_arriving_messages(uncovered.then_some(viewport))
        {
            let this = cx.weak_entity();
            // GPUI runs next-frame callbacks before submitting the scene. Let
            // this callback present the pinned frame and start the clock on
            // its callback, provided no configure replaced that scene.
            window.on_next_frame(move |window, _| {
                window.on_next_frame(move |window, cx| {
                    if !compose_open(cx) {
                        let viewport = (window.viewport_size(), window.scale_factor());
                        let _ = this.update(cx, |inbox, cx| {
                            let now = inbox.motion.clock.now();
                            if inbox.motion.reveal_arriving_messages(viewport, frame, now) {
                                cx.notify();
                            }
                        });
                    }
                });
            });
        }
        self.session.attachment_retry_notice = self.focused_attachment_retry_notice();
        // Beside the panel, the list keeps the width it has without it.
        let list_width = if matches!(agent_arrangement, agent_layout::Arrangement::Three { .. }) {
            list_width(window_width, self.split).min((width - 400.0).max(280.0))
        } else {
            list_width(width, self.split)
        };
        let split_width = if panes.1 && width >= present::NARROW_WIDTH {
            list_width + SPLITTER_PX
        } else {
            0.0
        };
        let scale = window.scale_factor();
        self.motion.reading_slide_limit =
            ReaderColumns::reading_slide_limit(width, split_width, scale, self.theme.ui_px);
        self.motion.observe_layout(&self.session, panes, now);
        let reflow = self.motion.reading_reflow(now);
        let reading = self.motion.reading_progress(now);
        let reader = ReaderLayout {
            columns: ReaderColumns::new(
                width,
                split_width,
                self.motion.reading_target(),
                reading,
                scale,
                self.theme.ui_px,
                reflow,
            ),
            left: ReaderColumns::pane_left(split_width, reading, scale),
            focus: self.motion.focus_edge(self.session.pane, now),
            message_cursor: self.session.message_cursor,
        };
        if !picker_holds_reader {
            self.painted_reader = panes.1.then_some(reader);
        }
        self.web_mail.viewport_width =
            Some(reader.columns.header.width.round().clamp(1., 1600.) as i32);
        let reveal_attachment = if reflow.is_some() && reveal_attachment {
            self.reveal_attachment = true;
            false
        } else {
            reveal_attachment
        };
        self.observe_list_header(now);
        let banner = self
            .session
            .search
            .is_none()
            .then(|| {
                self.session.list_banner(
                    &self.session.list_folder,
                    self.session.list_label.as_deref(),
                )
            })
            .flatten();
        let banner = self.motion.list_banner(banner, now);
        let (folder_leaving, folder_arriving) = self.motion.folder_list_opacities(now);
        if folder_leaving == 0.0 {
            self.folder_leaving_rows = None;
        }
        let exit = self.motion.empty_list_exit(now);
        if exit == 0.0 {
            self.leaving_reader = None;
            self.leaving_rows = None;
        }
        if !panes.0 || self.session.threads.is_empty() || self.session.search.is_some() {
            self.painted_list_rows.clear();
        }
        let visible_overlay = self.session.visible_overlay();
        let picker_choices = if visible_overlay == Overlay::Folders {
            self.session.picker_choices()
        } else {
            Vec::new()
        };
        self.motion.fit_card(
            card_fit(&self.session, &picker_choices, &self.theme, window),
            now,
        );
        if self.body_refresh.is_empty() && !self.motion.body_growth_running(now) {
            self.reveal_reader(window);
        }
        let layout_anchor = || {
            if (previous_reading != self.motion.reading_target() || self.motion.reading_sliding())
                && self.conv_layout_current
                && self.motion.conv_glide.is_none()
            {
                ScrollAnchor::capture(&self.conv_scroll, usize::from(self.conv_note_slot))
            } else {
                None
            }
        };
        let anchor = anchor.or_else(layout_anchor);
        let note = self
            .session
            .agent_notes
            .current(self.open_thread.as_deref());
        let note_moving = self.note_view.observe(
            self.open_thread.as_deref(),
            note,
            self.session.agent_notes.collapsed,
            &self.motion.motion,
            now,
        );
        let offset = clamped_offset(&self.conv_scroll);
        let note_anchor = (note_moving
            && self.conv_layout_current
            && self.motion.conv_glide.is_none()
            && offset < px(-0.5))
        .then(|| ScrollAnchor::capture(&self.conv_scroll, usize::from(self.conv_note_slot)))
        .flatten();
        let selected = (self.note_pin.arriving()
            && self.conv_layout_current
            && !scrolling_to_target
            && self.message_selected())
        .then(|| {
            ScrollAnchor::capture_message(
                &self.conv_scroll,
                self.session.message_cursor,
                usize::from(self.conv_note_slot),
            )
        })
        .flatten();
        // The note's prepaint will measure its new visibility. The context
        // menu is built before that, from the note that is on screen now.
        let rendered_note_visible = self.note_in_view();
        let agent_note = self.note_view.frame(now);
        self.conv_note_slot = agent_note.is_some() && !self.session.messages.is_empty();
        let pinnable = note.filter(|_| self.conv_note_slot && self.search_conversation_live());
        let visiting = self
            .note_visit
            .as_ref()
            .is_some_and(|visit| note.is_some_and(|note| note.id == visit.note));
        let target_band = if panes.1 {
            self.note_pin.band(
                pinnable,
                visiting,
                self.conv_layout_current.then_some(offset),
                self.theme.ui_px,
            )
        } else {
            px(0.)
        };
        let pin = self.note_pin.paint(
            target_band,
            if panes.1 { self.note_band } else { px(0.) },
            agent_note.as_ref(),
            &self.motion.motion,
            now,
        );
        let band = pin.map_or(px(0.), |pin| pin.height);
        let band_delta = band - self.note_band;
        self.note_band = band;
        let verify_pin = panes.1 && !self.conv_layout_current && self.note_pin.matches(pinnable);
        if band_delta != px(0.)
            && (band_delta < px(0.) || !scrolling_to_target || self.motion.conv_glide.is_some())
        {
            // Preserve window Y while the scrollport moves under the band.
            let mut offset = self.conv_scroll.offset();
            offset.y = if let Some(glide) = &mut self.motion.conv_glide {
                px(glide.move_origin(now, f32::from(offset.y), f32::from(band_delta)))
            } else {
                offset.y - band_delta
            };
            self.conv_scroll.set_offset(offset);
        }
        let arrival_anchor = self
            .note_pin
            .arrival_anchor(target_band, band, selected, now);
        if arrival_anchor.is_some() || agent_note.as_ref().is_some_and(|frame| frame.leaving) {
            // Passive note motion releases the held alignment. A growing
            // body already compensates for the moving viewport.
            self.landing.hold(None);
        }
        let returning = self.note_return(now);
        let viewing_note = visiting && returning.is_none();
        let preview_padding = self.preview_padding.then(|| ReaderTailPadding {
            // The previous scroll bounds can still belong to a different
            // thread, or be empty when a narrow reader has never opened.
            // Start with an upper bound and trim the slack after layout.
            viewport: if self.preview_laid_out {
                self.conv_scroll.bounds().size.height
            } else {
                window.viewport_size().height
            },
            held_y: None,
            newest_height: self.tail_card_height.clone(),
        });
        let first_preview_layout = self.first_preview_layout(panes.1);
        let mut held_header = None;
        let mut anchor = if viewing_note {
            // Keep the note's top while message bodies finish loading.
            if self.motion.conv_glide.is_none() {
                self.conv_scroll
                    .set_offset(point(self.conv_scroll.offset().x, px(0.)));
            }
            None
        } else {
            self.growing_body_landing(now)
                .or(arrival_anchor)
                .or_else(|| {
                    let anchor = self.hold_landing()?;
                    held_header = self.landing.position();
                    Some(anchor)
                })
                .or(first_preview_layout)
                .or_else(|| {
                    anchor.or(note_anchor).map(|mut anchor| {
                        anchor.y -= band_delta;
                        anchor
                    })
                })
        };
        let tail_padding = preview_padding.or_else(|| {
            let y = self.renderer_tail_y()?;
            Some(ReaderTailPadding {
                viewport: self.conv_scroll.bounds().size.height,
                held_y: Some(y),
                newest_height: self.tail_card_height.clone(),
            })
        });
        let note_details_only = self.note_visit.as_ref().is_some_and(|visit| {
            agent_note
                .as_ref()
                .is_some_and(|frame| frame.note.id == visit.note)
        });
        let setup_frame = self
            .setup_exit
            .as_ref()
            .and_then(|(_, swap)| swap.frame(now));
        if setup_frame.is_none() {
            self.setup_exit = None;
            if self.first_preview.finish_handoff(real) {
                cx.spawn(async |this, cx| {
                    cx.background_executor().timer(FIRST_PREVIEW_WAIT).await;
                    let _ = this.update(cx, |inbox, cx| {
                        if inbox.first_preview.expire(Instant::now()) {
                            inbox.read_selected_messages(true, cx);
                        }
                    });
                })
                .detach();
            }
        }
        let preview_current = self.search_preview_current();
        let feedback = self.reader_bodies.feedback(
            &self.session,
            reader_current && panes.1 && preview_current,
            real,
            now,
            &mut self.motion,
        );
        self.regroup_selection = self
            .regroup_selection
            .take()
            .filter(|selection| selection.fade.running(now));
        self.regroup_motion = self
            .regroup_motion
            .take()
            .filter(|motion| motion.running(now));
        // A narrow reader only prefetched its raster while the list was
        // visible. Build its first frame even if search matches are refreshing.
        let first_narrow_frame = width < present::NARROW_WIDTH && !self.web_mail.has_frames();
        let mut web = if reader_current && panes.1 && !preview_current && !first_narrow_frame {
            // Search matches can refresh while the same thread stays open.
            // Keep its in-flight snapshot until the current preview returns.
            self.web_mail.previous_frames(now)
        } else if self.open_thread.is_some() && panes.1 {
            let viewport = self.conv_scroll.bounds();
            let visible: Vec<_> = (0..self.session.messages.len())
                .map(|index| {
                    self.conv_layout_current
                        && self
                            .conv_scroll
                            .bounds_for_item(index + usize::from(self.conv_note_slot))
                            .is_some_and(|card| card.intersects(&viewport))
                })
                .collect();
            self.web_mail.frames(
                &self.session.messages,
                (
                    reader_current.then_some(self.session.message_cursor),
                    &visible,
                    &self.session.quotes_open,
                ),
                &self.theme,
                reader.columns.header.width,
                (self.motion.motion, now, real),
                cx,
            )
        } else {
            if reader_current && preview_current {
                self.web_mail.prefetch(
                    self.session.messages.get(self.session.message_cursor),
                    &self.theme,
                    reader.columns.header.width,
                    cx,
                );
            } else {
                self.web_mail.stop();
            }
            HashMap::new()
        };
        let selected_web = self
            .session
            .messages
            .get(self.session.message_cursor)
            .and_then(|message| web.get(&message.id));
        let opening_web = selected_web.is_some_and(web_mail::Frame::opening_web);
        let showing_web =
            selected_web.is_some_and(|frame| matches!(frame.body, web_mail::Body::Web(_)));
        if reader_current
            && preview_current
            && self.conv_layout_current
            && held_header.is_none()
            && anchor.is_some_and(|anchor| {
                anchor.index == self.session.message_cursor
                    && anchor.y == px(0.)
                    && anchor.body_scroll.is_none()
            })
            && opening_web
            && let Some(placeholder) = ScrollAnchor::capture_message(
                &self.conv_scroll,
                self.session.message_cursor,
                usize::from(self.conv_note_slot),
            )
            && placeholder.y > px(0.)
            && let Some(slide) = self.motion.motion.start(motion::PANE, now)
        {
            // Ease the default header landing from the painted placeholder
            // when the arriving Web body first makes room for it.
            self.body_landing = Some((self.conv_scroll.bounds().top() + placeholder.y, slide));
            anchor = self.growing_body_landing(now);
        }
        let image_notice = if reader_current
            && preview_current
            && panes.1
            && !picker_holds_reader
            && visible_overlay == Overlay::None
        {
            self.web_mail
                .image_notice(&self.session, &mut web, real, cx)
        } else {
            None
        };
        // Before the notice is read: a `v` that found no text says so now.
        self.report_visual_miss(cx);
        if !picker_holds_reader
            && (picker_exiting
                || (visible_overlay == Overlay::Folders
                    && self.session.folder_intent == FolderIntent::Move))
        {
            self.picker_web = web
                .iter()
                .map(|(id, frame)| (id.clone(), frame.retained()))
                .collect();
        } else if !picker_exiting {
            self.picker_web.clear();
        }
        // A passive Web refresh can follow the scroll end. A header landing
        // owns the scroll while the body grows, including when it is clamped
        // at the end of the previous frame's shorter layout.
        if reader_current
            && self.conv_layout_current
            && !scrolling_to_target
            && self.body_landing.is_none()
            && !self.landing.holds_header()
            && !web
                .values()
                .any(|frame| frame.leaving_clipped || frame.continuation.is_some())
            && web.values().any(web_mail::Frame::body_animating)
        {
            disclosure::follow_scroll_end(&self.conv_scroll);
        }
        // Once the selected Web body and its landing settle, a reader at
        // the scroll end can follow later raster growth again.
        let web_header_landed =
            reader_current && preview_current && showing_web && self.body_landing.is_none();
        if self.landing.holds_header()
            && (self.landing.preserves_position() || web_header_landed)
            && !self.web_mail.awaiting_body_assets()
            && !web.values().any(web_mail::Frame::animating)
        {
            self.landing.hold(None);
        }
        let holding_arrival = picker_holds_reader
            || (panes.1 && self.motion.motion.enabled() && self.web_mail.holding_arrival(real));
        if !holding_arrival {
            self.motion.release_thread_arrival(now);
        }
        let continuation_key = web_mail::reading_key_target(&self.session)
            .filter(|id| {
                web.get(*id)
                    .is_some_and(web_mail::Frame::has_continuation_row)
            })
            .and_then(|id| {
                let key = web_mail::reading_binding(&self.session.keymap, Action::ToggleWebView)?;
                Some((id.to_owned(), key))
            });
        let entrance = self.motion.arrival(now);
        if self.open_thread.is_some() && entrance >= 1. {
            self.opening_reader = None;
        }
        let opening_pending = self.open_thread.is_none() && self.active_opening_reader().is_some();
        let animate = self.motion.motion.enabled();
        if opening_pending
            && let Some(opening) = &mut self.opening_reader
            && real >= opening.notice_after
        {
            opening.notice.get_or_insert(now);
        }
        let opening_title = self.active_opening_reader();
        // The pane transition already provides the narrow reader's title fade.
        let animate_title = width >= present::NARROW_WIDTH && animate;
        let opening_title_animating = animate_title
            && opening_title
                .is_some_and(|opening| opening.title.is_some_and(|title| title.running(now)));
        let opening_notice = opening_title.and_then(|open| open.notice).map(|start| {
            if animate {
                Transition::new(start, motion::QUICK).progress(now)
            } else {
                1.
            }
        });
        let native_bodies: Vec<_> = web
            .values()
            .filter_map(|frame| frame.native_probes.clone())
            .collect();
        let web_bodies: Vec<_> = web
            .values()
            .filter_map(|frame| frame.web_probes.clone())
            .collect();
        if native_bodies.is_empty() {
            self.reader_column_settle.clear();
        }
        let body_scroll =
            (!native_bodies.is_empty() || !web_bodies.is_empty()).then(|| BodyScrollHold {
                native: native_bodies,
                web: web_bodies,
                glide_adjustment: self
                    .motion
                    .conv_glide
                    .as_ref()
                    .map(|_| self.native_scroll_adjustment.clone()),
                held_header,
                column_settle: self.reader_column_settle.clone(),
                keep_position: reader_current
                    && preview_current
                    && self.conv_layout_current
                    && !viewing_note
                    && !reveal_attachment
                    && reflow.is_none()
                    && (!scrolling_to_target
                        || self.reveal == (Reveal::Reading { selected: false })),
            });
        let conv = ConvFrame {
            warm_card: None,
            opening_card: opening_title.map(|_| OpeningCard {
                pending: opening_pending,
                notice: opening_notice.unwrap_or(0.),
                entrance,
            }),
            title_opacity: opening_title.map(|opening| {
                if animate_title {
                    motion::lerp(
                        motion::ARRIVE_FROM,
                        1.,
                        motion::progress(opening.title.as_ref(), now),
                    )
                } else {
                    1.
                }
            }),
            account_opacity: self.account_reader_opacity(real, now),
            web,
            body_scroll,
            continuation_key,
            syncing: self.pending_bodies.downloading(&self.session.sync),
            missing_fade: self.pending_bodies.fade(now),
            feedback,
            agent_note,
            pin,
            note_details_only,
            note_expanded_in_band: !self.session.agent_notes.collapsed,
            hide_message_cursor: self.note_pin.eligible() && !self.message_selected(),
            return_glide: returning.map(|(_, glide)| glide),
            card_alphas: self.motion.card_alphas(now),
            regroup: self.regroup_motion.as_ref().map(|motion| motion.frame(now)),
            alphas: self.motion.body_alphas(now),
            replacing_text: self.motion.replacing_body_text(),
            body_probes: self.reader_bodies.body_probes.clone(),
            fallback_text: self.reader_bodies.fallback_since.keys().cloned().collect(),
            attachment_sizes: self.reader_bodies.sizes.clone(),
            now: Some(now),
            heights: self.motion.body_heights(now),
            outgoing_placeholders: self.motion.body_placeholders(),
            tail_padding,
            disclosures: self.motion.disclosures(&self.session, now),
            anchor: returning.map(|(anchor, _)| anchor).or(anchor),
            frames: self.frames.clone(),
            attachment_download: self.attachment_download.clone(),
            attachment_metadata: self.attachment_metadata.frame(
                self.attachment_download.as_ref(),
                &self.failed_attachments,
                self.motion.motion,
                now,
            ),
            reveal_attachment,
            preview_current,
            quiet_preview: self.quiet_search_preview(),
            match_line: self.search_match_frame(now, preview_current),
            image_key_alpha: self
                .search_view
                .image_key_fade
                .as_ref()
                .map(|fade| fade.progress(now)),
            leaving: self.waiting_all_reader.as_ref().map(|reader| {
                let dim = motion::progress(reader.dim.as_ref(), now);
                (reader.snapshot.clone(), motion::lerp(1., 0.65, dim))
            }),
            picker_holds_reader,
            selection: Some((
                self.reader_selection.clone(),
                (
                    reader_selection_color(&self.theme),
                    reader_selection_head_color(&self.theme),
                ),
                self.motion.motion,
            )),
        };
        self.conv_layout_current = panes.1 && !picker_holds_reader;
        let agents_animating = self.agents_motion.observe(
            (self.session.overlay == Overlay::Agents).then_some(&self.session.agents),
            &self.motion.motion,
            now,
        );
        let settings_animating = self.settings_view.observe(
            (self.session.overlay == Overlay::Settings).then_some(&self.session.settings_nav),
            now,
            self.motion.motion,
        );
        let activity_animating = self.session.overlay == Overlay::AgentActivity
            && self
                .activity_motion
                .frame(&self.session.activity, &self.motion.motion, now);
        let reply_check = cx.try_global::<ReplyChecks>().and_then(|checks| {
            let selected = self.session.reply_target().filter(|_| {
                self.open_thread.is_some() && self.open_thread == self.session.cursor_id
            });
            selected.and_then(|target| checks.for_message(&self.account_id, &target.id))
        });
        let status =
            if self.opening_draft.as_ref().is_some_and(|open| {
                real.saturating_duration_since(open.started) >= DRAFT_OPEN_FEEDBACK
            }) {
                StatusLabel::opening_draft(&self.theme, &self.session)
            } else {
                StatusLabel::new(&self.theme, &self.session, reply_check, width)
            };
        self.update_reader_visual(window, cx);
        let mut status_labels = self.status_labels.update(status, self.motion.motion, now);
        // A start waiting for its text says so at once, as Vim shows
        // `-- VISUAL --` on `v`: the keys typed meanwhile are held for it.
        status_labels.reader_visual = self
            .reader_selection
            .visual()
            .map(crate::render::VisualKind::label)
            .or_else(|| {
                self.visual_start_waiting().map(|start| {
                    use crate::render::{VisualKind, VisualStart};
                    match start {
                        VisualStart::Char => VisualKind::Char,
                        VisualStart::Line => VisualKind::Line,
                        VisualStart::Block => VisualKind::Block,
                        // The last selection is this thread's only once
                        // the reader shows it.
                        VisualStart::Reselect => self
                            .reader_selection
                            .last_visual_kind()
                            .filter(|_| {
                                self.open_thread.is_some()
                                    && self.open_thread == self.session.cursor_id
                            })
                            .unwrap_or(VisualKind::Char),
                    }
                    .label()
                })
            });
        status_labels.visual_count = self.visual_count;
        status_labels.visual_prefix = self.visual_pending.label();
        status_labels.pan_focused = self.session.pane == Pane::Conversation
            && self.session.overlay == Overlay::None
            && self.web_mail.pan_focused();
        let frame_readout = self.frame_readout.frame(self.motion.motion, now);
        self.update_link_focus(refreshing_body && self.body_refresh.is_empty(), window, cx);
        let (link_preview, link_fading) = self.reader_links.frame(
            &self.focus,
            panes.1 && preview_current && self.session.overlay == Overlay::None,
            self.motion.motion,
            now,
            window,
            cx,
        );
        let session_notice = self.session.status_notice();
        let chord_active = !self.session.chord.is_empty();
        let typing = chord_active
            || !self.session.count.is_empty()
            || status_labels.visual_count > 0
            || !status_labels.visual_prefix.is_empty();
        // A saved undo outcome gives up the status slot during active feedback.
        let active = session_notice.or(image_notice.as_ref().map(|notice| &notice.toast));
        let show_write_back = active.is_none()
            && !typing
            && link_preview.visible.is_none()
            && self.session.worker_outage().is_none()
            && visible_overlay == Overlay::None
            && self
                .motion
                .closing_overlay(now)
                .is_none_or(|(_, fade)| fade.surface <= 0.);
        let server_move = self.server_move_notices.first().filter(|_| show_write_back);
        let notice = active.or(server_move.map(|(_, toast)| toast)).or_else(|| {
            self.session
                .write_back_notice
                .as_ref()
                .filter(|_| show_write_back)
        });
        self.motion.observe_notice(notice, chord_active, now);
        self.visible_server_move = server_move.and_then(|(id, _)| {
            let frame = self.motion.status(now);
            let entering = frame.notice.is_some_and(|(_, opacity)| opacity > 0.);
            let leaving = frame.leaving.is_some_and(|(_, opacity)| opacity > 0.);
            (entering && !leaving).then_some(*id)
        });
        if session_notice.is_none() {
            status_labels.image_failure = image_notice.and_then(|notice| notice.failure_paint);
        }
        let (merge_feedback, merge_animating) = self.merge_feedback(real);
        self.account_arrival = self.account_arrival.filter(|fade| fade.running(now));
        let animating = self.motion.tick(now)
            | opening_title_animating
            | (opening_pending && opening_notice.is_some_and(|progress| progress < 1.))
            | frame_readout.as_ref().is_some_and(|frame| frame.animating)
            | self.account_arrival.is_some_and(|fade| fade.running(now))
            | self
                .waiting_all_reader
                .as_ref()
                .and_then(|reader| reader.dim)
                .is_some_and(|fade| fade.running(now))
            | conv.account_opacity.is_some()
            | link_fading
            | holding_arrival
            | conv.web.values().any(web_mail::Frame::animating)
            | waiting_for_resize
            | self.note_view.running()
            | self.note_pin.running()
            | self
                .note_visit
                .as_ref()
                .is_some_and(|visit| visit.returning.is_some())
            | verify_pin
            | setup_frame.is_some()
            | status_labels.outgoing.is_some()
            | status_labels.count_fade.is_some()
            | self.body_landing.is_some()
            | self.regroup_motion.is_some()
            | self.regroup_selection.is_some()
            | merge_animating
            | conv.missing_fade.is_some()
            | (reader_current && panes.1 && preview_current && conv.feedback.running())
            | conv
                .attachment_metadata
                .values()
                .any(|status| status.running)
            | conv.match_line.animating
            | self.row_widths.running(now)
            | self
                .reader_bodies
                .sizes
                .values()
                .any(|size| size.from.is_some_and(|(_, fade)| fade.running(now)))
            | agents_animating
            | activity_animating
            | settings_animating
            | self.layout_shifting()
            | self.search_view.animating(now)
            | (self.session.overlay == Overlay::Help && self.help_scroll.running(now))
            | self.reader_selection.animating(now);
        if animating || guarding_switch {
            window.request_animation_frame();
        } else {
            self.motion.clock.idle();
        }
        if let Some(log) = &self.frames {
            log.borrow_mut().render_started(real, animating);
        }
        let frames = self.frames.clone();
        let frame_sample = self.frame_readout.sample(real, cx);
        let theme = self.theme.clone();
        let list_scroll = self.list_scroll.clone();
        let conv_scroll = self.conv_scroll.clone();
        let focus = self.focus.clone();
        let card = self
            .motion
            .card_height(now)
            .map(|height| motion::snap(height, window.scale_factor()));
        // An overlay or which-key a key just closed fades out as it was
        // drawn: its state goes back into the session only while its
        // element is built. It takes no input.
        let mut leaving = Vec::new();
        if let Some((layer, opacity)) = self.motion.closing_which(now) {
            layer.swap(&mut self.session);
            leaving.push(
                which_key_popup(&theme, &self.session, window, (opacity, 0.0)).into_any_element(),
            );
            layer.swap(&mut self.session);
        }
        let viewport_height = f32::from(window.viewport_size().height);
        let settings_room = viewport_height - CARD_TOP_PX - 16.;
        if self.session.overlay == Overlay::Settings
            && self.session.settings_nav.page == crate::model::settings::Page::Index
        {
            let final_height = settings::card_height(
                &self.session.settings_nav,
                settings_room,
                width < 500.,
                theme.ui_px,
            );
            self.settings_view.reveal_index_row(
                self.session.settings_nav.selected,
                card.unwrap_or(final_height),
                final_height,
            );
        }
        let snooze_anchor = if panes == (true, true) {
            (list_width + SPLITTER_PX, CARD_TOP_PX)
        } else if panes.0 && self.session.search.is_none() {
            let row = self
                .session
                .cursor_id
                .as_ref()
                .and_then(|id| self.session.threads.iter().position(|row| &row.id == id));
            let top = row.map_or(CARD_TOP_PX, |index| {
                let row_top = 44.0 + self.list_offset() + index as f32 * row_px;
                let below = row_top + row_px + 8.0;
                let height = snooze::card_height(true);
                if below + height <= viewport_height {
                    below.max(CARD_TOP_PX)
                } else if row_top - height - 8.0 >= 0.0 {
                    row_top - height - 8.0
                } else {
                    CARD_TOP_PX
                }
            });
            (0.0, top)
        } else {
            (0.0, CARD_TOP_PX)
        };
        let mut overlay_card = |session: &Session, motion, live, picker: PickerCard<'_>| {
            let help = self
                .help_scroll
                .card(&theme, session, window, now, live, cx);
            overlay(
                &theme,
                session,
                motion,
                card,
                live,
                snooze_anchor,
                &self.palette_scroll,
                &self.folder_scroll,
                picker,
                help,
                match session.overlay {
                    Overlay::Agents => Some(agents::card(
                        &theme,
                        &session.agents,
                        live.then_some(&self.agents_scroll),
                        card.unwrap_or_else(|| {
                            agents::card_height(
                                &session.agents,
                                viewport_height - CARD_TOP_PX - 16.0,
                            )
                        }),
                        width < 460.,
                        live.then_some((&self.agents_motion, now)),
                        cx,
                    )),
                    Overlay::AgentActivity => Some(activity::card(
                        &theme,
                        &session.activity,
                        live.then_some(&self.activity_scroll),
                        (
                            card.unwrap_or_else(|| {
                                activity::card_height(viewport_height - CARD_TOP_PX - 16.0)
                            }),
                            width < 500.,
                        ),
                        live.then_some((&self.activity_motion, now)),
                        window,
                        cx,
                    )),
                    Overlay::Settings => Some(settings::card(
                        &theme,
                        session,
                        &self.settings_view,
                        if live {
                            settings::CardMode::Live
                        } else {
                            settings::CardMode::Leaving
                        },
                        (
                            card.unwrap_or_else(|| {
                                settings::card_height(
                                    &session.settings_nav,
                                    settings_room,
                                    width < 500.,
                                    theme.ui_px,
                                )
                            }),
                            window,
                        ),
                        now,
                        cx,
                    )),
                    _ => None,
                },
                window,
                cx,
            )
        };
        if let Some((layer, opacity)) = self.motion.closing_overlay(now) {
            layer.swap(&mut self.session);
            leaving.push(
                overlay_card(
                    &self.session,
                    (opacity.surface, 0.0),
                    false,
                    PickerCard {
                        choices: &layer.picker_choices,
                        prompt: &layer.folder_prompt,
                        target: layer.folder_target.as_deref(),
                        mark_opacity: layer.label_marks,
                        merge_feedback: 0.,
                        content_opacity: opacity.content,
                    },
                )
                .into_any_element(),
            );
            layer.swap(&mut self.session);
        }
        let active_overlay = (visible_overlay != Overlay::None).then(|| {
            overlay_card(
                &self.session,
                self.motion.overlay(now),
                true,
                PickerCard {
                    choices: &picker_choices,
                    prompt: &self.session.folder_prompt(),
                    target: self.session.folder_target().as_deref(),
                    mark_opacity: self.motion.label_marks(now),
                    merge_feedback,
                    content_opacity: 1.,
                },
            )
        });
        let warm = self.warm_layer(width, panes, animating || opening_pending, window, cx);
        let subject = self.shown_subject();
        let cached_preview =
            self.search_preview_for(panes, animating || refreshing_body, &subject, &conv.web);
        let cached_search_rows = self.search_rows_for(animating);
        let background = theme.background;
        let leaving_banner = self.motion.leaving_banner(now);
        let recipient_popup = self.search_recipient_popup(window, cx);
        let selection_menu = self.reader_selection_menu(panes.1, rendered_note_visible, window, cx);
        let account_opacity = self.account_opacity(now);
        let account_blend = self
            .session
            .all_inboxes
            .then(|| accounts::all_inboxes_blend(window, &cx.entity(), cx))
            .flatten();
        let reader_account = panes.1.then(|| self.all_reader_account(cx)).flatten();
        let landing_opacity = self
            .motion
            .list_glide
            .map(|glide| glide.landing_opacity(now));
        let agent_mark = self.agent_mark(&theme, cx);
        let root = shell(
            theme,
            &self.session,
            &mut self.motion,
            now,
            Shown {
                subject,
                folder: self.session.list_folder.clone(),
                label: self.session.list_label.clone(),
                leaving,
                warm,
                active_overlay,
                conv,
                departing_reader: self
                    .picker_reader
                    .clone()
                    .filter(|_| picker_holds_reader && panes.1)
                    .map(|reader| (reader, 1.0))
                    .or_else(|| self.leaving_reader.clone().map(|reader| (reader, exit))),
                reader,
                cached_preview,
                list: ListContent {
                    landing_opacity,
                    banner,
                    leaving_banner,
                    leaving: self
                        .folder_leaving_rows
                        .clone()
                        .map(|rows| (rows, folder_leaving))
                        .or_else(|| {
                            self.leaving_rows
                                .as_ref()
                                .filter(|_| self.session.threads.is_empty())
                                .map(|rows| (rows.clone(), exit))
                        }),
                    folder_arriving: Some(folder_arriving),
                    cached_results: cached_search_rows,
                    legacy_account_actions: (self.settings_view.broken_legacy_path().is_some()
                        && self.session.sync == SyncKind::StoreError)
                        .then(|| {
                            [Some(0), Some(1)].map(|index| index == self.legacy_account_focus)
                        }),
                    rows: self.rows,
                },
                status_labels,
                frame_readout,
                link_preview,
                recipient_popup,
                selection_menu,
                account_opacity,
                account_blend,
                account_header: AccountHeaderFrame {
                    owner: reader_account,
                    fade: self.account_arrival.map(|fade| {
                        let old = self
                            .account_header_leaving
                            .as_ref()
                            .map(|(name, email)| (name.as_str(), email.as_str()));
                        (old, fade.progress(now))
                    }),
                },
            },
            width,
            (list_width, split_width),
            list_scroll,
            conv_scroll,
            focus,
            (
                agent_panel.map(|(_, element)| (!agent_beside, element)),
                agent_mark,
                (mail_shift, panel_dx),
            ),
            window,
            cx,
        )
        // A press in the reader can end on a frame that draws no reader.
        .child(crate::render::selection_release(
            self.reader_selection.clone(),
        ))
        .when(frames.is_some() || frame_sample.is_some(), |root| {
            if let Some(frames) = &frames {
                frames.borrow_mut().built(Instant::now());
            }
            let last = frames.clone();
            // Painted last, so it marks the end of the frame's paint.
            root.child(
                gpui::canvas(
                    move |_, _, _| {
                        if let Some(frames) = last {
                            frames.borrow_mut().mark(1, Instant::now());
                        }
                    },
                    move |_, _, _, cx| {
                        let painted = Instant::now();
                        if let Some(sample) = frame_sample {
                            sample.painted(painted, cx);
                        }
                        if let Some(frames) = frames {
                            frames.borrow_mut().painted(painted);
                        }
                    },
                )
                .absolute()
                .size_0(),
            )
        })
        .when_some(cx.try_global::<UiTrace>().cloned(), |root, trace| {
            root.child(
                gpui::canvas(|_, _, _| (), move |_, _, window, _| trace.painted(window))
                    .absolute()
                    .size_0(),
            )
        });
        let shell = || div().relative().size_full().bg(rgb(background));
        match (setup_frame, &self.setup_exit) {
            (Some(SwapFrame::Leaving(opacity)), Some((setup, _))) => {
                let layer = setup.update(cx, |setup, cx| setup.leaving_layer(window, cx));
                shell()
                    .child(root.opacity(0.))
                    .child(
                        layer
                            .absolute()
                            .inset_0()
                            .overflow_hidden()
                            .opacity(motion::lerp(motion::ARRIVE_FROM, 1., opacity)),
                    )
                    .into_any_element()
            }
            (Some(SwapFrame::Arriving(progress)), _) => shell()
                .child(root.opacity(motion::lerp(motion::ARRIVE_FROM, 1., progress)))
                .into_any_element(),
            _ => root.into_any_element(),
        }
    }
}

/// A row as the last frame drew it.
struct Drawn {
    row: ThreadRow,
    selected: bool,
    /// Its top in the viewport, as painted (in flight or not).
    top: f32,
    /// The top of its slot then.
    slot: f32,
}

/// Reserve the opaque rows' starts first. An arrival can join those rows
/// if it has shown ink and that ink fits between them in the new list order.
fn keep_ordered_starts(
    before: &mut Vec<(String, f32)>,
    indices: &HashMap<&str, usize>,
    arrivals: &HashMap<&str, bool>,
    rows: Rows,
) -> HashSet<String> {
    let row_px = rows.height;
    before.sort_by_key(|(id, _)| indices.get(id.as_str()).copied().unwrap_or(usize::MAX));
    let mut opaque = VecDeque::new();
    let mut bottom = f32::NEG_INFINITY;
    let mut waiting = HashSet::new();
    for (id, top) in before.iter() {
        if !indices.contains_key(id.as_str()) || arrivals.contains_key(id.as_str()) {
            continue;
        }
        if *top + 0.001 < bottom {
            waiting.insert(id.clone());
        } else {
            opaque.push_back(*top);
            bottom = *top + row_px;
        }
    }
    bottom = f32::NEG_INFINITY;
    before.retain(|(id, top)| {
        if !indices.contains_key(id.as_str()) {
            // ListShift still counts departures when detecting replacement.
            return true;
        }
        if waiting.contains(id) {
            return false;
        }
        if let Some(&visible) = arrivals.get(id.as_str()) {
            let ink_top = *top + rows.ink_inset();
            let ink_bottom = *top + row_px - rows.ink_inset();
            if !visible
                || ink_top + 0.001 < bottom
                || opaque
                    .front()
                    .is_some_and(|next| ink_bottom > *next + 0.001)
            {
                waiting.insert(id.clone());
                return false;
            }
        } else {
            opaque.pop_front();
        }
        bottom = *top + row_px;
        true
    });
    waiting
}

/// What the frame shows beyond the session.
struct Shown<'a> {
    /// The open conversation's subject. It changes with the messages, not
    /// with the selection, so a subject never sits over another thread.
    subject: String,
    /// Overlays fading out, drawn under any open one.
    leaving: Vec<gpui::AnyElement>,
    /// What a `G` will show, drawn unseen under the panes.
    warm: Option<gpui::AnyElement>,
    active_overlay: Option<gpui::Div>,
    /// The folder the rows on screen come from. The header names it, so
    /// after `gs` its name and count change in the frame the rows do.
    folder: String,
    label: Option<String>,
    /// What the conversation's bodies animate this frame.
    conv: ConvFrame,
    reader: ReaderLayout,
    cached_preview: Option<(u64, gpui::AnyView)>,
    list: ListContent,
    status_labels: StatusLabelsFrame,
    frame_readout: Option<frame_readout::Frame>,
    link_preview: reader_links::PreviewFrame,
    recipient_popup: Option<gpui::Deferred>,
    selection_menu: Option<gpui::Deferred>,
    account_opacity: f32,
    account_blend: Option<f32>,
    account_header: AccountHeaderFrame<'a>,
    departing_reader: Option<(Rc<LeavingReader>, f32)>,
}

#[derive(Default)]
struct AccountHeaderFrame<'a> {
    owner: Option<String>,
    fade: Option<(Option<(&'a str, &'a str)>, f32)>,
}

struct LeavingReader {
    thread: String,
    subject: String,
    messages: Vec<ConvMessage>,
    offset: f32,
    at_default_landing: bool,
    layout: ReaderLayout,
    quotes: HashSet<String>,
    recipients: HashSet<String>,
    arrival: f32,
    alphas: HashMap<String, f32>,
    disclosures: Disclosures,
    feedback: Arc<ReaderFeedback>,
    web: HashMap<String, web_mail::Frame>,
}

struct WaitingReader {
    snapshot: Rc<LeavingReader>,
    dim: Option<Transition>,
}

#[derive(Clone, Copy)]
struct ReaderLayout {
    columns: ReaderColumns,
    left: f32,
    focus: f32,
    message_cursor: usize,
}

struct LeavingRow {
    row: ThreadRow,
    index: usize,
    look: RowLook,
    top: f32,
    motion: RowMotion,
}

#[derive(Default)]
struct ListContent {
    landing_opacity: Option<f32>,
    banner: Option<(Banner, f32)>,
    leaving_banner: Option<(Banner, f32)>,
    leaving: Option<(Arc<[LeavingRow]>, f32)>,
    folder_arriving: Option<f32>,
    cached_results: Option<(u64, gpui::AnyView)>,
    legacy_account_actions: Option<[bool; 2]>,
    /// The rows' height and line spacing this frame.
    rows: Rows,
}

/// What the conversation's bodies show this frame beyond the session.
#[derive(Default)]
struct ConvFrame {
    picker_holds_reader: bool,
    warm_card: Option<(usize, bool)>,
    account_opacity: Option<f32>,
    web: HashMap<String, web_mail::Frame>,
    continuation_key: Option<(String, String)>,
    body_scroll: Option<BodyScrollHold>,
    agent_note: Option<agent_notes::NoteFrame>,
    pin: Option<agent_notes::PinnedFrame>,
    note_details_only: bool,
    note_expanded_in_band: bool,
    hide_message_cursor: bool,
    return_glide: Option<LandingGlide>,
    syncing: bool,
    missing_fade: Option<f32>,
    feedback: Arc<ReaderFeedback>,
    /// Bodies fading in, by message id: their opacity.
    alphas: HashMap<String, f32>,
    replacing_text: HashMap<String, RenderedBody>,
    body_probes: HashMap<String, Rc<Cell<f32>>>,
    fallback_text: HashSet<String>,
    attachment_sizes: HashMap<(String, String), AttachmentSize>,
    now: Option<Instant>,
    card_alphas: HashMap<String, f32>,
    regroup: Option<threading::RegroupFrame>,
    heights: HashMap<String, (f32, f32)>,
    outgoing_placeholders: HashMap<String, bool>,
    tail_padding: Option<ReaderTailPadding>,
    disclosures: Disclosures,
    /// The message held at its previous viewport position, or at the top on open.
    anchor: Option<ScrollAnchor>,
    frames: Option<SharedFrameLog>,
    attachment_download: Option<(String, String, Download)>,
    attachment_metadata: HashMap<(String, String), attachment_chips::MetadataFrame>,
    reveal_attachment: bool,
    opening_card: Option<OpeningCard>,
    title_opacity: Option<f32>,
    preview_current: bool,
    quiet_preview: bool,
    match_line: search::MatchLineFrame,
    image_key_alpha: Option<f32>,
    leaving: Option<(Rc<LeavingReader>, f32)>,
    /// The reader's text selection, its highlight colour and motion.
    selection: Option<(crate::render::ReaderSelection, (u32, u32), motion::Motion)>,
}

fn warm_card(index: usize, message: &ConvMessage) -> ConvFrame {
    // Warm small native bodies at their actual measure. A long, deeply
    // nested, or formatted body can still use its cached header and title.
    let plain = match &message.rich {
        Rich::Plain => Some(&message.body),
        Rich::PlainPart(body) => Some(body.as_ref()),
        _ => None,
    };
    let warm_body = plain.is_some_and(|body| {
        if body.blocks.len() > 4 {
            return false;
        }
        let mut bytes = 0;
        let mut lines = 0;
        body.blocks.iter().all(|block| {
            let BodyBlock::Text(text) = block else {
                return false;
            };
            bytes += text.len();
            if bytes > 768 {
                return false;
            }
            lines += text.lines().count();
            lines <= 8
        })
    });
    ConvFrame {
        warm_card: Some((index, warm_body)),
        ..ConvFrame::default()
    }
}

impl ConvFrame {
    fn reader_feedback(&self) -> &ReaderFeedback {
        self.leaving
            .as_ref()
            .map_or(&self.feedback, |(reader, _)| &reader.feedback)
    }

    fn body_alpha(&self, id: &str) -> f32 {
        self.leaving
            .as_ref()
            .map_or(&self.alphas, |(reader, _)| &reader.alphas)
            .get(id)
            .copied()
            .unwrap_or(1.0)
    }

    fn show_attachment_row(&self, message: &ConvMessage) -> bool {
        !message.attachments.is_empty()
            && self
                .reader_feedback()
                .part_status
                .get(&message.id)
                .is_none_or(|status| status.show_chips)
    }

    fn attachment_alpha(&self, id: &str) -> f32 {
        self.reader_feedback().attachment_alpha(id)
    }

    fn disclosures(&self) -> &Disclosures {
        self.leaving
            .as_ref()
            .map_or(&self.disclosures, |(reader, _)| &reader.disclosures)
    }
}

struct ReaderTailPadding {
    viewport: gpui::Pixels,
    held_y: Option<gpui::Pixels>,
    newest_height: Rc<Cell<gpui::Pixels>>,
}

impl ReaderTailPadding {
    fn bottom_padding(&self) -> gpui::Pixels {
        self.held_y.map_or(px(0.), |_| px(CONVERSATION_BOTTOM_PX))
    }

    fn wrap_newest(&self, card: gpui::AnyElement) -> gpui::AnyElement {
        let height = self.newest_height.clone();
        // The difference between the pane and the card becomes space after
        // the card in the same layout pass, even while the body is growing.
        let minimum = self.viewport - self.held_y.unwrap_or(px(0.)) - self.bottom_padding();
        div()
            .min_h(minimum.max(px(0.)))
            .child(card)
            .on_children_prepainted(move |bounds, _, _| height.set(bounds[0].size.height))
            .into_any_element()
    }
}

/// Observe GPUI's scroll offset before and after it handles a wheel event.
/// The observer is painted before the scroll pane, so it runs after that
/// pane in the bubble phase. Clamping here uses its current layout.
fn observe_wheel(scroll: ScrollHandle, showing: bool, cx: &mut Context<Inbox>) -> impl IntoElement {
    use gpui::{DispatchPhase, ScrollWheelEvent};

    let inbox = cx.entity().downgrade();
    gpui::canvas(
        |_, _, _| (),
        move |_, (), window, _| {
            let mut before = px(0.);
            window.on_mouse_event(
                move |event: &ScrollWheelEvent, phase, window, cx| match phase {
                    DispatchPhase::Capture => before = clamped_offset(&scroll),
                    DispatchPhase::Bubble => {
                        if accounts::active_inbox(window, cx)
                            .is_some_and(|active| active.downgrade() != inbox)
                        {
                            return;
                        }
                        let over_reader = showing && scroll.bounds().contains(&event.position);
                        let moved = clamped_offset(&scroll) != before;
                        let _ = inbox.update(cx, |inbox, cx| {
                            if inbox.reveal == Reveal::Preview
                                && inbox.session.overlay == Overlay::None
                            {
                                inbox.reader_took_over(false);
                            } else if over_reader && inbox.session.overlay == Overlay::None {
                                if !moved {
                                    return;
                                }
                                inbox.reader_links.clear_hover();
                                inbox.reader_took_over(false);
                            } else {
                                inbox.reveal.cancel_pending();
                            }
                            inbox.motion.cancel_glides();
                            cx.notify();
                        });
                    }
                },
            );
        },
    )
    .absolute()
    .size_0()
}

#[allow(clippy::too_many_arguments)]
fn shell(
    theme: Theme,
    session: &Session,
    motion: &mut InboxMotion,
    now: Instant,
    shown: Shown<'_>,
    width: f32,
    (list_width, split_width): (f32, f32),
    list_scroll: UniformListScrollHandle,
    conv_scroll: ScrollHandle,
    focus: FocusHandle,
    // The agent panel, and whether it lies over the mail panes (alone, or
    // fading out) instead of beside them.
    (agent_panel, agent_mark, (mail_shift, panel_dx)): (
        Option<(bool, gpui::AnyElement)>,
        gpui::AnyElement,
        (f32, f32),
    ),
    window: &Window,
    cx: &mut Context<Inbox>,
) -> gpui::Stateful<gpui::Div> {
    let (show_list, show_conv) =
        present::visible_panes(width, session.pane, session.full_width, session.agent_pair);
    let beside = show_conv && width >= present::NARROW_WIDTH;
    let list_entry = motion.pane_entry(Pane::List, now);
    let conv_entry = motion.pane_entry(Pane::Conversation, now);
    let status = motion.status(now);
    let Shown {
        subject,
        folder,
        label,
        leaving,
        warm,
        active_overlay,
        conv,
        reader,
        cached_preview,
        list,
        status_labels,
        frame_readout,
        link_preview,
        recipient_popup,
        selection_menu,
        account_opacity,
        account_blend,
        account_header,
        departing_reader,
    } = shown;
    let frames = conv.frames.clone();
    let same_scope = session.search.is_none()
        && session.folder == folder
        && session.label_scope.as_deref() == label.as_deref();
    let empty_list_pane = motion.empty_list_pane(same_scope, now);
    // The backdrop blends under the chrome and list. Only the current
    // conversation paints inside the reader's opaque pane.
    let mut subject = Some(subject);
    let departing = departing_reader.map(|(reader, opacity)| {
        let layout = reader.layout;
        let frame = ConvFrame {
            leaving: Some((reader, opacity)),
            ..ConvFrame::default()
        };
        (layout, frame)
    });
    // A narrow window's pane that a key just swapped out stays beneath the
    // one coming in, where it was, full width. The incoming pane is drawn
    // on an opaque fill from its first frame, so the old pane shows only
    // in the strip its slide uncovers, and only the new pane's content
    // fades in. The old pane is drawn for paint only: a layer that takes
    // every click and scroll sits on it, strip included, so a click during
    // the swap never selects a row under the conversation.
    let swap = motion.pane_swap((show_list, show_conv), now);
    let swapped_out = swap.map(|swap| {
        let (pane, entry) = (swap.leaving, swap.out);
        let pane = match pane {
            Pane::List => thread_list(
                &theme,
                session,
                false,
                width,
                list_scroll.clone(),
                ListContent {
                    banner: list.banner.clone(),
                    legacy_account_actions: list.legacy_account_actions,
                    rows: list.rows,
                    ..ListContent::default()
                },
                cx,
            ),
            Pane::Conversation => conversation(
                &theme,
                session,
                subject.take().unwrap_or_default(),
                motion,
                now,
                Some(conv_scroll.clone()),
                ReaderColumns::split(width, theme.ui_px),
                // Paint only: the shield over it takes the pointer too.
                Live(false),
                &conv,
                window,
                cx,
            ),
        };
        let (cover_left, cover_width) = swap.cover(width);
        [
            // A flex row, as the panes' own row is, so the pane fills it.
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .flex_row()
                .child(entering(pane, entry))
                .into_any_element(),
            div()
                .id("pane-swap-shield")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .into_any_element(),
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(cover_left))
                .w(px(cover_width))
                .bg(rgb(theme.background))
                .into_any_element(),
        ]
    });
    div()
        .id("fell-root")
        .track_focus(&focus)
        .on_key_down(cx.listener(|inbox, event: &KeyDownEvent, window, cx| {
            inbox.on_key_down(event, window, cx);
        }))
        .child(observe_wheel(conv_scroll.clone(), show_conv, cx))
        .on_mouse_move(cx.listener(|inbox, event: &MouseMoveEvent, window, cx| {
            if inbox
                .recipient_click
                .as_ref()
                .is_some_and(|click| click.awaiting_release && click.moved(event.position))
            {
                inbox.recipient_click = None;
            }
            if inbox.agent.dragging {
                let width = f32::from(window.viewport_size().width).max(1.0);
                let list = self::list_width(width, inbox.split);
                inbox.drag_agent_divider(f32::from(event.position.x), width, list);
                cx.notify();
                return;
            }
            if !inbox.dragging {
                return;
            }
            let width = f32::from(window.viewport_size().width).max(1.0);
            let x = f32::from(event.position.x);
            inbox.split_shift = None;
            inbox.dragged = true;
            inbox.split = (x / width).clamp(0.22, 0.52);
            cx.notify();
        }))
        // The left button's release ends a divider drag: in the capture
        // phase, so a child that stops the event cannot keep it alive, and
        // outside the window. Other buttons never end it.
        // A press anywhere drops keys still being typed for a visual start
        // (#576): what they were typed for may be clicked away.
        .capture_any_mouse_down(cx.listener(|inbox, event: &MouseDownEvent, window, cx| {
            inbox.drop_held_visual_keys();
            inbox.recipient_press(event, window, cx);
        }))
        .capture_any_mouse_up(cx.listener(|inbox, event: &MouseUpEvent, _, cx| {
            if inbox.agent.dragging && event.button == MouseButton::Left {
                inbox.agent.dragging = false;
                inbox.save_dragged_agent_width(cx);
                cx.notify();
            }
            if inbox.dragging && event.button == MouseButton::Left {
                inbox.end_divider_drag(cx);
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|inbox, event: &MouseUpEvent, _, cx| {
                inbox.recipient_release(event, cx);
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|inbox, _: &MouseUpEvent, _, cx| {
                if inbox.dragging {
                    inbox.end_divider_drag(cx);
                }
            }),
        )
        .size_full()
        .flex()
        .flex_col()
        .when(account_blend.is_none(), |root| {
            root.bg(rgb(theme.background))
        })
        .text_color(rgb(theme.foreground))
        .text_size(px(theme.ui_px))
        .font_family_opt(theme.ui_family.clone())
        .overflow_hidden()
        .when_some(frames.clone(), |root, frames| {
            let first = frames.clone();
            // Prepainted and painted first: marks the end of layout and the
            // start of paint.
            root.child(
                gpui::canvas(
                    move |_, _, _| first.borrow_mut().mark(0, Instant::now()),
                    move |_, _, _, _| frames.borrow_mut().mark(2, Instant::now()),
                )
                .absolute()
                .size_0(),
            )
        })
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .child(
                    match &session.search {
                        Some(search) => search::header(&theme, search, session, width, window, cx),
                        None => header(
                            &theme,
                            session,
                            (&folder, label.as_deref()),
                            motion,
                            now,
                            (width, window),
                            account_header,
                        ),
                    }
                    .flex_1()
                    .min_w_0()
                    .opacity(account_blend.unwrap_or(1.)),
                )
                // The agent mark ends whichever top line shows.
                .child(agent_mark),
        )
        .children(recipient_popup)
        .children(selection_menu)
        .child({
            // The panel beside the mail panes lives in their row; a panel
            // lying over them (alone, fading out, sliding off as the pair
            // ends) lives outside it, so the row's slide doesn't clip it.
            let (beside_panel, over_panel) = match agent_panel {
                Some((true, panel)) => (None, Some(panel)),
                Some((false, panel)) => (Some(panel), None),
                None => (None, None),
            };
            let row = div()
                .relative()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_row()
                .overflow_hidden()
                .children(warm)
                .children(swapped_out.into_iter().flatten())
                .when(show_list || reader.left > 0.0, |row| {
                    let list = thread_list(
                        &theme,
                        session,
                        beside,
                        if beside { list_width } else { width },
                        list_scroll,
                        list,
                        cx,
                    );
                    if beside {
                        row.child(
                            div()
                                .relative()
                                .flex_none()
                                .w(px(reader.left))
                                .overflow_hidden()
                                .when_some(account_blend, |list, blend| {
                                    list.bg(rgb(theme.background)).opacity(blend)
                                })
                                .child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .bottom_0()
                                        .right_0()
                                        .w(px(split_width))
                                        .flex()
                                        .flex_row()
                                        .opacity(motion.reading_list_opacity(now) * empty_list_pane)
                                        .child(list.opacity(account_opacity))
                                        .child(splitter(&theme, cx)),
                                )
                                .when(!show_list, |clip| {
                                    clip.child(
                                        div()
                                            .id("closing-thread-list")
                                            .absolute()
                                            .top_0()
                                            .left_0()
                                            .size_full()
                                            .occlude(),
                                    )
                                }),
                        )
                    } else {
                        row.child(entering(
                            list.opacity(
                                empty_list_pane * account_opacity * account_blend.unwrap_or(1.),
                            )
                            .when(account_blend.is_some(), |list| {
                                list.bg(rgb(theme.background))
                            }),
                            list_entry,
                        ))
                    }
                })
                .when(
                    show_conv
                        && !conv.picker_holds_reader
                        && (departing.is_none() || empty_list_pane == 1.0),
                    |row| {
                        if let Some((revision, preview)) = cached_preview {
                            let pane = div()
                                .id(("cached-search-conversation", revision))
                                .relative()
                                .flex_1()
                                .min_w_0()
                                .min_h_0()
                                .flex()
                                .flex_col()
                                .child(preview)
                                .when(
                                    !conv.preview_current
                                        && !subject.as_ref().is_none_or(String::is_empty),
                                    |pane| {
                                        pane.child(preview_shield(
                                            &theme,
                                            session.search_results_current() && !conv.quiet_preview,
                                        ))
                                    },
                                );
                            return row.child(pane.opacity(conv.account_opacity.unwrap_or(1.)));
                        }
                        row.child(entering(
                            conversation(
                                &theme,
                                session,
                                subject.take().unwrap_or_default(),
                                motion,
                                now,
                                Some(conv_scroll),
                                reader.columns,
                                Live(conv.preview_current && !session.search_editing()),
                                &conv,
                                window,
                                cx,
                            )
                            .when(account_blend.is_some(), |reader| {
                                reader.bg(rgb(theme.background))
                            }),
                            conv_entry,
                        ))
                    },
                )
                .when_some(departing.as_ref(), |row, (layout, snapshot)| {
                    row.child(
                        div()
                            .id("leaving-reader")
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_0()
                            .left(px(layout.left))
                            .flex()
                            .child(conversation(
                                &theme,
                                session,
                                String::new(),
                                motion,
                                now,
                                None,
                                layout.columns,
                                Live(false),
                                snapshot,
                                window,
                                cx,
                            )),
                    )
                })
                // The mail panes slide as the panel's pair changes; the
                // panel itself stays where it is.
                .when(mail_shift != 0.0, |row| row.left(px(mail_shift)))
                .when_some(beside_panel, |row, panel| {
                    row.child(div().relative().h_full().flex_none().flex().child(panel))
                });
            div()
                .relative()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .overflow_hidden()
                .child(row)
                .when_some(over_panel, |frame, panel| {
                    frame.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_0()
                            .flex()
                            .flex_row()
                            .left_auto()
                            .child(
                                div()
                                    .relative()
                                    .h_full()
                                    .flex()
                                    .left(px(panel_dx))
                                    .child(panel),
                            ),
                    )
                })
        })
        .child(
            status_bar(
                &theme,
                session,
                status,
                (
                    status_labels,
                    frame_readout.map(|frame| {
                        frame.draw(&theme, width, status_font_size(&theme), window, cx)
                    }),
                ),
                link_preview,
                width,
                window,
            )
            .opacity(account_blend.unwrap_or(1.))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|inbox, _, _, cx| {
                    inbox.toggle_frame_times(cx);
                    cx.stop_propagation();
                }),
            ),
        )
        .children(leaving)
        .when(
            session.which_visible && session.overlay == Overlay::None && !session.chord.is_empty(),
            |root| root.child(which_key_popup(&theme, session, window, motion.which(now))),
        )
        .children(active_overlay)
}

/// Whether a conversation drawn takes the pointer. The warm copies
/// ([`Inbox::warm_layer`]) do not: they are drawn under the panes, and
/// GPUI passes a click through to every element under the pointer.
#[derive(Clone, Copy)]
struct Live(bool);

/// A pane that just came into view slides in from its side as it fades in.
fn entering(pane: gpui::Stateful<gpui::Div>, entry: PaneEntry) -> gpui::Stateful<gpui::Div> {
    if entry.opacity >= 1.0 {
        return pane;
    }
    pane.relative()
        .left(px(entry.dx.round()))
        .opacity(entry.opacity)
}

#[derive(Clone, Copy)]
enum FolderFit<'a> {
    Header,
    Picker(&'a str),
    Search,
}

fn fit_folder_path<T>(
    path: &str,
    mode: FolderFit<'_>,
    clip: impl Fn(&str) -> Option<T>,
    text: impl Fn(&T) -> &str,
) -> Option<T> {
    let fit = |candidate: &str| clip(candidate).filter(|line| text(line) != "…");
    let full = fit(path);
    if full.as_ref().is_some_and(|line| text(line) == path) {
        return full;
    }
    let parents = path
        .split_once('/')
        .map(|(first, rest)| (first, rest.rsplit('/').next().unwrap_or(rest)));
    let leaf = parents.map_or(path, |(_, leaf)| leaf);
    let exact = |candidate: &str| fit(candidate).filter(|line| text(line) == candidate);
    let query = match mode {
        FolderFit::Picker(query) => query,
        _ => "",
    };
    let target = if folder_match(leaf, query).is_some() {
        leaf
    } else {
        path
    };
    let anchor = folder_match(target, query).map(|matched| folder_match_words(target, matched));
    let anchor_text = anchor
        .as_ref()
        .map(|words| target[words.clone()].to_ascii_lowercase());
    let keeps_match = |line: &T| {
        anchor_text
            .as_deref()
            .is_none_or(|words| folder_match(text(line), words).is_some())
    };
    if let Some((first, _)) = parents {
        let prefix = format!("{first}/…/");
        let shortened = format!("{prefix}{leaf}");
        if matches!(mode, FolderFit::Header) {
            return exact(&shortened)
                .or_else(|| exact(&format!("…/{leaf}")))
                .or_else(|| fit(leaf));
        }
        if let Some(line) = exact(&shortened).filter(&keeps_match) {
            return Some(line);
        }
        let leaf_label = if matches!(mode, FolderFit::Search) {
            leaf.to_owned()
        } else {
            format!("…/{leaf}")
        };
        if let Some(line) = exact(&leaf_label).filter(&keeps_match) {
            return Some(line);
        }
    } else if matches!(mode, FolderFit::Header) {
        return full.or_else(|| clip(leaf));
    }

    let suffix = fit_folder_words("…", leaf, &exact).or_else(|| {
        let starts: Vec<_> = leaf
            .grapheme_indices(true)
            .map(|(index, _)| index)
            .collect();
        fit_folder_tail("…", leaf, &starts, &exact)
    });
    if let Some(line) = suffix.filter(&keeps_match) {
        return Some(line);
    }
    if let Some(words) = anchor {
        // The boundaries stay fixed while the query grows inside a word.
        let tail = &target[words.start..];
        let start = if words.start == 0 { "" } else { "…" };
        if let Some(line) = exact(&format!("{start}{tail}")) {
            return Some(line);
        }
        let after_match = target[words.end..].trim_start();
        let prefix = format!("{start}{} … ", &target[words]);
        if !after_match.is_empty()
            && let Some(line) = fit_folder_words(&prefix, after_match, &exact)
        {
            return Some(line);
        }
        let head = format!("{start}{tail}");
        if let Some(line) = fit(&head).filter(&keeps_match) {
            if let Some(kept) = text(&line).strip_suffix('…')
                && !head[kept.len()..].starts_with(folder_word_separator)
                && let Some(end) = kept.rfind(folder_word_separator)
                && let Some(whole) = exact(&format!("{}…", &kept[..end])).filter(&keeps_match)
            {
                return Some(whole);
            }
            return Some(line);
        }
        // A single matched word can itself be wider than the picker.
        if let Some(matched) = folder_match(tail, query) {
            let start = tail
                .grapheme_indices(true)
                .take_while(|&(index, _)| index <= matched.start)
                .last()
                .map_or(0, |(index, _)| index);
            if let Some(line) = fit(&format!("…{}", &tail[start..]))
                .filter(|line| folder_match(text(line), query).is_some())
            {
                return Some(line);
            }
        }
    }
    match mode {
        FolderFit::Picker(_) => clip(leaf),
        _ => None,
    }
}

fn folder_match(label: &str, query: &str) -> Option<std::ops::Range<usize>> {
    if query.is_empty() {
        return None;
    }
    let start = label.to_ascii_lowercase().find(query)?;
    Some(start..start + query.len())
}

fn folder_match_words(label: &str, matched: std::ops::Range<usize>) -> std::ops::Range<usize> {
    let start = label[..matched.start]
        .rfind(folder_word_separator)
        .map_or(0, |index| {
            index + label[index..].chars().next().unwrap().len_utf8()
        });
    let end = label[matched.end..]
        .find(folder_word_separator)
        .map_or(label.len(), |index| matched.end + index);
    start..end
}

fn folder_word_separator(ch: char) -> bool {
    ch.is_whitespace() || ch == '/'
}

fn fit_folder_words<T>(prefix: &str, tail: &str, exact: &impl Fn(&str) -> Option<T>) -> Option<T> {
    let mut starts = vec![0];
    starts.extend(
        tail.match_indices(char::is_whitespace)
            .filter_map(|(index, space)| {
                let start = index + space.len();
                tail[start..]
                    .chars()
                    .next()
                    .filter(|ch| !ch.is_whitespace())
                    .map(|_| start)
            }),
    );
    fit_folder_tail(prefix, tail, &starts, exact)
}

fn fit_folder_tail<T>(
    prefix: &str,
    tail: &str,
    starts: &[usize],
    exact: &impl Fn(&str) -> Option<T>,
) -> Option<T> {
    let first =
        starts.partition_point(|&start| exact(&format!("{prefix}{}", &tail[start..])).is_none());
    exact(&format!("{prefix}{}", &tail[*starts.get(first)?..]))
}

fn account_header<'a>(name: &'a str, email: &'a str) -> (&'a str, Option<&'a str>) {
    let name = name.trim();
    if name.is_empty() || name.eq_ignore_ascii_case(email) {
        (email, None)
    } else {
        (name, (!email.is_empty()).then_some(email))
    }
}

fn reader_account(name: &str, email: &str) -> String {
    let (name, email) = account_header(name, email);
    present::display_safe(
        &email.map_or_else(|| name.to_owned(), |email| format!("{name} · {email}")),
    )
}

fn useful_header_email(email: &str, fitted: &str) -> bool {
    if fitted == email {
        return true;
    }
    let kept = fitted.strip_suffix('…').unwrap_or(fitted);
    kept.graphemes(true).take(5).count() == 5
        && (kept.graphemes(true).take(12).count() == 12
            || email.rsplit_once('@').is_some_and(|(local, _)| {
                !local.is_empty() && kept.starts_with(local) && kept.len() > local.len()
            }))
}

struct HeaderAccount {
    name: Option<SharedString>,
    email: Option<SharedString>,
    quiet: bool,
}

impl HeaderAccount {
    fn fit(
        account: (&str, &str),
        room: f32,
        gap: f32,
        fit: &impl Fn(&str, f32, FontWeight) -> Option<gpui::ShapedLine>,
        fit_email: &impl Fn(&str, f32) -> Option<gpui::ShapedLine>,
    ) -> Self {
        let (name, email) = account_header(account.0, account.1);
        let full = fit(name, room, FontWeight::SEMIBOLD).filter(|line| line.text == name);
        let quiet = full.is_none();
        let name = full.or_else(|| fit(name, room, FontWeight::NORMAL));
        let email = name
            .as_ref()
            .filter(|_| !quiet)
            .and_then(|line| fit_email(email?, room - f32::from(line.width).ceil() - gap));
        Self {
            name: name.map(|line| line.text),
            email: email.map(|line| line.text),
            quiet,
        }
    }

    fn render(self, theme: &Theme, gap: f32, [name_opacity, email_opacity]: [f32; 2]) -> gpui::Div {
        div()
            .flex_none()
            .flex()
            .items_baseline()
            .gap(px(gap))
            .children(self.name.map(|name| {
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .when(self.quiet, |label| label.text_color(rgb(theme.dimmed)))
                    .when(!self.quiet, |label| label.font_weight(FontWeight::SEMIBOLD))
                    .opacity(name_opacity)
                    .child(name)
            }))
            .children(self.email.map(|email| {
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_color(rgb(theme.dimmed))
                    .opacity(email_opacity)
                    .child(email)
            }))
    }
}

fn header(
    theme: &Theme,
    session: &Session,
    scope: (&str, Option<&str>),
    motion: &mut InboxMotion,
    now: Instant,
    (width, window): (f32, &Window),
    account_frame: AccountHeaderFrame<'_>,
) -> gpui::Div {
    const PAD: f32 = 16.;
    const FOLDER_GAP: f32 = 24.;
    const COUNT_GAP: f32 = 14.;
    const ACCOUNT_MIN: f32 = 88.;
    const DETAIL_MIN_WIDTH: f32 = 420.;

    let style = conversation_line_style(window, theme, px(theme.ui_px));
    let room = (width - 2. * PAD - FOLDER_GAP).max(0.);
    let fit = |text: &str, room: f32, weight| {
        clip_shaped(window, &style, text, room.floor(), weight, None)
            .filter(|line| f32::from(line.width).ceil() <= room)
    };
    let figures = tabular_style(window, theme, theme.ui_px);
    let count_text = |unread| format!("{} unread", grouped(unread));
    let count_width =
        |text: &str| line_px_with_style(window, &figures, text, FontWeight::NORMAL).ceil();
    let count = |unread: usize, room: f32| {
        let text = count_text(unread);
        let required = count_width(&text);
        div()
            .flex_none()
            .whitespace_nowrap()
            .text_color(rgb(if unread > 0 {
                theme.accent
            } else {
                theme.dimmed
            }))
            .font(figures.font())
            .when(required > room, |count| {
                count.text_size(px(theme.ui_px * room / required))
            })
            .child(text)
    };
    let folder_group = |(folder, label): (&str, Option<&str>),
                        unread: Option<usize>,
                        count_fade: Option<(Option<usize>, f32)>| {
        let drafts = label.is_none() && session.roles.is(FolderRole::Drafts, folder);
        let (old, shown) = count_fade.unwrap_or((None, 1.));
        let inbox = label.is_none() && session.roles.is(FolderRole::Inbox, folder);
        let measure = |unread| count_width(&count_text(unread));
        let count_room = (if inbox {
            inbox_count_room(count_width)
        } else {
            measure(888)
                .max(unread.map_or(0., measure))
                .max(old.map_or(0., measure))
        })
        .min(room);
        let count_space = if drafts {
            0.
        } else {
            (COUNT_GAP + count_room).min(room)
        };
        let name_room = (room - ACCOUNT_MIN - count_space).max(0.);
        let title = if session.all_inboxes {
            String::new()
        } else {
            label.map_or_else(
                || {
                    crate::model::virtual_folder_label(folder)
                        .map_or_else(|| session.roles.label(folder), str::to_owned)
                },
                present::display_safe,
            )
        };
        let name = if label.is_some() {
            fit(&title, name_room, FontWeight::SEMIBOLD)
        } else {
            fit_folder_path(
                &title,
                FolderFit::Header,
                |path| fit(path, name_room, FontWeight::SEMIBOLD),
                |line| &line.text,
            )
        };
        let name_width = name
            .as_ref()
            .map_or(0., |line| f32::from(line.width).ceil());
        let detail = label
            .map(|_| "Label".into())
            .or_else(|| session.folder_detail(folder))
            .and_then(|text| fit(&text, name_room - name_width - 6., FontWeight::NORMAL));
        let detail_space = detail
            .as_ref()
            .map_or(0., |line| 6. + f32::from(line.width).ceil());
        let group = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(COUNT_GAP))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_baseline()
                    .gap(px(6.))
                    .w(px(name_width + detail_space))
                    .overflow_hidden()
                    .children(name.map(|line| {
                        #[cfg(test)]
                        let text = line.text.clone();
                        let label = div()
                            .flex_none()
                            .whitespace_nowrap()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(line.text);
                        #[cfg(test)]
                        let label = label.when(inbox, |label| {
                            label.on_children_prepainted(move |bounds, _, _| {
                                tests::INBOX_LABEL_X.with_borrow_mut(|positions| {
                                    positions.push((bounds[0].left(), text.clone()));
                                });
                            })
                        });
                        label
                    }))
                    .children(detail.map(|line| {
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_color(rgb(theme.dimmed))
                            .child(line.text)
                    })),
            )
            .when(!drafts, |row| {
                row.child(
                    div()
                        .flex_none()
                        .relative()
                        .flex()
                        .when(!inbox, |count| count.justify_end())
                        .w(px(count_room))
                        .children(unread.map(|unread| count(unread, count_room).opacity(shown)))
                        .children(old.map(|old| {
                            count(old, count_room)
                                .absolute()
                                .when(inbox, |count| count.left_0())
                                .when(!inbox, |count| count.right_0())
                                .top_0()
                                .opacity(1. - shown)
                        })),
                )
            });
        (group, name_width + detail_space + count_space)
    };

    let (current, current_width) =
        folder_group(scope, motion.header_unread(), motion.unread_count(now));
    let label_header_opacity = motion.label_header_opacity(now);
    let fade = motion.folder_header();
    let leaving = fade
        .as_ref()
        .map(|fade| folder_group((&fade.folder, None), fade.unread, None));
    let old_width = leaving.as_ref().map_or(current_width, |(_, width)| *width);
    let (outgoing, incoming) = fade
        .as_ref()
        .map_or((0., label_header_opacity), |fade| fade.label_opacities(now));
    let fit_account = |account, folder_width| {
        HeaderAccount::fit(
            account,
            room - folder_width,
            COUNT_GAP,
            &fit,
            &|address, room| {
                if session.all_inboxes {
                    // The reader account is a composed name and address label.
                    fit(address, room, FontWeight::NORMAL)
                        .filter(|line| useful_header_email(address, &line.text))
                } else if width >= DETAIL_MIN_WIDTH {
                    clip_address(window, &style, address, room.floor(), theme.dimmed, 3)
                } else {
                    None
                }
            },
        )
    };
    let account_text = if session.all_inboxes {
        (
            all_inboxes::TITLE,
            account_frame.owner.as_deref().unwrap_or_default(),
        )
    } else {
        (
            session.account_name.as_str(),
            session.account_email.as_str(),
        )
    };
    let account = fit_account(account_text, current_width);
    // Each account fit shares its half of the fade with its folder. This
    // keeps both fits at their own widths and the right edge anchored.
    let (account, account_opacities) = if let Some(fade) = fade {
        let old = fit_account(account_text, old_width);
        let name_changes = old.name != account.name || old.quiet != account.quiet;
        let email_changes = name_changes || old.email != account.email;
        let (leaving, opacities) = fade.account_frame([name_changes, email_changes], now);
        (if leaving { old } else { account }, opacities)
    } else {
        (account, [1.; 2])
    };
    let (account_opacities, leaving_account) = match account_frame.fade {
        Some((Some(old), shown)) if old != account_text => (
            account_opacities.map(|value| value * shown),
            Some(fit_account(old, current_width).render(theme, COUNT_GAP, [1. - shown; 2])),
        ),
        Some((None, shown)) => (
            account_opacities.map(|value| value * motion::lerp(motion::ARRIVE_FROM, 1.0, shown)),
            None,
        ),
        _ => (account_opacities, None),
    };
    let folder_slot = |group: gpui::Div, width: f32| {
        div()
            .flex_none()
            .w(px(width))
            .overflow_hidden()
            .flex()
            .justify_end()
            .child(group)
    };

    div()
        .h(px(44.))
        .px(px(PAD))
        .flex()
        .items_center()
        .gap(px(FOLDER_GAP))
        .border_b(px(1.))
        .border_color(rgb(theme.border))
        .bg(rgb(theme.surface))
        .child(
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .flex()
                .child(account.render(theme, COUNT_GAP, account_opacities))
                .children(leaving_account.map(|old| old.absolute().left_0().top_0())),
        )
        .child(
            div()
                .flex_none()
                .w(px(current_width.max(old_width)))
                .relative()
                .overflow_hidden()
                .flex()
                .justify_end()
                .child(folder_slot(current, current_width).opacity(incoming))
                .children(leaving.map(|(old, width)| {
                    folder_slot(old, width)
                        .absolute()
                        .right_0()
                        .top_0()
                        .opacity(outgoing)
                })),
        )
}

/// Keep the Inbox name fixed. Six digits cover large mailboxes at the
/// normal size, and longer labels fit within the same room.
fn inbox_count_room(measure: impl FnOnce(&str) -> f32) -> f32 {
    measure("888,888 unread")
}

#[allow(clippy::too_many_arguments)]
fn thread_list(
    theme: &Theme,
    session: &Session,
    beside: bool,
    list_width: f32,
    scroll: UniformListScrollHandle,
    content: ListContent,
    cx: &mut Context<Inbox>,
) -> gpui::Stateful<gpui::Div> {
    let metrics = content.rows;
    let row_px = metrics.height;
    let mut pane = div()
        .id("thread-list")
        .flex()
        .flex_col()
        .min_h(px(0.))
        .min_w(px(0.))
        .overflow_hidden()
        .border_l(px(LIST_BORDER_PX))
        .border_color(rgb(theme.border));
    pane = if beside {
        pane.w(px(list_width)).flex_none()
    } else {
        pane.flex_1()
    };
    if let Some(search) = &session.search {
        let count = session.threads.len();
        pane = pane.child(search::feedback(theme, search, count, cx));
        return if count == 0 {
            pane.child(search::empty(search))
        } else if let Some((revision, cached)) = content.cached_results {
            pane.child(
                div()
                    .id(("cached-search-rows", revision))
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(cached),
            )
        } else {
            pane.child(search::rows(theme, count, scroll, cx))
        };
    }
    let leaving_banner = content.leaving_banner.map(|(banner, opacity)| {
        empty_state(theme, banner)
            .absolute()
            .inset_0()
            .opacity(opacity)
    });
    let leaving_rows = content.leaving.map(|(rows, opacity)| {
        leaving_list_rows(theme.clone(), rows, opacity, row_text_width(list_width), cx)
    });
    let folder_arriving = content.folder_arriving.unwrap_or(1.0);
    // Handle wheel input in capture, before the uniform list consumes the
    // event in bubble. The scroll handle and GPUI's normal delta stay live.
    let folder_wheel = (folder_arriving < 1.0).then(|| {
        use gpui::{DispatchPhase, HitboxBehavior, ScrollWheelEvent};

        let entity = cx.entity().downgrade();
        gpui::canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |_, hitbox, window, _| {
                window.on_mouse_event(move |_: &ScrollWheelEvent, phase, window, app| {
                    if phase == DispatchPhase::Capture && hitbox.should_handle_scroll(window) {
                        let _ = entity.update(app, |inbox, cx| {
                            inbox.motion.settle_folder_switch();
                            cx.notify();
                        });
                    }
                });
            },
        )
        .absolute()
        .inset_0()
    });
    // The outgoing folder is paint only. A click reveals the new rows.
    let leaving_shield = (folder_arriving == 0.0).then(|| {
        div()
            .id("leaving-folder")
            .absolute()
            .inset_0()
            .block_mouse_except_scroll()
            .on_any_mouse_down(cx.listener(|inbox, _, _, cx| {
                inbox.motion.settle_folder_switch();
                cx.notify();
                cx.stop_propagation();
            }))
    });
    pane = pane.relative().children(folder_wheel);
    if session.threads.is_empty() {
        return pane
            .children(content.banner.map(|(mut banner, opacity)| {
                let actions = content.legacy_account_actions.map(|focus| {
                    banner.hint.clear();
                    settings::legacy_account_actions(theme, focus, cx)
                });
                empty_state(theme, banner)
                    .children(actions)
                    .opacity(opacity)
            }))
            .children(leaving_banner)
            .children(leaving_rows)
            .children(leaving_shield);
    }

    let entity = cx.entity();
    let theme_for_rows = theme.clone();
    let rows = fixed_inbox_rows(
        "thread-rows",
        session.threads.len(),
        row_px,
        move |range, window, app| {
            entity.update(app, |inbox, cx| {
                let count = inbox.session.threads.len();
                let range = range.start.min(count)..range.end.min(count);
                // Register the laid-out range even under the departing rows.
                // A wheel can reveal this viewport before the fade ends.
                inbox.session.need_rows(Some(range.clone()));
                if folder_arriving > 0.0 && inbox.session.has_fetch() {
                    cx.defer_in(window, |inbox, _, cx| inbox.issue_fetch(cx));
                }
                if range.is_empty() {
                    return Vec::new();
                }
                let highlighted = inbox.session.highlighted();
                let text_width = row_text_width(list_width);
                let date_slot = inbox.session.all_inboxes.then(|| {
                    let now = now_unix();
                    let style = conversation_line_style(
                        window,
                        &theme_for_rows,
                        px(theme_for_rows.ui_px - 1.),
                    );
                    // Departing rows still draw the same date column while
                    // they are held by the picker or fading out.
                    let departing = inbox
                        .motion
                        .list
                        .iter()
                        .flat_map(ListShift::ghosts)
                        .map(|ghost| &ghost.row.row);
                    let measured = inbox
                        .session
                        .threads
                        .iter()
                        .chain(departing)
                        .map(|row| thread_date(row, now))
                        .collect::<HashSet<_>>()
                        .iter()
                        .map(|date| {
                            line_px_with_style(window, &style, date, FontWeight::NORMAL).ceil()
                        })
                        .fold(0., f32::max);
                    inbox.row_widths.keep_date_slot(list_width, measured)
                });
                let frame_now = inbox.frame_now;
                let now = inbox
                    .motion
                    .list
                    .as_ref()
                    .map_or(frame_now, |shift| shift.paint_time(frame_now));
                let offset = inbox.list_offset();
                let viewport = inbox.list_viewport().unwrap_or(0.0);
                let last = count - 1;
                let bar_dx = unread_bar_dx(inbox.motion.pane_entry(Pane::List, frame_now).dx);
                let capture = inbox.motion.motion.enabled();
                let mut painted = Vec::new();
                let ids = inbox.session.threads.iter().map(|row| row.id.as_str());
                inbox.row_widths.keep_drawn(range.clone(), ids);
                let visible = range.clone();
                let last_visible = visible.end - 1;
                let mut sliders = Vec::new();
                let mut revealed_ink = Vec::new();
                let scale = window.scale_factor();
                let slot_top = |index: usize| index as f32 * row_px;
                let anchor = slot_top(last_visible);
                if let Some(shift) = inbox.motion.list.as_mut() {
                    shift.begin_frame(now);
                }
                let mut batch_layers = inbox
                    .motion
                    .list
                    .as_ref()
                    .filter(|shift| shift.batch_arrivals() || shift.layers_departures(now))
                    .map(|shift| {
                        BatchLayers::for_frame(
                            &inbox.session.threads,
                            visible.clone(),
                            shift,
                            (offset, viewport),
                            now,
                            (scale, metrics),
                        )
                    });
                let batch_motion = batch_layers.is_some();
                let leaving_selection = inbox
                    .motion
                    .leaving_selection(frame_now)
                    .map(|(id, fill)| (id.to_owned(), fill));
                let selection_fill =
                    |id: &str, selected, shift: Option<&ListShift<ThreadGhost>>| {
                        if selected {
                            shift.map_or(1.0, |shift| shift.cursor_fill(now))
                        } else {
                            shift
                                .and_then(|shift| shift.restored_mark_fill(id, now))
                                .or_else(|| {
                                    leaving_selection
                                        .as_ref()
                                        .filter(|(old, _)| old == id)
                                        .map(|(_, fill)| *fill)
                                })
                                .unwrap_or(0.0)
                        }
                    };
                let rows: Vec<_> = range
                    .map(|index| {
                        let row = inbox.session.threads[index].clone();
                        let frame = inbox.row_widths.frame(
                            &row.id,
                            &row.subject,
                            (
                                row.unread,
                                row.starred,
                                (row.not_on_server, row.server_save_failed),
                            ),
                            |unread| line_px(window, &row.subject, row_weight(unread)),
                            frame_now,
                            true,
                        );
                        let previous_labels =
                            inbox
                                .row_widths
                                .labels_frame(&row.id, &row.labels, frame_now);
                        let selected = highlighted.contains(&row.id);
                        let shift = inbox.motion.list.as_ref();
                        let fill = selection_fill(&row.id, selected, shift);
                        let regroup = inbox
                            .regroup_selection
                            .as_ref()
                            .filter(|fade| selected && fade.selected == row.id);
                        let mut look = RowLook {
                            content_only: regroup.is_some(),
                            selected: selected && fill == 1.0,
                            fading: (!selected || fill < 1.0)
                                .then_some(fill)
                                .filter(|&fill| fill > 0.0),
                            ghost: false,
                            bar_dx,
                            date_slot,
                            frame,
                            previous_labels,
                            label_scope: inbox.session.list_label.clone(),
                            unread_note: inbox.session.agent_notes.unread.contains(&row.id),
                            attachment_alpha: inbox.row_widths.attachment_alpha(
                                &row.id,
                                row.has_attachment,
                                frame_now,
                                true,
                            ),
                            rows: metrics,
                        };
                        let top = index as f32 * row_px + offset;
                        let waits = inbox
                            .motion
                            .list
                            .as_ref()
                            .is_some_and(|shift| shift.waits_for_slot(&row.id));
                        let (moving, ghosts, mut overflow, batch) = if let Some(shift) =
                            inbox.motion.list.as_mut()
                        {
                            let below = inbox.session.threads[index + 1..]
                                .iter()
                                .enumerate()
                                .map(|(i, next)| (next.id.as_str(), top + (i + 1) as f32 * row_px));
                            let mut moving =
                                if let Some(layers) = batch_layers.as_mut().filter(|_| waits) {
                                    layers.row(shift, &row.id, (top, slot_top(index)), now)
                                } else {
                                    shift.row(&row.id, top, row_px, below, now)
                                };
                            moving.dy = motion::snap(moving.dy, scale);
                            if moving.opacity > 0.0
                                && let Some(layers) = batch_layers.as_mut()
                            {
                                layers.cover_ink(slot_top(index) + moving.dy);
                            }
                            let reach = if index == last { f32::INFINITY } else { row_px };
                            // Ghosts are kept in content pixels, so they scroll.
                            let ghosts = if batch_motion {
                                Vec::new()
                            } else {
                                shift.ghosts_for_slot(
                                    slot_top(index),
                                    reach,
                                    index == visible.start,
                                    now,
                                )
                            };
                            // GPUI only asks for in-view slots. Paint rows still
                            // moving across an edge from the nearest drawn slot.
                            let extra = shift.overscan(row_px);
                            let above = (index == visible.start)
                                .then(|| visible.start.saturating_sub(extra)..visible.start);
                            let below = (index + 1 == visible.end)
                                .then(|| visible.end..visible.end.saturating_add(extra).min(count));
                            let overflow = above
                                .into_iter()
                                .chain(below)
                                .flatten()
                                .filter_map(|outside| {
                                    let row = &inbox.session.threads[outside];
                                    let slot = outside as f32 * row_px + offset;
                                    let painted = shift
                                        .visible_overflow(&row.id, slot, row_px, viewport, now)?;
                                    let dy = if batch_motion {
                                        slot_top(outside) - anchor
                                            + motion::snap(painted - slot, scale)
                                    } else {
                                        motion::snap(painted - top, scale)
                                    };
                                    let selected = highlighted.contains(&row.id);
                                    let fill = selection_fill(&row.id, selected, Some(shift));
                                    let look = RowLook {
                                        content_only: false,
                                        selected: selected && fill == 1.0,
                                        fading: (!selected || fill < 1.0)
                                            .then_some(fill)
                                            .filter(|&fill| fill > 0.0),
                                        ghost: false,
                                        bar_dx,
                                        date_slot,
                                        frame: still_frame(row, window),
                                        previous_labels: None,
                                        label_scope: inbox.session.list_label.clone(),
                                        unread_note: inbox
                                            .session
                                            .agent_notes
                                            .unread
                                            .contains(&row.id),
                                        attachment_alpha: inbox.row_widths.attachment_alpha(
                                            &row.id,
                                            row.has_attachment,
                                            frame_now,
                                            false,
                                        ),
                                        rows: metrics,
                                    };
                                    Some(overflow_row_layer(
                                        dy,
                                        shift.slid_in_opacity(&row.id, now),
                                        row_px,
                                        thread_row(
                                            &theme_for_rows,
                                            row,
                                            outside,
                                            &look,
                                            text_width,
                                            window,
                                            cx,
                                        ),
                                    ))
                                })
                                .collect::<Vec<_>>();
                            (moving, ghosts, overflow, shift.has_batch_ghosts())
                        } else {
                            (RowMotion::STILL, Vec::new(), Vec::new(), false)
                        };
                        let batch_arrival = waits
                            && moving.opacity < 1.0
                            && inbox
                                .motion
                                .list
                                .as_ref()
                                .is_some_and(|shift| shift.in_place_arrival(&row.id));
                        look.content_only |= batch_arrival;
                        let element = (folder_arriving > 0.0).then(|| {
                            thread_row(&theme_for_rows, &row, index, &look, text_width, window, cx)
                        });
                        let ink_above_slider = batch_arrival
                            && moving.opacity > 0.0
                            && inbox
                                .motion
                                .list
                                .as_ref()
                                .is_some_and(|shift| shift.waits_for_ink(&row.id));
                        if capture {
                            painted.push(LeavingRow {
                                row,
                                index,
                                look: RowLook {
                                    content_only: regroup.is_some(),
                                    ..look
                                },
                                top,
                                motion: moving,
                            });
                        }
                        // Keep the incoming list's slots and scroll handle
                        // live during the fade-out. Only their snapshot data
                        // is needed if a second folder read lands before paint.
                        let Some(element) = element else {
                            return div().h(px(row_px)).w_full().into_any_element();
                        };
                        if regroup.is_none()
                            && moving == RowMotion::STILL
                            && ghosts.is_empty()
                            && overflow.is_empty()
                            && (index != last_visible
                                || (sliders.is_empty()
                                    && batch_layers
                                        .as_ref()
                                        .is_none_or(|layers| layers.ink.is_empty())
                                    && revealed_ink.is_empty()))
                        {
                            return element;
                        }
                        let ghosts: Vec<_> = ghosts
                            .into_iter()
                            .map(|ghost| {
                                ghost_row(
                                    &theme_for_rows,
                                    ghost,
                                    text_width,
                                    (bar_dx, inbox.session.list_label.clone(), date_slot, metrics),
                                    GhostLayer::Row { cover: batch },
                                    window,
                                    cx,
                                )
                            })
                            .collect();
                        let slider_slot = batch_slider_slot(
                            last_visible,
                            batch_motion && regroup.is_none(),
                            moving,
                        );
                        let layer = if let Some(regroup) = regroup {
                            let progress = regroup.fade.progress(frame_now);
                            let previous = &regroup.previous;
                            let old_look = RowLook {
                                content_only: true,
                                selected: true,
                                fading: None,
                                ghost: true,
                                bar_dx,
                                date_slot,
                                frame: still_frame(previous, window),
                                previous_labels: None,
                                label_scope: inbox.session.list_label.clone(),
                                unread_note: inbox
                                    .session
                                    .agent_notes
                                    .unread
                                    .contains(&previous.id),
                                attachment_alpha: 1.0,
                                rows: metrics,
                            };
                            slot_layer(0.0, 1.0, row_px)
                                .bg(rgb(theme_for_rows.selection))
                                .child(slot_layer(0.0, 1.0 - progress, row_px).child(thread_row(
                                    &theme_for_rows,
                                    previous,
                                    index,
                                    &old_look,
                                    text_width,
                                    window,
                                    cx,
                                )))
                                .child(slot_layer(0.0, progress, row_px).child(element))
                        } else if batch_arrival {
                            let element = if ink_above_slider {
                                revealed_ink.push(revealed_row_ink(
                                    slot_top(index) - anchor,
                                    moving.opacity,
                                    metrics,
                                    element,
                                ));
                                None
                            } else {
                                Some(element)
                            };
                            batch_arrival_layer(
                                &theme_for_rows,
                                moving.opacity,
                                fill,
                                row_px,
                                element,
                            )
                        } else {
                            moving_row_layer(
                                (index as f32 - slider_slot.unwrap_or(index) as f32) * row_px,
                                moving,
                                (
                                    look.selected.then_some(theme_for_rows.selection),
                                    batch.then_some(theme_for_rows.background),
                                ),
                                row_px,
                                element,
                                window,
                            )
                        };
                        let layer = if slider_slot.is_some() {
                            sliders.push(layer.block_mouse_except_scroll());
                            None
                        } else {
                            (batch_arrival || moving.opacity > 0.0 || regroup.is_some())
                                .then_some(layer)
                        };
                        if batch_motion {
                            sliders.append(&mut overflow);
                        }
                        div()
                            .id(gpui::ElementId::named_usize("thread-slot", index))
                            .relative()
                            .h(px(row_px))
                            .w_full()
                            .children(ghosts)
                            .map(|slot| {
                                if regroup.is_some() {
                                    slot.children(overflow).children(layer)
                                } else {
                                    slot.children(layer).children(overflow)
                                }
                            })
                            .when(index == last_visible, |slot| {
                                // Use only ghost ink that survived every row's
                                // handoff, then paint live sliders over its fill.
                                let slot = slot.children(
                                    batch_layers
                                        .iter()
                                        .flat_map(BatchLayers::departure_bands)
                                        .map(|(top, opacity)| {
                                            slot_layer(top - anchor, opacity, row_px)
                                                .bg(rgb(theme_for_rows.selection))
                                        }),
                                );
                                let ink = batch_layers.iter_mut().flat_map(|layers| {
                                    let slides = &layers.slides;
                                    layers.ink.drain(..).map(move |(ghost, top, alpha)| {
                                        let over_slider = slides.iter().any(|slide| {
                                            overlaps_row_text(
                                                slide.painted,
                                                slide.painted,
                                                top,
                                                metrics,
                                            )
                                        });
                                        (ghost, top, alpha, over_slider)
                                    })
                                });
                                slot.children(std::mem::take(&mut sliders))
                                    .children(ink.map(|(ghost, top, alpha, over_slider)| {
                                        ghost_row(
                                            &theme_for_rows,
                                            (ghost, top - anchor, alpha),
                                            text_width,
                                            (
                                                bar_dx,
                                                inbox.session.list_label.clone(),
                                                date_slot,
                                                metrics,
                                            ),
                                            GhostLayer::Ink { over_slider },
                                            window,
                                            cx,
                                        )
                                    }))
                                    .children(std::mem::take(&mut revealed_ink))
                            })
                            .into_any_element()
                    })
                    .collect();
                if capture {
                    inbox.painted_list_rows = painted;
                }
                // A row that turned read, unread or starred this frame
                // needs the next one; render keeps asking while it moves.
                if inbox.row_widths.running(frame_now) {
                    window.request_animation_frame();
                }
                rows
            })
        },
    )
    .flex_1()
    .min_h(px(0.))
    .opacity(content.landing_opacity.unwrap_or(1.0))
    .track_scroll(scroll);
    pane.child(rows.opacity(folder_arriving))
        .children(leaving_banner)
        .children(leaving_rows)
        .children(leaving_shield)
}

/// The last slot paints the moving batch rows over every arrival's fill.
fn batch_slider_slot(last_visible: usize, batch: bool, row: RowMotion) -> Option<usize> {
    (batch && row.dy != 0.0).then_some(last_visible)
}

struct BatchSlider {
    slot: f32,
    start: f32,
    painted: f32,
    rows: Rows,
}

impl BatchSlider {
    fn remaining_distance(&self, top: f32) -> f32 {
        let first = self.painted.min(self.slot);
        let last = self.painted.max(self.slot);
        (top - top.clamp(first, last)).abs()
    }

    /// Once the slider has passed a departure, its ink stays covered.
    fn has_covered(&self, top: f32) -> bool {
        overlaps_ink(
            self.start.min(self.painted),
            self.start.max(self.painted),
            top,
            self.rows,
        )
    }

    /// Includes the rest of its sweep, so an arrival cannot start fading
    /// in between two sliders and then lose its ink when the next comes.
    fn crosses(&self, top: f32) -> bool {
        let first = self.painted.min(self.slot);
        let last = self.painted.max(self.slot);
        overlaps_row_text(first, last, top, self.rows)
    }
}

/// Only the centered ink band of the slot (its unread bar's height)
/// contains ink.
fn overlaps_row_text(first: f32, last: f32, slot: f32, rows: Rows) -> bool {
    let inset = rows.ink_inset();
    first < slot + rows.height - inset && last + rows.height > slot + inset
}

fn overlaps_ink(first: f32, last: f32, slot: f32, rows: Rows) -> bool {
    first < slot + rows.ink && last + rows.ink > slot
}

struct BatchLayers<R> {
    slides: Vec<BatchSlider>,
    ink: Vec<(R, f32, f32)>,
    rows: Rows,
}

impl BatchLayers<ThreadGhost> {
    fn for_frame(
        threads: &[ThreadRow],
        visible: std::ops::Range<usize>,
        shift: &ListShift<ThreadGhost>,
        (offset, viewport): (f32, f32),
        now: Instant,
        (scale, rows): (f32, Rows),
    ) -> Self {
        let row_px = rows.height;
        let extra = shift.overscan(row_px);
        let slides: Vec<_> = (visible.start.saturating_sub(extra)
            ..visible.end.saturating_add(extra).min(threads.len()))
            .filter_map(|index| {
                let slot = index as f32 * row_px;
                let (start, dy) = shift.slide_offsets(&threads[index].id, slot + offset, now);
                let start = slot + motion::snap(start, scale);
                let painted = slot + motion::snap(dy, scale);
                (start != slot || painted != slot).then_some(BatchSlider {
                    slot,
                    start,
                    painted,
                    rows,
                })
            })
            .collect();
        let anchor = visible.end.saturating_sub(1) as f32 * row_px;
        let ink: Vec<_> = shift
            .ghosts()
            .iter()
            .filter_map(|ghost| {
                let alpha = ghost.ink_opacity(now);
                let top = anchor + motion::snap(ghost.top - anchor, scale);
                (alpha > 0.0
                    && top + offset < viewport
                    && top + offset + row_px > 0.0
                    && !slides.iter().any(|slide| slide.has_covered(top)))
                .then(|| (ghost.row.clone(), top, alpha))
            })
            .collect();
        Self { slides, ink, rows }
    }

    fn departure_bands(&self) -> impl Iterator<Item = (f32, f32)> {
        self.ink
            .iter()
            .filter(|(ghost, _, _)| ghost.selected)
            .map(|(_, top, alpha)| (*top, *alpha))
    }
}

impl<R: Clone> BatchLayers<R> {
    fn cover_ink(&mut self, painted: f32) {
        self.ink
            .retain(|&(_, top, _)| !overlaps_ink(painted, painted, top, self.rows));
    }

    fn row(
        &mut self,
        shift: &mut ListShift<R>,
        id: &str,
        (top, slot): (f32, f32),
        now: Instant,
    ) -> RowMotion {
        let rows = self.rows;
        let early = shift.waits_for_ink(id);
        let room = if early {
            self.slides
                .iter()
                .map(|slide| slide.remaining_distance(slot))
                .fold(rows.height, f32::min)
        } else {
            rows.height
        };
        let covered = (if early {
            room <= rows.ink
        } else {
            self.slides.iter().any(|slide| slide.crosses(slot))
        }) || self
            .ink
            .iter()
            .any(|&(_, top, alpha)| alpha > 0.5 && overlaps_row_text(top, top, slot, rows));
        let mut row = shift.batch_row(id, top, covered, now);
        if early && shift.in_place_arrival(id) {
            // Ink fits before the whole slot opens. Let it build contrast
            // as the normal spacing returns.
            let open = ((room - rows.ink) / (rows.height - rows.ink)).clamp(0.0, 1.0);
            row.opacity *= open;
        }
        if row.opacity > 0.0 {
            // Live ink takes over from departures at its painted position.
            self.cover_ink(slot + row.dy);
        }
        row
    }
}

/// GPUI asks for one row during layout and again during prepaint to find the
/// list's row height. Its width is set by the pane, and the height is fixed.
/// A single slot builds its contents in prepaint so both measurement passes
/// can skip the row tree. A viewport that draws one row still builds it.
fn fixed_inbox_rows(
    id: &'static str,
    count: usize,
    height: f32,
    render: impl Fn(std::ops::Range<usize>, &mut Window, &mut gpui::App) -> Vec<gpui::AnyElement>
    + Clone
    + 'static,
) -> gpui::UniformList {
    uniform_list(id, count, move |range, window, app| {
        if range.len() != 1 {
            return render(range, window, app);
        }
        let render = render.clone();
        vec![
            gpui::canvas(
                move |bounds, window, app| {
                    let mut row = render(range, window, app).pop()?;
                    let space = bounds.size.map(AvailableSpace::Definite);
                    row.prepaint_as_root(bounds.origin, space, window, app);
                    Some(row)
                },
                |_, row, window, app| {
                    if let Some(mut row) = row {
                        row.paint(window, app);
                    }
                },
            )
            .h(px(height))
            .w_full()
            .into_any_element(),
        ]
    })
}

/// Shape the leaving rows during list prepaint, where the same font and
/// text size are inherited as in the uniform list.
fn leaving_list_rows(
    theme: Theme,
    rows: Arc<[LeavingRow]>,
    opacity: f32,
    text_width: f32,
    cx: &Context<Inbox>,
) -> gpui::Canvas<gpui::AnyElement> {
    let entity = cx.entity();
    gpui::canvas(
        move |bounds, window, app| {
            let mut layer = entity.update(app, |_, cx| {
                div()
                    .size_full()
                    .relative()
                    .opacity(opacity)
                    .children(rows.iter().filter_map(|frame| {
                        let top = frame.top + frame.motion.dy;
                        let height = frame
                            .motion
                            .visible_height(frame.look.rows.height, window.scale_factor());
                        if top >= f32::from(bounds.size.height) || top + height <= 0.0 {
                            return None;
                        }
                        let look = RowLook {
                            ghost: true,
                            ..frame.look.clone()
                        };
                        let element = thread_row(
                            &theme,
                            &frame.row,
                            frame.index,
                            &look,
                            text_width,
                            window,
                            cx,
                        );
                        Some(moving_row_layer(
                            frame.top,
                            frame.motion,
                            (look.selected.then_some(theme.selection), None),
                            look.rows.height,
                            element,
                            window,
                        ))
                    }))
                    .into_any_element()
            });
            layer.layout_as_root(
                size(
                    AvailableSpace::Definite(bounds.size.width),
                    AvailableSpace::Definite(bounds.size.height),
                ),
                window,
                app,
            );
            layer.prepaint_at(bounds.origin, window, app);
            layer
        },
        |_, mut layer, window, app| layer.paint(window, app),
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// The list's width beside the conversation in a window `width` wide.
fn list_width(width: f32, split: f32) -> f32 {
    (width * split).clamp(280.0, (width - 400.0).max(280.0))
}

/// The width of a row's text in a list `list_width` wide: less the
/// border, the unread bar and the row's padding.
fn row_text_width(list_width: f32) -> f32 {
    (list_width - LIST_BORDER_PX - 3.0 - 24.0).max(48.0)
}

/// One layer of a row slot while the list animates: a row `height` tall
/// drawn `dy` from its slot.
fn slot_layer(dy: f32, opacity: f32, height: f32) -> gpui::Div {
    div()
        .absolute()
        .top(px(dy))
        .left(px(0.))
        .right(px(0.))
        .h(px(height))
        .opacity(opacity)
}

fn overflow_row_layer(dy: f32, opacity: f32, height: f32, row: gpui::AnyElement) -> gpui::Div {
    slot_layer(dy, opacity, height)
        .block_mouse_except_scroll()
        .child(row)
}

fn revealed_row_ink(dy: f32, opacity: f32, rows: Rows, row: gpui::AnyElement) -> gpui::Div {
    slot_layer(dy + rows.ink_inset(), 1.0, rows.height)
        .h(px(rows.ink))
        .overflow_hidden()
        .block_mouse_except_scroll()
        .child(slot_layer(-rows.ink_inset(), opacity, rows.height).child(row))
}

fn moving_row_layer(
    top: f32,
    motion: RowMotion,
    (selection, cover): (Option<u32>, Option<u32>),
    height: f32,
    element: gpui::AnyElement,
    window: &Window,
) -> gpui::Div {
    if motion.reveal.is_none() {
        return fading_row_layer(top + motion.dy, motion.opacity, cover, height, element);
    }
    // The selected slot is highlighted as soon as it opens. Its content
    // fades in on top while the rows below slide down.
    let shown = motion.visible_height(height, window.scale_factor());
    slot_layer(top + motion.dy, 1.0, height)
        .h(px(shown))
        .overflow_hidden()
        .when_some(selection.or(cover), |layer, fill| layer.bg(rgb(fill)))
        .child(slot_layer(0.0, motion.opacity, height).child(element))
}

/// A fading row can cover older ink with the list background while only
/// its own content fades. An opaque thread row already paints its background.
fn fading_row_layer(
    top: f32,
    opacity: f32,
    cover: Option<u32>,
    height: f32,
    element: gpui::AnyElement,
) -> gpui::Div {
    if let Some(fill) = cover.filter(|_| opacity < 1.0) {
        slot_layer(top, 1.0, height)
            .bg(rgb(fill))
            .child(slot_layer(0.0, opacity, height).child(element))
    } else {
        slot_layer(top, opacity, height).child(element)
    }
}

/// Fade the text and its selection fill together inside the restored slot.
fn batch_arrival_layer(
    theme: &Theme,
    opacity: f32,
    fill: f32,
    height: f32,
    element: Option<gpui::AnyElement>,
) -> gpui::Div {
    let selection = rgb(theme.selection);
    let fill = fill * opacity;
    slot_layer(0.0, 1.0, height)
        .bg(rgb(theme.background))
        .overflow_hidden()
        .when(fill > 0.0, |layer| {
            layer.child(slot_layer(0.0, fill, height).bg(selection))
        })
        // Opacity does not affect hit testing in GPUI.
        .children(
            element
                .filter(|_| opacity > 0.0)
                .map(|element| slot_layer(0.0, opacity, height).child(element)),
        )
}

enum GhostLayer {
    Row { cover: bool },
    Ink { over_slider: bool },
}

/// Paint a row that left, at its last position and with no input handlers.
fn ghost_row(
    theme: &Theme,
    (ThreadGhost { row, selected }, top, opacity): (ThreadGhost, f32, f32),
    text_width: f32,
    (bar_dx, label_scope, date_slot, rows): (f32, Option<String>, Option<f32>, Rows),
    layer: GhostLayer,
    window: &Window,
    cx: &mut Context<Inbox>,
) -> gpui::AnyElement {
    // A slider can cover the selection fill under part of the ghost.
    // Keep its snippet color and use the same tone for the subject.
    let ink_theme =
        (selected && matches!(layer, GhostLayer::Ink { over_slider: true })).then(|| {
            let mut ink = theme.clone();
            ink.on_selection = theme.on_selection_dim;
            ink
        });
    let look = RowLook {
        content_only: matches!(layer, GhostLayer::Ink { .. }),
        selected,
        fading: None,
        ghost: true,
        bar_dx,
        date_slot,
        frame: still_frame(&row, window),
        previous_labels: None,
        label_scope,
        unread_note: false,
        attachment_alpha: 1.0,
        rows,
    };
    fading_row_layer(
        motion::snap(top, window.scale_factor()),
        opacity,
        matches!(layer, GhostLayer::Row { cover: true }).then_some(theme.background),
        rows.height,
        thread_row(
            ink_theme.as_ref().unwrap_or(theme),
            &row,
            0,
            &look,
            text_width,
            window,
            cx,
        ),
    )
    .into_any_element()
}

/// A row drawn as it is, with nothing moving: a row that left the list,
/// or one shaped ahead of time.
fn still_frame(row: &ThreadRow, window: &Window) -> RowFrame {
    let natural = line_px(window, &row.subject, row_weight(row.unread));
    RowFrame::still(
        natural,
        row.unread,
        row.starred,
        (row.not_on_server, row.server_save_failed),
    )
}

/// The cursors, folder and search state before a key ([`Inbox::before_step`]).
struct StepBefore {
    message: usize,
    thread: Option<String>,
    folder: String,
    label: Option<String>,
    pane: Pane,
    searching: bool,
    search_editing: bool,
    search_generation: u64,
    overlay: Overlay,
    settings_page: Option<crate::model::settings::Page>,
}

/// How a thread row is drawn.
#[derive(Clone)]
struct RowLook {
    content_only: bool,
    selected: bool,
    /// The selection just left this row: how much of its highlight shows.
    fading: Option<f32>,
    /// A row that left the list, fading where it was. Not clickable.
    ghost: bool,
    /// How far right of its place the unread bar is drawn ([`unread_bar_dx`]).
    bar_dx: f32,
    date_slot: Option<f32>,
    /// Its weight, star and subject box this frame.
    frame: RowFrame,
    previous_labels: Option<(Vec<String>, f32)>,
    label_scope: Option<String>,
    unread_note: bool,
    attachment_alpha: f32,
    /// The row's height and the spacing of its lines this frame.
    rows: Rows,
}

/// The list's left border, which the unread bars sit just inside.
const LIST_BORDER_PX: f32 = 2.0;

/// A list sliding in from the left by `pane_dx` (negative) would carry the
/// unread bars at its left edge outside the window until the last frames
/// of the slide, so they would pop in at full colour. They are drawn at
/// the window's edge instead until the list brings them past it: this is
/// how far right of their place that is.
fn unread_bar_dx(pane_dx: f32) -> f32 {
    (-(pane_dx.round() + LIST_BORDER_PX)).max(0.0)
}

fn thread_row(
    theme: &Theme,
    row: &ThreadRow,
    index: usize,
    look: &RowLook,
    text_width: f32,
    window: &Window,
    cx: &mut Context<Inbox>,
) -> gpui::AnyElement {
    let selected = look.selected;
    let frame = look.frame;
    let id = row.id.clone();
    let element_id = if look.ghost {
        gpui::ElementId::Name(format!("ghost-{}", row.id).into())
    } else {
        gpui::ElementId::named_usize("thread", index)
    };
    let background = match look.fading {
        _ if selected => theme.selection,
        Some(left) => motion::mix(theme.background, theme.selection, left),
        None => theme.background,
    };
    div()
        .id(element_id)
        .relative()
        .h(px(look.rows.height))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .when(!look.content_only, |row| row.bg(rgb(background)))
        .text_color(rgb(if selected {
            theme.on_selection
        } else {
            theme.foreground
        }))
        .when(!look.ghost, |row| {
            row.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |inbox, _, window, cx| {
                    window.focus(&inbox.focus);
                    inbox.select_thread(id.clone(), cx);
                    cx.notify();
                }),
            )
        })
        // Shorter than the row, so bars on adjacent unread rows stay apart.
        // A read row keeps the gap but no fill, so a selected row's
        // highlight shows through it.
        .child(
            div()
                .w(px(3.))
                .h(px(look.rows.ink))
                .rounded_r_sm()
                .when(look.bar_dx > 0.0, |bar| {
                    bar.relative().left(px(look.bar_dx))
                })
                .when(frame.unread > 0.0, |bar| {
                    bar.bg(rgb(theme.accent)).opacity(frame.unread)
                }),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .h_full()
                .px(px(12.))
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(look.rows.gap))
                .child(thread_line_one(
                    theme,
                    row,
                    (frame, background),
                    selected,
                    text_width,
                    look,
                    window,
                ))
                .child(thread_line_two(
                    theme,
                    row,
                    (frame, background),
                    selected,
                    text_width,
                    window,
                )),
        )
        .into_any_element()
}

const THREAD_LINE_GAP: f32 = 8.0;
/// The room the attachment mark takes: what this glyph would. The mark
/// itself is a drawn paperclip, so it never looks like the reader's copy
/// button (two sheets) and needs no font to have the glyph.
const THREAD_ATTACHMENT_MARK: &str = "⧉";

/// A paperclip, drawn in `color` and centred in a `width`-wide slot of the
/// line.
fn attachment_mark(color: u32, width: f32) -> impl IntoElement {
    gpui::canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            // A clip in an 8 × 14 box: the inner leg, a bend over the
            // top, the long right leg, a bend under the bottom, and the
            // outer leg back up. It leans 40°, as paperclips are drawn,
            // and the leaning box fits the slot.
            let (sin, cos) = 40f32.to_radians().sin_cos();
            let unit = (f32::from(bounds.size.width) / (8. * cos + 14. * sin))
                .min(f32::from(bounds.size.height) / (8. * sin + 14. * cos));
            let center = bounds.center();
            let at = |x: f32, y: f32| {
                let (x, y) = ((x - 4.) * unit, (y - 7.) * unit);
                center + gpui::point(px(x * cos - y * sin), px(x * sin + y * cos))
            };
            let mut path = gpui::PathBuilder::stroke(px((1.2 * unit).max(1.)));
            path.move_to(at(2.5, 10.));
            path.line_to(at(2.5, 3.5));
            path.arc_to(
                gpui::point(px(1.75 * unit), px(1.75 * unit)),
                px(0.),
                false,
                true,
                at(6., 3.5),
            );
            path.line_to(at(6., 11.));
            path.arc_to(
                gpui::point(px(2.5 * unit), px(2.5 * unit)),
                px(0.),
                false,
                true,
                at(1., 11.),
            );
            path.line_to(at(1., 4.));
            if let Ok(path) = path.build() {
                window.paint_path(path, gpui::rgb(color));
            }
        },
    )
    .w(px(width.max(0.)))
    .h(px(15.))
}
const DRAFT_MARKER_SIZE: f32 = 7.0;
const DRAFT_MARKER_GAP: f32 = 6.0;

fn thread_date(row: &ThreadRow, now: i64) -> String {
    row.wake_at.map_or_else(
        || present::relative_date(now, row.date_unix),
        |wake_at| crate::model::snooze::wake_time(now, wake_at),
    )
}

fn thread_line_one(
    theme: &Theme,
    row: &ThreadRow,
    (frame, background): (RowFrame, u32),
    selected: bool,
    text_width: f32,
    look: &RowLook,
    window: &Window,
) -> gpui::Div {
    let dim = if selected {
        theme.on_selection
    } else {
        theme.dimmed
    };
    let count = (row.message_count > 1).then(|| row.message_count.to_string());
    let date = thread_date(row, now_unix());
    let size = theme.ui_px - 1.0;
    let style = conversation_line_style(window, theme, px(size));
    let date_width = look
        .date_slot
        .unwrap_or_else(|| line_px_with_style(window, &style, &date, FontWeight::NORMAL).ceil());
    let count_width = count.as_deref().map_or(0.0, |count| {
        line_px_with_style(window, &style, count, FontWeight::NORMAL).ceil() + THREAD_LINE_GAP
    });
    let attachment_width = if row.has_attachment {
        line_px(window, THREAD_ATTACHMENT_MARK, FontWeight::NORMAL).ceil() + THREAD_LINE_GAP
    } else {
        0.0
    };
    let muted_width = if row.muted {
        mute_chip_width(theme, window)
    } else {
        0.0
    };
    let cue_width = (text_width * 0.22).clamp(60.0, 122.0).floor();
    let cue_space = if row.account_label.is_some() {
        cue_width + THREAD_LINE_GAP
    } else {
        0.0
    };
    let cue = row
        .account_label
        .as_deref()
        .and_then(|text| clip_shaped(window, &style, text, cue_width, FontWeight::NORMAL, None));
    // The leading group, star, and date need two gaps. Inside the group,
    // optional metadata and labels each need one gap after the previous item.
    let room = (text_width
        - cue_space
        - date_width
        - if row.draft.is_some() {
            DRAFT_MARKER_SIZE + DRAFT_MARKER_GAP
        } else {
            0.0
        }
        - count_width
        - attachment_width
        - if row.muted {
            muted_width + THREAD_LINE_GAP
        } else {
            0.0
        }
        - STAR_SLOT
        - if look.unread_note {
            agent_notes::MARKER_SLOT
        } else {
            0.0
        }
        - 2.0 * THREAD_LINE_GAP)
        .max(0.0);
    let labels = if row.labels.is_empty() && look.previous_labels.is_none() {
        None
    } else {
        thread_label_group(
            theme,
            row,
            background,
            dim,
            // Leave enough for the sender without stranding space on rows
            // whose names already fit in a short span.
            (room - (room * 0.4).min(80.0) - THREAD_LINE_GAP).max(0.0),
            Some(look),
            window,
        )
    };
    let label_space = labels
        .as_ref()
        .map_or(0.0, |(_, width)| width + THREAD_LINE_GAP);
    let sender = names(
        theme,
        row,
        frame,
        selected,
        (room - label_space).floor(),
        window,
    );
    div()
        .h(px(22.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(THREAD_LINE_GAP))
        .min_w(px(0.))
        .overflow_hidden()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(THREAD_LINE_GAP))
                .child(sender)
                .when_some(count, |line, count| {
                    line.child(
                        div()
                            .flex_none()
                            .text_color(rgb(dim))
                            .text_size(px(size))
                            .child(count),
                    )
                })
                .when(row.has_attachment, |line| {
                    line.child(
                        div()
                            .flex_none()
                            .opacity(look.attachment_alpha)
                            .child(attachment_mark(dim, attachment_width - THREAD_LINE_GAP)),
                    )
                })
                .when(row.muted, |line| {
                    line.child(mute_chip(theme, muted_width, dim))
                })
                .children(labels.map(|(group, _)| group)),
        )
        .when(look.unread_note, |line| {
            line.child(agent_notes::marker(theme, selected).mr(px(-THREAD_LINE_GAP)))
        })
        // A fixed slot every row keeps, so starring never moves the line.
        // The star fades in as it grows to full size, and out as it shrinks.
        .child(
            div()
                .flex_none()
                .w(px(STAR_SLOT))
                .flex()
                .justify_center()
                .items_center()
                .text_color(rgb(theme.star))
                .when(frame.star > 0.0, |slot| {
                    slot.child(
                        div()
                            .opacity(frame.star)
                            .text_size(px(theme.ui_px * frame.star_scale()))
                            .child("★"),
                    )
                }),
        )
        .when_some(cue, |row, cue| {
            row.child(
                div()
                    .w(px(cue_width))
                    .flex_none()
                    .text_color(rgb(dim))
                    .text_size(px(size))
                    .whitespace_nowrap()
                    .child(cue.text),
            )
        })
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(DRAFT_MARKER_GAP))
                .when(row.draft.is_some(), |line| {
                    let color = motion::mix(
                        theme.draft_pending_mark,
                        theme.draft_failure_mark,
                        frame.draft_error_mix,
                    );
                    // Fill the same ring as a save moves to terminal failure.
                    // The shape remains readable when the hues look alike.
                    let fill_alpha = (frame.draft_error_mix * 255.).round() as u32;
                    line.child(
                        div()
                            .size(px(DRAFT_MARKER_SIZE))
                            .rounded_full()
                            .border_1()
                            .border_color(rgb(color))
                            .bg(rgba((color << 8) | fill_alpha))
                            .opacity(frame.draft_marker),
                    )
                })
                .child(
                    div()
                        .flex_none()
                        .when(look.date_slot.is_some(), |date| {
                            date.w(px(date_width))
                                .flex()
                                .justify_end()
                                .whitespace_nowrap()
                        })
                        .text_color(rgb(dim))
                        .text_size(px(size))
                        .child(date),
                ),
        )
}

const LABEL_GAP: f32 = 8.0;
const LABEL_CHIP_CHROME: f32 = 14.0;
const LABEL_CHIP_MAX: f32 = 144.0;

fn thread_label_group(
    theme: &Theme,
    row: &ThreadRow,
    background: u32,
    dim: u32,
    room: f32,
    look: Option<&RowLook>,
    window: &Window,
) -> Option<(gpui::Div, f32)> {
    let label_scope = look.and_then(|look| look.label_scope.as_deref());
    let style = conversation_line_style(window, theme, px((theme.ui_px - 2.0).max(11.0)));
    let outline = theme.label_outline(background);
    let layout = |labels: &[String]| {
        let labels: Vec<_> = labels
            .iter()
            .filter(|label| Some(label.as_str()) != label_scope)
            .collect();
        let mut width = 0.0;
        let mut chips = Vec::new();
        let overflow = |hidden| format!("+{hidden}");
        for (index, label) in labels.iter().enumerate() {
            if chips.len() == 2 {
                break;
            }
            let hidden = labels.len() - chips.len() - 1;
            let reserve = if hidden > 0 {
                line_px_with_style(window, &style, &overflow(hidden), FontWeight::NORMAL).ceil()
                    + LABEL_CHIP_CHROME
                    + LABEL_GAP
            } else {
                0.0
            };
            let gap = if chips.is_empty() { 0.0 } else { LABEL_GAP };
            let budget = (room - width - gap - reserve).min(LABEL_CHIP_MAX) - LABEL_CHIP_CHROME;
            if budget <= 0.0 {
                break;
            }
            let label = present::display_safe(label);
            let Some(line) = clip_shaped(window, &style, &label, budget, FontWeight::NORMAL, None)
            else {
                continue;
            };
            let chip_width = f32::from(line.width).ceil() + LABEL_CHIP_CHROME;
            let too_short = line.text != label
                && line
                    .text
                    .trim_end_matches('…')
                    .graphemes(true)
                    .filter(|cluster| !cluster.chars().all(char::is_whitespace))
                    .take(5)
                    .count()
                    < 5;
            if chip_width > budget + LABEL_CHIP_CHROME || too_short {
                continue;
            }
            width += gap + chip_width;
            chips.push(label_chip(
                theme,
                line.text,
                chip_width,
                row.warn && index == 0,
                outline,
                dim,
            ));
        }
        let hidden = labels.len() - chips.len();
        if hidden > 0 {
            let text = overflow(hidden);
            let chip_width = line_px_with_style(window, &style, &text, FontWeight::NORMAL).ceil()
                + LABEL_CHIP_CHROME;
            let gap = if chips.is_empty() { 0.0 } else { LABEL_GAP };
            if width + gap + chip_width <= room {
                width += gap + chip_width;
                chips.push(label_chip(
                    theme,
                    text.into(),
                    chip_width,
                    false,
                    outline,
                    dim,
                ));
            }
        }
        let group = div()
            .flex()
            .flex_row()
            .gap(px(LABEL_GAP))
            .w(px(width))
            .children(chips);
        (width, group)
    };
    let (width, group) = layout(&row.labels);
    if let Some((previous, shown)) = look.and_then(|look| look.previous_labels.as_ref()) {
        let (old_width, old_group) = layout(previous);
        let transition_width = old_width.max(width);
        if transition_width > 0.0 {
            return Some((
                div()
                    .relative()
                    .flex_none()
                    .w(px(transition_width))
                    .h(px(LABEL_CHIP_PX))
                    .child(group.opacity(*shown))
                    .child(
                        old_group
                            .absolute()
                            .left(px(0.0))
                            .top(px(0.0))
                            .opacity(1.0 - shown),
                    ),
                transition_width,
            ));
        }
    }
    (width > 0.0).then(|| (group.flex_none(), width))
}

/// A label on a row: an outline that fits inside the 22 px line, so all
/// four of its edges show. A warning is in the error colour, which holds
/// AA on the selection as well as on the page.
fn label_chip(
    theme: &Theme,
    label: SharedString,
    width: f32,
    warn: bool,
    outline: u32,
    dim: u32,
) -> gpui::Div {
    let size = (theme.ui_px - 2.0).max(11.0);
    div()
        .flex_none()
        .w(px(width))
        .h(px(LABEL_CHIP_PX))
        .overflow_hidden()
        .whitespace_nowrap()
        .flex()
        .items_center()
        .px(px(6.))
        .rounded_md()
        .border_1()
        .border_color(rgb(if warn { theme.error } else { outline }))
        .text_size(px(size))
        .line_height(px(size + 2.0))
        .text_color(rgb(if warn { theme.error } else { dim }))
        .child(label)
}

fn mute_chip_width(theme: &Theme, window: &Window) -> f32 {
    let style = conversation_line_style(window, theme, px((theme.ui_px - 2.0).max(11.0)));
    line_px_with_style(window, &style, "Muted", FontWeight::NORMAL).ceil()
}

fn mute_chip(theme: &Theme, width: f32, color: u32) -> gpui::Div {
    let size = (theme.ui_px - 2.0).max(11.0);
    div()
        .flex_none()
        .w(px(width))
        .h(px(LABEL_CHIP_PX))
        .flex()
        .items_center()
        .text_size(px(size))
        .line_height(px(size + 2.0))
        .text_color(rgb(color))
        .child("Muted")
}

/// A row chip's height, border included: under the 22 px line it sits on.
const LABEL_CHIP_PX: f32 = 20.;

/// Width of the star slot before the date on every row.
const STAR_SLOT: f32 = 14.0;

/// The weight a row's text takes: bold when unread.
fn row_weight(unread: bool) -> FontWeight {
    if unread {
        FontWeight::BOLD
    } else {
        FontWeight::NORMAL
    }
}

/// The names on line one, with room for the weight the row is fading to.
fn names(
    theme: &Theme,
    row: &ThreadRow,
    frame: RowFrame,
    selected: bool,
    limit: f32,
    window: &Window,
) -> gpui::Div {
    let dim = if selected {
        theme.on_selection
    } else {
        theme.dimmed
    };
    let spans = &row.spans;
    let extra = row.extra;
    let parts = |bold: bool| -> Vec<(String, FontWeight)> {
        spans
            .iter()
            .enumerate()
            .map(|(index, span)| {
                let text = if index + 1 == spans.len() && extra == 0 {
                    span.text.clone()
                } else {
                    format!("{}, ", span.text)
                };
                let span_weight = if bold {
                    FontWeight::BOLD
                } else if span.emphasis {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                };
                (text, span_weight)
            })
            .collect()
    };
    let extra_text = (extra > 0).then(|| format!("+{extra}"));
    let width_for = |parts: &[(String, FontWeight)]| {
        parts
            .iter()
            .map(|(text, weight)| line_px(window, text, *weight))
            .sum::<f32>()
            + extra_text
                .as_deref()
                .map_or(0.0, |text| line_px(window, text, FontWeight::NORMAL))
    };
    let read_parts = parts(false);
    let bold_parts = parts(true);
    let read_width = width_for(&read_parts);
    let bold_width = width_for(&bold_parts);
    let drawn_width = if frame.bold { bold_width } else { read_width };
    let width = motion::lerp(read_width, bold_width, frame.unread)
        .max(drawn_width)
        .ceil();
    let drawn_parts = if frame.bold { bold_parts } else { read_parts };
    let text_color = if selected {
        theme.on_selection
    } else {
        theme.foreground
    };
    let mut line = div().flex().flex_row().whitespace_nowrap();
    let width = if width > limit {
        let names: String = drawn_parts
            .iter()
            .map(|(text, _)| text.as_str())
            .chain(extra_text.as_deref())
            .collect();
        let visible = clip_shaped(
            window,
            &window.text_style(),
            &names,
            limit,
            row_weight(frame.bold),
            None,
        )
        .filter(|line| f32::from(line.width).ceil() <= limit);
        let fitted_width = visible
            .as_ref()
            .map_or(0., |line| f32::from(line.width).ceil());
        line = line.child(
            div()
                .flex_none()
                .font_weight(row_weight(frame.bold))
                .text_color(rgb(text_color))
                .children(visible.map(|line| line.text)),
        );
        fitted_width
    } else {
        for (text, span_weight) in drawn_parts {
            line = line.child(
                div()
                    .flex_none()
                    .font_weight(span_weight)
                    .text_color(rgb(text_color))
                    .child(text),
            );
        }
        if let Some(text) = extra_text {
            line = line.child(div().flex_none().text_color(rgb(dim)).child(text));
        }
        width
    };
    div()
        .relative()
        .flex_none()
        .w(px(width))
        .overflow_hidden()
        .child(line)
}

/// Line two: the subject and the snippet. Clipped edges fade into the row fill.
fn thread_line_two(
    theme: &Theme,
    row: &ThreadRow,
    (frame, background): (RowFrame, u32),
    selected: bool,
    text_width: f32,
    window: &Window,
) -> gpui::Div {
    let snippet_color = if selected {
        theme.on_selection_dim
    } else {
        theme.dimmed
    };
    let subject_color = if selected {
        theme.on_selection
    } else {
        theme.foreground
    };
    let max_subject = row_widths::SUBJECT_MAX.min(text_width);
    let box_w = frame.subject_w.min(max_subject);
    let room = frame.subject_room.min(max_subject);
    // Shape at the new weight once and reveal it through the moving box.
    let style = window.text_style();
    let subject = clip_shaped(
        window,
        &style,
        &row.subject,
        room,
        row_weight(frame.bold),
        Some(subject_color),
    );
    let shaped_w = subject.as_ref().map_or(0.0, |line| f32::from(line.width));
    let (subject_x, visible_w, snippet_x) = row_widths::line_two(box_w, room, shaped_w);
    let snippet_w = (text_width - room.min(shaped_w) - row_widths::SUBJECT_GAP).max(24.0);
    let snippet_visible_w = (text_width - snippet_x).max(0.0);
    let snippet = clip_shaped(
        window,
        &style,
        &row.snippet,
        snippet_w,
        FontWeight::NORMAL,
        Some(snippet_color),
    )
    .map(|line| {
        // The final ellipsis can slide past the edge while the subject box
        // shrinks. Fade that edge until the shaped snippet fits again.
        let clipped = (f32::from(line.width) - snippet_visible_w).clamp(0.0, 1.0);
        div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(px(snippet_x))
            .w(px(snippet_visible_w))
            .flex()
            .items_center()
            .overflow_hidden()
            .child(shaped_text(line, window))
            .when(!frame.bold && clipped > 0.0, |snippet| {
                snippet.child(row_text_edge_fade(background, snippet_visible_w, clipped))
            })
    });
    let subject = subject.map(|line| {
        let clipped = (shaped_w.min(room) - visible_w).clamp(0.0, 1.0);
        div()
            .relative()
            .left(px(subject_x))
            .flex_none()
            .w(px(visible_w))
            .overflow_hidden()
            .child(shaped_text(line, window))
            .when(clipped > 0.0, |subject| {
                subject.child(row_text_edge_fade(background, visible_w, clipped))
            })
    });
    // Keep line two at a fixed height while the snippet fills in.
    div()
        .relative()
        .w(px(text_width))
        .h(px(22.))
        .flex()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .children(subject)
        .children(snippet)
}

fn row_text_edge_fade(background: u32, width: f32, opacity: f32) -> gpui::Div {
    let solid = gpui::Hsla::from(rgb(background));
    let clear = gpui::Hsla { a: 0.0, ..solid };
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .right_0()
        .w(px(row_widths::SUBJECT_FADE.min(width)))
        .opacity(opacity)
        .bg(gpui::linear_gradient(
            90.,
            gpui::linear_color_stop(clear, 0.),
            gpui::linear_color_stop(solid, 1.),
        ))
}

fn line_px(window: &Window, text: &str, weight: FontWeight) -> f32 {
    line_px_with_style(window, &window.text_style(), text, weight)
}

fn line_px_with_style(window: &Window, style: &TextStyle, text: &str, weight: FontWeight) -> f32 {
    shape_ui_line(window, style, text, weight, None).map_or(0.0, |line| f32::from(line.width))
}

/// `text` shaped as one line in the UI font at `weight`, in `color` (the
/// inherited one when `None`).
fn shape_ui_line(
    window: &Window,
    style: &TextStyle,
    text: &str,
    weight: FontWeight,
    color: Option<u32>,
) -> Option<gpui::ShapedLine> {
    let style = LineStyle::new(window, style, weight, color);
    shape_cached_line(window, &style, style.fingerprint(), text).map(|line| line.line.clone())
}

fn shape_cached_line(
    window: &Window,
    style: &LineStyle,
    style_hash: u64,
    text: &str,
) -> Option<Rc<MeasuredLine>> {
    if text.is_empty() {
        return None;
    }
    let key = LineQuery::new(text, style, style_hash, None);
    if let Some(line) = SHAPED.with(|lines| lines.borrow_mut().get(key)) {
        return Some(line);
    }
    let run = gpui::TextRun {
        len: text.len(),
        font: style.font.clone(),
        color: style.color,
        background_color: style.background,
        underline: style.underline,
        strikethrough: style.strikethrough,
    };
    let line = Rc::new(MeasuredLine {
        line: window.text_system().shape_line(
            SharedString::new(text),
            px(f32::from_bits(style.size)),
            &[run],
            None,
        ),
        cuts: OnceCell::new(),
    });
    SHAPED.with(|lines| {
        lines
            .borrow_mut()
            .insert(key, line.line.text.clone(), line.clone())
    });
    Some(line)
}

/// Everything that affects the shape or paint of a single run.
#[derive(Clone, PartialEq, Eq, Hash)]
struct LineStyle {
    font: gpui::Font,
    size: u32,
    color: gpui::Hsla,
    background: Option<gpui::Hsla>,
    underline: Option<gpui::UnderlineStyle>,
    strikethrough: Option<gpui::StrikethroughStyle>,
}

impl LineStyle {
    fn new(window: &Window, style: &TextStyle, weight: FontWeight, color: Option<u32>) -> Self {
        let mut font = style.font();
        font.weight = weight;
        Self {
            font,
            size: f32::from(style.font_size.to_pixels(window.rem_size())).to_bits(),
            color: color.map_or(style.color, |color| rgb(color).into()),
            background: style.background_color,
            underline: style.underline,
            strikethrough: style.strikethrough,
        }
    }

    fn fingerprint(&self) -> u64 {
        LINE_HASHER.with(|hasher| hasher.hash_one(self))
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Hash)]
struct FitLimit {
    width: u32,
    has_suffix: bool,
}

#[derive(Clone, Copy)]
struct LineQuery<'a> {
    text: &'a str,
    style: &'a LineStyle,
    limit: Option<FitLimit>,
    fingerprint: u64,
}

impl<'a> LineQuery<'a> {
    fn new(text: &'a str, style: &'a LineStyle, style_hash: u64, limit: Option<FitLimit>) -> Self {
        let fingerprint = LINE_HASHER.with(|hasher| hasher.hash_one((text, style_hash, limit)));
        Self {
            text,
            style,
            limit,
            fingerprint,
        }
    }

    fn matches(self, cached: &CachedLine) -> bool {
        self.text == cached.text.as_ref()
            && self.style == &cached.style
            && self.limit == cached.limit
    }
}

struct CachedLine {
    text: SharedString,
    style: LineStyle,
    limit: Option<FitLimit>,
    line: Rc<MeasuredLine>,
}

/// Keep measured cuts with the shaping they came from. New widths can
/// reuse those cuts. The fitted cache shares the resulting shaping.
struct MeasuredLine {
    line: gpui::ShapedLine,
    cuts: OnceCell<text_cut::LineCuts>,
}

/// Keep the newer and previous generations of shaped lines across frames.
/// Lookups use borrowed text and one fingerprint, with an exact match before
/// reuse. A collision can evict a line, and the next lookup shapes it again.
#[derive(Default)]
struct ShapedLines<const KEEP: usize> {
    recent: HashMap<u64, CachedLine>,
    older: HashMap<u64, CachedLine>,
}

impl<const KEEP: usize> ShapedLines<KEEP> {
    #[cfg(test)]
    fn clear(&mut self) {
        self.recent.clear();
        self.older.clear();
    }

    fn get(&mut self, key: LineQuery<'_>) -> Option<Rc<MeasuredLine>> {
        let hash = key.fingerprint;
        if let Some(cached) = self.recent.get(&hash).filter(|cached| key.matches(cached)) {
            return Some(cached.line.clone());
        }
        if !self
            .older
            .get(&hash)
            .is_some_and(|cached| key.matches(cached))
        {
            return None;
        }
        let cached = self.older.remove(&hash)?;
        let line = cached.line.clone();
        self.remember(hash, cached);
        Some(line)
    }

    fn insert(&mut self, key: LineQuery<'_>, text: SharedString, line: Rc<MeasuredLine>) {
        self.remember(
            key.fingerprint,
            CachedLine {
                text,
                style: key.style.clone(),
                limit: key.limit,
                line,
            },
        );
    }

    fn remember(&mut self, hash: u64, cached: CachedLine) {
        if self.recent.len() >= KEEP {
            std::mem::swap(&mut self.recent, &mut self.older);
            self.recent.clear();
        }
        self.recent.insert(hash, cached);
    }
}

thread_local! {
    static LINE_HASHER: RandomState = RandomState::new();
    /// Full and intermediate shapes outlive the frames that draw them.
    static SHAPED: std::cell::RefCell<ShapedLines<4096>> = std::cell::RefCell::default();
    /// A run of new widths does not evict reusable measurements.
    static FITTED: std::cell::RefCell<ShapedLines<1024>> = std::cell::RefCell::default();
}

/// Shorten one line to `max_px`, ending on an ellipsis that reaches that width.
fn clip_line(
    window: &Window,
    style: &TextStyle,
    text: &str,
    max_px: f32,
    weight: FontWeight,
) -> String {
    clip_shaped(window, style, text, max_px, weight, None)
        .map_or_else(String::new, |line| line.text.to_string())
}

/// [`clip_line`], shaped and ready to paint ([`shaped_text`]), so the row
/// does not shape the same text again to draw it.
///
/// On a cache miss the text is shaped whole (only as much of a long snippet as could
/// ever fit), and cut from that shaping at a cluster the shaper made, so an
/// emoji sequence or a flag is never split, and by logical index, so a
/// right-to-left subject keeps its first words ([`text_cut::LineCuts`]).
/// The cut line is shaped once more to draw; only when kerning makes it
/// wider than the room does it shape again, a cluster shorter at least.
fn clip_shaped(
    window: &Window,
    style: &TextStyle,
    text: &str,
    max_px: f32,
    weight: FontWeight,
    color: Option<u32>,
) -> Option<gpui::ShapedLine> {
    if text.is_empty() {
        return None;
    }
    let style = LineStyle::new(window, style, weight, color);
    let font_px = f32::from_bits(style.size);
    let style_hash = style.fingerprint();
    let probe = line_probe(text, max_px, font_px);
    // The probe's shaped string is already owned by SHAPED. The truncation
    // bit separates that prefix from identical text with no suffix.
    let key = (text.len() <= 2048).then(|| {
        LineQuery::new(
            probe,
            &style,
            style_hash,
            Some(FitLimit {
                width: max_px.to_bits(),
                has_suffix: probe.len() < text.len(),
            }),
        )
    });
    if let Some(line) = key.and_then(|key| FITTED.with(|lines| lines.borrow_mut().get(key))) {
        return Some(line.line.clone());
    }
    let (line, source) = fit_shaped_probe(text, probe, max_px, key.is_some(), |text| {
        shape_cached_line(window, &style, style_hash, text)
    })?;
    if let Some((key, source)) = key.zip(source) {
        FITTED.with(|lines| lines.borrow_mut().insert(key, source, line.clone()));
    }
    Some(line.line.clone())
}

fn line_probe(text: &str, max_px: f32, font_px: f32) -> &str {
    // More characters than this rarely fit. Measure the full line if the
    // probe fits, in case the font supplies unusually narrow glyphs.
    let most = (max_px / (font_px * 0.2).max(1.0)).ceil() as usize + 2;
    text.char_indices()
        .nth(most)
        .map_or(text, |(cut, _)| &text[..cut])
}

pub(crate) fn fit_shaped_line(
    text: &str,
    max_px: f32,
    font_px: f32,
    shape: impl Fn(&str) -> Option<gpui::ShapedLine>,
) -> Option<gpui::ShapedLine> {
    fit_shaped_probe(
        text,
        line_probe(text, max_px, font_px),
        max_px,
        false,
        shape,
    )
    .map(|(line, _)| line)
}

// Direct callers measure cuts on the stack. The inbox shares both layout
// and cuts, and only copies a ShapedLine when it is ready to paint.
trait FitShape {
    fn line(&self) -> &gpui::ShapedLine;
    fn with_cuts<R>(&self, visit: impl FnOnce(&text_cut::LineCuts) -> R) -> R;
}

impl FitShape for gpui::ShapedLine {
    fn line(&self) -> &gpui::ShapedLine {
        self
    }

    fn with_cuts<R>(&self, visit: impl FnOnce(&text_cut::LineCuts) -> R) -> R {
        visit(&line_cuts(self))
    }
}

impl FitShape for Rc<MeasuredLine> {
    fn line(&self) -> &gpui::ShapedLine {
        &self.line
    }

    fn with_cuts<R>(&self, visit: impl FnOnce(&text_cut::LineCuts) -> R) -> R {
        // Bound additional retained measurements for unusually long text.
        if self.line.text.len() > 2048 {
            return visit(&line_cuts(&self.line));
        }
        visit(self.cuts.get_or_init(|| line_cuts(&self.line)))
    }
}

fn line_cuts(line: &gpui::ShapedLine) -> text_cut::LineCuts {
    text_cut::LineCuts::new(
        line.runs.iter().flat_map(|run| {
            run.glyphs
                .iter()
                .map(|glyph| (glyph.index, f32::from(glyph.position.x)))
        }),
        f32::from(line.width),
        line.text.len(),
    )
}

fn fit_shaped_probe<S: FitShape>(
    text: &str,
    probe: &str,
    max_px: f32,
    keep_probe: bool,
    shape: impl Fn(&str) -> Option<S>,
) -> Option<(S, Option<SharedString>)> {
    let mut line = shape(probe)?;
    let fallback = f32::from(line.line().width) <= max_px && probe.len() < text.len();
    if fallback {
        // This result depends on the full text beyond the cached probe.
        line = shape(text)?;
    }
    let keep_probe = keep_probe && !fallback;
    if f32::from(line.line().width) <= max_px {
        let source = keep_probe.then(|| line.line().text.clone());
        return Some((line, source));
    }

    let shaped = &line.line().text;
    let ellipsis_width = f32::from(shape("…")?.line().width);
    line.with_cuts(|cuts| {
        let mut room = max_px - ellipsis_width;
        let mut before = shaped.len();
        loop {
            let kept = text_cut::kept(&shaped[..cuts.fit(room, before)]);
            // No space or punctuation before the ellipsis: "Friday…".
            let cut = shape(&present::ellipsis(kept))?;
            let width = f32::from(cut.line().width);
            if kept.is_empty() || width <= max_px {
                return Some((cut, keep_probe.then(|| shaped.clone())));
            }
            // Kerning made the cut line wider than its prefix was inside the
            // whole line: take that much more off, and cut shorter than this.
            room -= width - max_px;
            before = kept.len();
        }
    })
}

/// A line [`clip_shaped`] already shaped, drawn as it is.
fn shaped_text(line: gpui::ShapedLine, window: &Window) -> gpui::Canvas<()> {
    let height = window.text_style().line_height_in_pixels(window.rem_size());
    paint_shaped_text(line, height, false)
}

fn paint_shaped_text(
    line: gpui::ShapedLine,
    height: gpui::Pixels,
    background: bool,
) -> gpui::Canvas<()> {
    let width = line.width;
    gpui::canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            if background {
                let _ = line.paint_background(bounds.origin, height, window, cx);
            }
            let _ = line.paint(bounds.origin, height, window, cx);
        },
    )
    .w(width)
    .h(height)
    .flex_none()
}

fn tabular_style(window: &Window, theme: &Theme, size: f32) -> TextStyle {
    let mut style = conversation_line_style(window, theme, px(size));
    style.font_features = tabular_figures();
    style
}

pub(crate) fn tabular_figures() -> gpui::FontFeatures {
    static FEATURES: OnceLock<gpui::FontFeatures> = OnceLock::new();
    FEATURES
        .get_or_init(|| gpui::FontFeatures(Arc::new(vec![("tnum".into(), 1)])))
        .clone()
}

/// The width of `text` as the status bar draws it: its size and family.
fn bar_px(window: &Window, text: &str, size: f32, family: Option<&String>) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let mut style = window.text_style();
    if let Some(family) = family {
        style.font_family = SharedString::from(family.clone());
    }
    let run = style.to_run(text.len());
    let line = window.text_system().shape_line(
        SharedString::from(text.to_string()),
        px(size),
        &[run],
        None,
    );
    f32::from(line.width)
}

fn empty_state(theme: &Theme, banner: Banner) -> gpui::Div {
    div()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .px(px(24.))
        .child(div().text_color(rgb(theme.foreground)).child(banner.title))
        .when(!banner.hint.is_empty(), |pane| {
            pane.child(div().text_color(rgb(theme.dimmed)).child(banner.hint))
        })
}

const SPLITTER_PX: f32 = 7.;

fn splitter(theme: &Theme, cx: &mut Context<Inbox>) -> impl IntoElement {
    div()
        .id("split")
        .w(px(SPLITTER_PX))
        .h_full()
        .flex_none()
        .flex()
        .items_center()
        // The line sits on the list's edge, so the selection meets it; the
        // rest of the 7 px is grab area.
        .justify_start()
        .cursor_col_resize()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|inbox, _, _, cx| {
                // A moving divider keeps moving until the pointer does.
                inbox.dragging = true;
                cx.notify();
            }),
        )
        .child(div().w(px(1.)).h_full().bg(rgb(theme.border)))
}

const CONVERSATION_RULE_PX: f32 = 2.;
const CONVERSATION_PAD_PX: f32 = 20.;
const CONVERSATION_TOP_PX: f32 = 6.;
const CONVERSATION_BOTTOM_PX: f32 = 28.;
const MESSAGE_GAP_PX: f32 = 8.;
const MESSAGE_PAD_PX: f32 = 8.;
const COLLAPSED_GAP_PX: f32 = 12.;
const COLLAPSED_NARROW_GAP_PX: f32 = 8.;
const COLLAPSED_SENDER_PX: f32 = 140.;

fn message_content_width(conv_width: f32) -> f32 {
    (conv_width - CONVERSATION_RULE_PX - 2. * (CONVERSATION_PAD_PX + MESSAGE_PAD_PX)).max(0.)
}

const READING_WIDE_PX: f32 = 1040.;
const READING_GUTTER_PX: f32 = 48.;

#[derive(Clone, Copy)]
struct ReaderColumn {
    width: f32,
    inset: f32,
}

impl ReaderColumn {
    fn place(self, child: impl IntoElement) -> gpui::Div {
        div().ml(px(self.inset)).w(px(self.width)).child(child)
    }
}

/// Column positions are interpolated in window coordinates. Each element
/// uses the difference from the sliding pane's left edge as its inset.
#[derive(Clone, Copy)]
struct ReaderColumns {
    header: ReaderColumn,
    prose: ReaderColumn,
    card: ReaderColumn,
    wide: ReaderColumn,
    split_width: f32,
    measure: f32,
    reading_prose: f32,
    reading_wide: f32,
    pane_right: f32,
    progress: f32,
    reflow: Option<motion::ReadingReflow>,
}

impl ReaderColumns {
    fn split(width: f32, ui_px: f32) -> Self {
        Self::new(width, 0.0, false, 0.0, 1.0, ui_px, None)
    }

    fn pane_left(split: f32, progress: f32, scale: f32) -> f32 {
        motion::snap(split * (1.0 - progress), scale)
    }

    fn reading_wide(window: f32, split: f32, measure: f32) -> f32 {
        message_content_width(window).min(
            READING_WIDE_PX
                .min((window - 2.0 * READING_GUTTER_PX).max(split))
                .max(measure),
        )
    }

    fn reading_slide_limit(window: f32, split_left: f32, scale: f32, ui_px: f32) -> f32 {
        if split_left == 0.0 {
            return 0.0;
        }
        let split = message_content_width(window - Self::pane_left(split_left, 0.0, scale));
        let wide = Self::reading_wide(window, split, reading_measure(ui_px));
        // Reserve half a device pixel for the snapped pane edge.
        let spare = message_content_width(window) - wide - 0.5 / scale;
        (1.0 - spare.max(0.0) / split_left).max(0.0)
    }

    fn new(
        window: f32,
        split_left: f32,
        reading: bool,
        progress: f32,
        scale: f32,
        ui_px: f32,
        reflow: Option<motion::ReadingReflow>,
    ) -> Self {
        let pane_left = Self::pane_left(split_left, progress, scale);
        let split_edge = Self::pane_left(split_left, 0.0, scale);
        let split = message_content_width(window - split_edge);
        let full = message_content_width(window);
        let available = message_content_width(window - pane_left);
        let measure = reading_measure(ui_px);
        let reading_prose = full.min(measure);
        let reading_wide = Self::reading_wide(window, split, measure);
        let card_progress = reflow.map_or(progress, |frame| frame.card);
        let reading_left = |width: f32| motion::snap(((full - width) * 0.5).round(), scale);
        let centered_inset = |to_width: f32| {
            let left = motion::lerp(split_edge, reading_left(to_width), card_progress);
            (left - pane_left).max(0.0)
        };
        let width = motion::lerp(split.min(measure), reading_prose, card_progress).min(available);
        let inset = centered_inset(reading_prose).min((available - width).max(0.0));
        let card = ReaderColumn { width, inset };
        Self {
            header: card,
            prose: card,
            card,
            wide: ReaderColumn {
                width: reading_wide,
                inset: centered_inset(reading_wide),
            },
            split_width: split,
            measure,
            reading_prose,
            reading_wide,
            pane_right: available,
            progress: card_progress,
            reflow,
        }
        .at_measure(reading)
    }

    fn at_measure(mut self, reading: bool) -> Self {
        self.header.width = if reading {
            self.reading_prose
        } else {
            self.split_width.min(self.measure)
        };
        // Keep the wider layout's text inside the moving card.
        if self.reflow.is_some() {
            self.header.width = self.header.width.min(self.card.width);
        }
        self.prose.width = self.header.width;
        self.wide.width = if reading {
            self.reading_wide
        } else {
            self.split_width
        };
        self
    }

    fn card_right(self) -> f32 {
        self.card.inset + self.card.width
    }

    fn flow(
        self,
        measure: impl Fn(Self) -> ReaderColumn,
        mut layer: impl FnMut(f32, bool) -> gpui::AnyElement,
    ) -> gpui::AnyElement {
        let column = measure(self);
        let place = |column: ReaderColumn, child| {
            disclosure::clip_column(
                column.inset,
                column.width,
                self.card_right(),
                div().child(child),
            )
            .into_any_element()
        };
        if let Some(frame) = self.reflow {
            let split = measure(self.at_measure(false));
            let reading = measure(self.at_measure(true));
            if split.width != reading.width {
                let live = frame.alpha[1] > frame.alpha[0];
                return disclosure::reflow(
                    self.pane_right,
                    frame,
                    [
                        place(split, layer(split.width, !live)),
                        place(reading, layer(reading.width, live)),
                    ],
                );
            }
        }
        place(column, layer(column.width, true))
    }

    fn blocks<'a>(self, fill: u32) -> crate::render::BlockColumns<'a> {
        let layout = |columns: Self| {
            crate::render::BlockColumn::reading(
                (columns.wide.width, columns.wide.inset),
                (columns.prose.width, columns.prose.inset, columns.measure),
                (columns.reading_wide, columns.progress),
                (columns.card_right(), columns.pane_right),
                fill,
            )
        };
        match self.reflow {
            Some(frame) => crate::render::BlockColumns::reflow(
                layout(self.at_measure(false)),
                layout(self.at_measure(true)),
                frame,
            ),
            None => layout(self).into(),
        }
    }

    fn date_column(self) -> ReaderColumn {
        ReaderColumn {
            width: self.card.width,
            inset: self.card.inset + MESSAGE_PAD_PX,
        }
    }
}

struct CollapsedRows {
    style: TextStyle,
    align_senders: bool,
    gap: f32,
    room: f32,
    sender_ellipsis: f32,
    snippet_ellipsis: f32,
    snippet_preview: f32,
}

impl CollapsedRows {
    fn new(window: &Window, theme: &Theme, content_width: f32) -> Self {
        let style = conversation_line_style(window, theme, px(theme.ui_px));
        let measure = |text, weight| line_px_with_style(window, &style, text, weight).ceil();
        let snippet_preview = measure("mmm…", FontWeight::NORMAL);
        // Use a full date as the width reference for the pane, so a shorter
        // date or an empty preview cannot switch one row's layout.
        let date_width = measure("May 28, 2000", FontWeight::NORMAL);
        let align_senders = content_width
            >= COLLAPSED_SENDER_PX + snippet_preview + date_width + 2. * COLLAPSED_GAP_PX;
        let gap = if align_senders {
            COLLAPSED_GAP_PX
        } else {
            COLLAPSED_NARROW_GAP_PX
        };
        Self {
            align_senders,
            gap,
            room: (content_width - 2. * gap).max(0.).floor(),
            sender_ellipsis: measure("…", FontWeight::MEDIUM),
            snippet_ellipsis: measure("…", FontWeight::NORMAL),
            snippet_preview,
            style,
        }
    }
}

fn collapsed_sender_budget(
    remaining: f32,
    sender_ellipsis: f32,
    snippet_ellipsis: f32,
    snippet_preview: f32,
) -> f32 {
    let sender_ellipsis = sender_ellipsis.ceil();
    let snippet_ellipsis = snippet_ellipsis.ceil();
    let snippet_preview = snippet_preview.ceil();
    let reserve = if remaining >= sender_ellipsis + snippet_preview {
        snippet_preview
    } else if remaining >= sender_ellipsis + snippet_ellipsis {
        snippet_ellipsis
    } else {
        0.
    };
    (remaining - reserve).min(COLLAPSED_SENDER_PX)
}

/// The latest reread and accepted HTML preparations for the open thread.
#[derive(Default)]
struct BodyRefresh {
    messages: Option<(Vec<ConvMessage>, u64)>,
    rich: HashMap<String, Rich>,
}

struct ConversationRead {
    notes: Option<Vec<fell_core::notes::ThreadNote>>,
    latest_note: Option<i64>,
    note_generation: u64,
    view: Vec<ConvMessage>,
    reads: mail_body::BodyReads,
    matches: Option<(u64, Vec<fell_core::SearchMatch>)>,
}

struct OpeningReader {
    id: String,
    subject: String,
    query: Option<String>,
    title: Option<Transition>,
    first_frame: bool,
    notice_after: Instant,
    notice: Option<Instant>,
    reply: Option<OpeningReaderReply>,
}

#[derive(Clone, Copy)]
struct OpeningCard {
    pending: bool,
    notice: f32,
    entrance: f32,
}

struct OpeningReaderReply {
    generation: u64,
    opened_at: Instant,
    result: Result<Option<ConversationRead>, String>,
}

struct ReaderRequest {
    ids: Vec<MessageId>,
    generation: u64,
    _job: reader_body_worker::Job,
}

const READER_CHIPS_AFTER: Duration = Duration::from_millis(400);
const READER_LABEL_MINIMUM: Duration = Duration::from_millis(300);
const READER_LABEL_AFTER_LOAD: Duration = Duration::from_millis(150);

#[derive(Default)]
struct ReaderBodies {
    active: Option<ReaderRequest>,
    generation: u64,
    failed: HashMap<String, reader_body_worker::Failure>,
    completed: HashSet<String>,
    fast_completed: HashSet<String>,
    started: HashMap<String, Instant>,
    fallback_since: HashMap<String, Instant>,
    body_probes: HashMap<String, Rc<Cell<f32>>>,
    sizes: HashMap<(String, String), AttachmentSize>,
    statuses: HashMap<String, ReaderStatus>,
    shown_chips: HashSet<String>,
    painted: Arc<ReaderFeedback>,
    selected_message: Option<String>,
    paused_messages: HashSet<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReaderLabel {
    Checking,
    Formatted,
    Loading,
    Failed,
    FormatFailed,
    Unreachable,
    Offline,
}

#[derive(Default)]
struct ReaderStatus {
    label: Option<ReaderLabel>,
    visible_since: Option<Instant>,
    resolved_since: Option<Instant>,
    arrival: Option<Transition>,
    leaving: Option<(ReaderLabel, f32, Transition)>,
}

#[derive(Clone, Copy)]
struct ReaderStatusFrame {
    layers: [Option<(ReaderLabel, f32)>; 2],
    show_chips: bool,
    running: bool,
    pending: bool,
}

#[derive(Default)]
struct ReaderFeedback {
    part_status: HashMap<String, ReaderStatusFrame>,
    attachment_alphas: HashMap<String, f32>,
}

impl ReaderFeedback {
    fn running(&self) -> bool {
        self.part_status.values().any(|status| status.running)
    }

    fn attachment_alpha(&self, id: &str) -> f32 {
        self.attachment_alphas.get(id).copied().unwrap_or(1.0)
    }
}

impl ReaderStatus {
    fn frame(
        &mut self,
        wanted: Option<ReaderLabel>,
        now: Instant,
        motion: Motion,
    ) -> ReaderStatusFrame {
        // Count from the first painted label, even if its wording changes.
        // A label still at zero opacity can disappear without flashing.
        let holding = if let (None, Some(visible)) = (wanted, self.visible_since) {
            let resolved = *self.resolved_since.get_or_insert(now);
            now.saturating_duration_since(visible) < READER_LABEL_MINIMUM
                && now.saturating_duration_since(resolved) < READER_LABEL_AFTER_LOAD
        } else {
            self.resolved_since = None;
            false
        };
        if !holding && wanted != self.label {
            self.leaving = self
                .label
                .filter(|_| self.visible_since.is_some())
                .zip(motion.start(motion::FADE, now))
                .map(|(label, fade)| (label, motion::progress(self.arrival.as_ref(), now), fade));
            self.arrival = wanted.and_then(|_| motion.start(motion::FADE, now));
            self.label = wanted;
            if wanted.is_none() {
                self.visible_since = None;
            }
        }
        self.leaving = self.leaving.filter(|(_, _, fade)| fade.running(now));
        let current = self
            .label
            .map(|label| (label, motion::progress(self.arrival.as_ref(), now)));
        if current.is_some_and(|(_, alpha)| alpha > 0.) {
            self.visible_since.get_or_insert(now);
        }
        ReaderStatusFrame {
            layers: [
                self.leaving
                    .map(|(label, from, fade)| (label, from * (1. - fade.progress(now)))),
                current,
            ],
            show_chips: true,
            running: holding
                || self.leaving.is_some()
                || self.arrival.is_some_and(|fade| fade.running(now)),
            pending: false,
        }
    }
}

impl ReaderBodies {
    fn recheck_moved_parts(&mut self, old: &[ConvMessage], new: &[ConvMessage]) {
        use fell_core::ReaderParts::{Listed, Unavailable, Unknown};
        for message in new.iter().filter(|message| message.reader_parts == Unknown) {
            if old.iter().any(|previous| {
                previous.id == message.id
                    && matches!(previous.reader_parts, Listed { .. } | Unavailable { .. })
            }) {
                self.completed.remove(&message.id);
                self.fast_completed.remove(&message.id);
                self.failed.remove(&message.id);
                self.started.remove(&message.id);
            }
        }
    }

    fn clear(&mut self) {
        let generation = self.generation;
        *self = Self {
            generation,
            ..Self::default()
        };
    }

    fn is_active(&self, generation: u64) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.generation == generation)
    }

    fn feedback(
        &mut self,
        session: &Session,
        current: bool,
        real: Instant,
        now: Instant,
        motion: &mut InboxMotion,
    ) -> Arc<ReaderFeedback> {
        // The old conversation can stay on screen while the store reads
        // the newly selected thread. Keep exactly what the last frame drew.
        if current {
            let selected = session.messages.get(session.message_cursor);
            let selected = selected.map(|message| message.id.as_str());
            if self.selected_message.as_deref() != selected {
                if let Some(old) = self.selected_message.take()
                    && self
                        .painted
                        .part_status
                        .get(&old)
                        .is_some_and(|frame| frame.pending)
                {
                    self.paused_messages.insert(old);
                }
                if let Some(id) = selected {
                    self.paused_messages.remove(id);
                }
                self.selected_message = selected.map(str::to_owned);
            }
            let part_status = self.labels(session, real, now, motion);
            let mut attachment_alphas = motion.attachment_alphas(now);
            for id in &self.paused_messages {
                attachment_alphas.insert(id.clone(), self.painted.attachment_alpha(id));
            }
            self.painted = Arc::new(ReaderFeedback {
                part_status,
                attachment_alphas,
            });
        }
        self.painted.clone()
    }

    fn labels(
        &mut self,
        session: &Session,
        real: Instant,
        now: Instant,
        motion: &mut InboxMotion,
    ) -> HashMap<String, ReaderStatusFrame> {
        use fell_core::ReaderParts::*;
        session
            .messages
            .iter()
            .filter(|message| message.expanded)
            .filter_map(|message| {
                let parts = message.reader_parts;
                let started = self.started.get(&message.id);
                let managed = self.body_probes.contains_key(&message.id)
                    || started.is_some()
                    || parts != Ready;
                if !managed {
                    return None;
                }
                let settled = parts == Ready && !message.rich.is_pending();
                let terminal = matches!(parts, Unavailable { .. })
                    || message.body_state == fell_core::BodyState::TooLarge
                    || self.failed.contains_key(&message.id);
                let pending = !settled && !terminal;
                if self.paused_messages.contains(&message.id) {
                    if pending && let Some(frame) = self.painted.part_status.get(&message.id) {
                        let frame = ReaderStatusFrame {
                            running: false,
                            ..*frame
                        };
                        return Some((message.id.clone(), frame));
                    }
                    // A card left open elsewhere in the thread still gets
                    // its settled body and files when they are available.
                    self.paused_messages.remove(&message.id);
                    self.statuses.remove(&message.id);
                }
                let html_ready = matches!(message.rich, Rich::Html(_) | Rich::PlainPart(_));
                let text = !html_ready
                    && message.body_state == fell_core::BodyState::Stored
                    && (!message.rich.is_pending()
                        || self.fallback_since.contains_key(&message.id))
                    && message.body.blocks.iter().any(|block| match block {
                        BodyBlock::Text(text)
                        | BodyBlock::Quote(text)
                        | BodyBlock::Signature(text) => !text.trim().is_empty(),
                        BodyBlock::List(blocks) => !blocks.is_empty(),
                        BodyBlock::Markdown { .. } => true,
                    });
                if text {
                    self.fallback_since
                        .entry(message.id.clone())
                        .or_insert(real);
                }
                self.body_probes.entry(message.id.clone()).or_default();
                let elapsed = started.map(|started| real.saturating_duration_since(*started));
                let past_gate =
                    elapsed.is_some_and(|elapsed| elapsed >= reader_body_worker::SHOW_AFTER);
                let label = match parts {
                    Unavailable { html } => Some(ReaderLabel::failed(html && text)),
                    _ if message.needs_reader_parts()
                        && let Some(failure) = self.failed.get(&message.id) =>
                    {
                        Some(match failure {
                            reader_body_worker::Failure::Connection
                                if matches!(
                                    session.sync,
                                    SyncKind::Failed(_)
                                        | SyncKind::LocalOffline
                                        | SyncKind::FixtureOffline
                                ) =>
                            {
                                ReaderLabel::Offline
                            }
                            reader_body_worker::Failure::Connection => ReaderLabel::Unreachable,
                            reader_body_worker::Failure::Failed => {
                                ReaderLabel::failed(text && matches!(parts, Listed { html: true }))
                            }
                        })
                    }
                    _ if !past_gate => None,
                    Unknown if self.fast_completed.contains(&message.id) => None,
                    Unknown if text => Some(ReaderLabel::Checking),
                    Unknown => Some(ReaderLabel::Loading),
                    Listed { .. } if !message.needs_reader_parts() => None,
                    Listed { html: true } if text => Some(ReaderLabel::Formatted),
                    Listed { .. } => Some(ReaderLabel::Loading),
                    Ready if message.rich.is_pending() && text => Some(ReaderLabel::Formatted),
                    Ready if message.rich.is_pending() => Some(ReaderLabel::Loading),
                    Ready => None,
                };
                let mut frame = self.statuses.entry(message.id.clone()).or_default().frame(
                    label,
                    real,
                    motion.motion,
                );
                frame.pending = pending;
                frame.show_chips = !message.attachments.is_empty()
                    && (self.shown_chips.contains(&message.id)
                        || settled
                        || elapsed.map_or(terminal, |elapsed| elapsed >= READER_CHIPS_AFTER));
                if frame.show_chips && self.shown_chips.insert(message.id.clone()) {
                    motion.attachments_arrived(&message.id, settled, now);
                } else if message.attachments.is_empty() {
                    self.shown_chips.remove(&message.id);
                }
                Some((message.id.clone(), frame))
            })
            .collect()
    }

    fn fallback_was_visible(&self, id: &str) -> bool {
        self.fallback_since
            .get(id)
            .is_some_and(|at| at.elapsed() >= reader_body_worker::SHOW_AFTER)
    }

    fn body_height(&self, message: &ConvMessage) -> Option<f32> {
        self.body_probes
            .get(&message.id)
            .map(|slot| slot.get())
            .filter(|height| *height > 0. || self.shown_chips.contains(&message.id))
    }

    fn body_arrival_height(&self, old: &ConvMessage, new: &ConvMessage) -> Option<f32> {
        if !new.attachments.is_empty() && !self.shown_chips.contains(&new.id) {
            None
        } else {
            self.body_height(old)
        }
    }

    fn reconcile_sizes(
        &mut self,
        old: &ConvMessage,
        new: &ConvMessage,
        motion: Motion,
        now: Instant,
    ) {
        use fell_core::ReaderParts::{Listed, Ready};
        if !matches!(old.reader_parts, Listed { .. }) || new.reader_parts != Ready {
            return;
        }
        for part in &new.attachments {
            if let Some(previous) = old.attachments.iter().find(|old| {
                old.section == part.section
                    && old.filename == part.filename
                    && old.mime_type == part.mime_type
            }) {
                let difference = part.size.abs_diff(previous.size);
                let close = difference <= part.size / 10
                    || (difference <= 8 && part.size < 1024 && previous.size < 1024);
                let size = if close { previous.size } else { part.size };
                let transition = (!close).then(|| motion.start(motion::FADE, now)).flatten();
                self.sizes.insert(
                    (new.id.clone(), part.section.clone()),
                    AttachmentSize {
                        size,
                        from: transition.map(|fade| (previous.size, fade)),
                    },
                );
            }
        }
    }
}

#[derive(Clone, Copy)]
struct AttachmentSize {
    size: u64,
    from: Option<(u64, Transition)>,
}

impl ReaderLabel {
    fn failed(formatted: bool) -> Self {
        if formatted {
            Self::FormatFailed
        } else {
            Self::Failed
        }
    }

    fn text(self, retry: &str) -> (String, bool) {
        match self {
            Self::Checking => ("Checking for attachments…".into(), false),
            Self::Formatted => ("Loading formatted version…".into(), false),
            Self::Loading => ("Loading message…".into(), false),
            failure => {
                let reason = match failure {
                    Self::Failed => "Message couldn’t load",
                    Self::FormatFailed => "Formatted version couldn’t load",
                    Self::Unreachable => "Couldn’t reach the server",
                    Self::Offline => "Offline · attachments and formatting not loaded",
                    _ => unreachable!(),
                };
                (format!("{reason} · {retry} retry"), true)
            }
        }
    }
}

#[derive(Default)]
struct PendingBodies {
    /// A read already in flight at the end of a pass can still be stale.
    after: Option<u64>,
    missing: Option<Transition>,
}

impl PendingBodies {
    fn downloading(&self, sync: &SyncKind) -> bool {
        matches!(sync, SyncKind::Syncing { .. }) || self.after.is_some()
    }

    fn wait_for_read(&mut self, generation: u64) {
        self.after = Some(generation);
        self.missing = None;
    }

    fn applied(&mut self, generation: u64, animate: bool, motion: Motion, now: Instant) {
        if self.after.is_some_and(|after| generation > after) {
            self.settle(animate, motion, now);
        }
    }

    fn settle(&mut self, animate: bool, motion: Motion, now: Instant) {
        if self.after.take().is_some() && animate {
            self.missing = motion.start(motion::FADE, now);
        }
    }

    fn fade(&self, now: Instant) -> Option<f32> {
        self.missing
            .filter(|transition| transition.running(now))
            .map(|transition| transition.progress(now))
    }
}

impl BodyRefresh {
    fn is_empty(&self) -> bool {
        self.messages.is_none() && self.rich.is_empty()
    }

    fn apply(
        self,
        session: &mut Session,
        motion: &mut InboxMotion,
        now: Instant,
        height: impl Fn(usize) -> Option<f32>,
        downloading: bool,
        reader: &mut ReaderBodies,
    ) {
        let mut rich = self.rich;
        if let Some((mut messages, _)) = self.messages {
            for message in &mut messages {
                if let Some(ready) = rich.remove(&message.id) {
                    message.rich = ready;
                }
            }
            let changed = present::bodies_filled(&session.messages, &messages)
                .expect("a queued reread keeps the same message order");
            for index in changed {
                let old = &session.messages[index];
                let new = &messages[index];
                let id = &new.id;
                reader.reconcile_sizes(old, new, motion.motion, now);
                if !old.expanded {
                    continue;
                }
                let managed = reader.body_probes.contains_key(id);
                if !managed && old.attachments.is_empty() && !new.attachments.is_empty() {
                    motion.attachments_arrived(id, false, now);
                }
                let prepared =
                    matches!(new.rich, Rich::Html(_) | Rich::PlainPart(_)) && new.rich != old.rich;
                if old.rich == Rich::PendingWeb && prepared {
                    motion.reader_body_arrived(
                        id,
                        reader.body_arrival_height(old, new),
                        Some(old.body.clone()),
                        now,
                    );
                } else if managed {
                    // Metadata and a staged HTML read leave the displayed text
                    // and the existing chips unchanged.
                    if prepared || (!new.rich.is_pending() && old.body != new.body) {
                        let height = reader.body_arrival_height(old, new);
                        let outgoing =
                            (prepared && reader.fallback_was_visible(id)).then(|| old.body.clone());
                        motion.reader_body_arrived(id, height, outgoing, now);
                    }
                } else {
                    let placeholder = (old.body_state == fell_core::BodyState::Pending
                        && new.body_state != fell_core::BodyState::Pending)
                        .then_some(downloading);
                    motion.body_arrived(id, height(index), placeholder, now);
                }
            }
            session.refresh_same_messages(messages);
        } else {
            for (index, message) in session.messages.iter_mut().enumerate() {
                if let Some(ready) = rich.remove(&message.id)
                    && ready != message.rich
                {
                    if message.expanded {
                        if message.rich == Rich::PendingWeb
                            || reader.body_probes.contains_key(&message.id)
                        {
                            let outgoing = ((message.rich == Rich::PendingWeb
                                || reader.fallback_was_visible(&message.id))
                                && matches!(ready, Rich::Html(_) | Rich::PlainPart(_)))
                            .then(|| message.body.clone());
                            motion.reader_body_arrived(
                                &message.id,
                                reader.body_arrival_height(message, message),
                                outgoing,
                                now,
                            );
                        } else {
                            motion.body_arrived(&message.id, height(index), None, now);
                        }
                    }
                    message.rich = ready;
                }
            }
        }
    }
}

/// One thread's messages as the conversation shows them, with whether
/// each has its body yet. `shown`: the account address, its folder roles
/// and names, and the folder the list shows ([`present::conversation`]).
pub fn read_conversation(
    store: &fell_core::Store,
    account: &AccountId,
    thread: &ThreadId,
    shown: (&str, &FolderRoles, &[String], &str),
) -> Result<Vec<ConvMessage>, fell_core::Error> {
    let (me, roles, names, viewing) = shown;
    let messages = store.thread_messages(account, thread)?;
    let states = store.thread_reader_states(account, thread)?;
    let muted = store.thread_muted(account, thread)?;
    let wake_at = messages
        .iter()
        .filter_map(|message| message.snooze_until)
        .max();
    let scope = if muted || wake_at.is_some() {
        ""
    } else {
        viewing
    };
    let joined = store.thread_subject_joins(account, thread)?;
    let merged = store.thread_manual_merges(account, thread)?;
    let mut view = present::conversation(&messages, me, roles, names, scope);
    for (message, stored) in view.iter_mut().zip(&messages) {
        message.muted = muted;
        message.wake_at = wake_at;
        let (state, parts) = states
            .get(&message.id)
            .copied()
            .unwrap_or((fell_core::BodyState::Stored, fell_core::ReaderParts::Ready));
        message.joined_by_subject = joined.contains(&stored.headers.message_id);
        message.merged_by_you = merged.contains(&stored.headers.message_id);
        message.body_state = state;
        message.reader_parts = parts;
        if state == fell_core::BodyState::Stored
            && roles.is(FolderRole::Drafts, viewing)
            && stored
                .folders
                .iter()
                .any(|folder| roles.is(FolderRole::Drafts, folder))
            && let Some(body) = store.editable_draft_body(
                account,
                stored.headers.message_id.as_str(),
                stored.body_text.as_deref(),
            )?
        {
            message.body = present::draft_reader_body(&body, &stored.headers.subject);
            message.snippet = present::markdown_snippet(&body, &stored.headers.subject);
        }
        if stored.has_attachment
            || matches!(
                message.reader_parts,
                fell_core::ReaderParts::Listed { .. } | fell_core::ReaderParts::Unavailable { .. }
            )
        {
            let parts = store.message_attachments(account, &stored.headers.message_id)?;
            message.attachments = attachments::visible_parts(parts.unwrap_or_default());
        }
    }
    Ok(view)
}

#[allow(clippy::too_many_arguments)]
fn conversation(
    theme: &Theme,
    session: &Session,
    subject: String,
    motion: &InboxMotion,
    now: Instant,
    // `None`: a copy drawn unseen, which neither scrolls nor takes the wheel.
    scroll: Option<ScrollHandle>,
    columns: ReaderColumns,
    live: Live,
    frame: &ConvFrame,
    window: &Window,
    cx: &mut Context<Inbox>,
) -> gpui::Stateful<gpui::Div> {
    // The card under the cursor shows it as much as the pane is focused,
    // so on Enter and Esc its background turns with the focus edge.
    let leaving = frame.leaving.as_ref();
    let (columns, focus, message_cursor) = leaving.map_or_else(
        || {
            (
                columns,
                motion.focus_edge(session.pane, now),
                session.message_cursor,
            )
        },
        |(reader, _)| {
            (
                reader.layout.columns,
                reader.layout.focus,
                reader.layout.message_cursor,
            )
        },
    );
    let (subject, shown, opacity) = match leaving {
        Some((reader, exit)) => (reader.subject.clone(), reader.messages.as_slice(), *exit),
        None => (subject, session.messages.as_slice(), 1.0),
    };
    let live = Live(live.0 && leaving.is_none());
    // A cold account and its first thread can arrive together. Share their
    // lower opacity so two fades do not multiply into an almost empty frame.
    let arrival = leaving.map_or_else(
        || motion.arrival(now).min(frame.account_opacity.unwrap_or(1.)),
        |(reader, _)| reader.arrival,
    );
    let chip_probe = (live.0 && frame.reveal_attachment).then(LayoutSlot::default);
    let hold = frame
        .anchor
        .filter(|_| leaving.is_none() && scroll.is_some() && chip_probe.is_none())
        .map(|anchor| MessageProbes::new(anchor, shown.len(), frame.return_glide));
    let collapsed_rows = OnceCell::new();
    let opening = frame.opening_card.filter(|opening| {
        opening.pending
            || (opening.entrance < 1.
                && matches!(shown, [message] if message.expanded)
                && frame.agent_note.is_none())
    });
    let retained = !frame.preview_current
        && !opening.is_some_and(|opening| opening.pending)
        && session.search.is_some()
        && !subject.is_empty();
    let title_opacity = if leaving.is_some() {
        arrival
    } else {
        frame.title_opacity.map_or(arrival, |title| {
            title.min(frame.account_opacity.unwrap_or(1.))
        })
    };
    let selection = frame
        .selection
        .clone()
        .zip(frame.now)
        .filter(|_| live.0 && scroll.is_some());
    // The thread title precedes the focused card in reading order. A
    // press on it takes the reader's keys and keeps the message cursor.
    let title_message = shown.get(message_cursor);
    let focus_title = title_message.filter(|_| selection.is_some()).map(|_| {
        cx.listener(|inbox, _, window, cx| {
            window.focus(&inbox.focus);
            inbox.cancel_pending_keys(cx);
            inbox.focus_message(inbox.session.message_cursor);
            cx.notify();
        })
    });
    let render_title = |title: &str, selectable: bool| {
        let title_width = columns.reflow.map_or(f32::INFINITY, |_| {
            let style = conversation_line_style(window, theme, px(theme.ui_px + 11.0));
            line_px_with_style(window, &style, title, FontWeight::BOLD).ceil() + 4.0
        });
        columns.flow(
            |columns| ReaderColumn {
                width: columns.header.width.min(title_width),
                ..columns.header
            },
            |_, active| {
                let text = div().child(header_subject(
                    title,
                    mail_body::palette(theme),
                    title_message
                        .filter(|_| selectable && active)
                        .map(|message| message.id.as_str()),
                ));
                #[cfg(test)]
                let text = text.when(active, |text| {
                    let title = title.to_owned();
                    text.on_children_prepainted(move |_, _, _| {
                        tests::READER_TITLES.with_borrow_mut(|drawn| drawn.push(title.clone()));
                    })
                });
                text.into_any_element()
            },
        )
    };
    let padding = frame.tail_padding.as_ref().filter(|_| scroll.is_some());
    let regroup = frame.regroup.as_ref().filter(|_| leaving.is_none());
    let split_hint = (session.discovers(Action::SplitThread)
        && (regroup.is_some()
            || shown
                .iter()
                .any(|message| message.joined_by_subject || message.merged_by_you)))
    .then(|| keymap::binding_text(&session.keymap, Action::SplitThread))
    .filter(|key| !key.is_empty())
    .map(|key| format!(" · {key}"));
    let mut draw_message = |slot, message: &ConvMessage, cursor, live: Live| {
        let marker = message.grouping_marker();
        let previous = regroup.and_then(|frame| {
            frame
                .previous_markers
                .get(&message.id)
                .map(|text| (text, frame.progress))
        });
        let marker = GroupingMarker {
            current: marker.as_deref(),
            previous: previous.and_then(|(text, _)| text.as_deref()),
            progress: previous.map_or(1., |(_, progress)| progress),
            hint: split_hint.as_deref(),
            hint_alpha: cursor,
        };
        if message.expanded {
            let fill = expanded_card_fill(theme, cursor);
            expanded_message(
                theme,
                session,
                message,
                slot,
                (cursor, fill, marker),
                columns,
                live,
                frame,
                chip_probe.as_ref().filter(|_| live.0),
                window,
                cx,
            )
        } else {
            collapsed_message(
                theme,
                message,
                slot,
                (cursor, marker),
                columns,
                collapsed_rows
                    .get_or_init(|| CollapsedRows::new(window, theme, columns.card.width)),
                frame,
                live,
                window,
                cx,
            )
        }
    };
    let cards = frame
        .warm_card
        .map_or(0..=shown.len(), |(index, _)| index..=index);
    let mut messages = Vec::with_capacity(cards.clone().count());
    for index in cards {
        let closing = regroup.and_then(|frame| {
            let cards = frame.departing.get(&index)?;
            let opacity = 1. - (1.6 * frame.progress).min(1.);
            let height: f32 = cards.iter().map(|card| card.height).sum();
            Some(
                div()
                    .id(gpui::ElementId::named_usize("regroup-departures", index))
                    .h(px(height * (1. - frame.progress)))
                    .flex_none()
                    .overflow_hidden()
                    .children((opacity > 0.).then(|| {
                        div()
                            .opacity(opacity)
                            .children(cards.iter().enumerate().map(|(index, card)| {
                                // Departing cards paint without registering reader links.
                                draw_message(
                                    (ElementId::named_usize("regroup-message", index), index),
                                    &card.message,
                                    0.,
                                    Live(false),
                                )
                            }))
                    })),
            )
        });
        if let Some(message) = shown.get(index) {
            let focused = !frame.hide_message_cursor && message_cursor == index;
            let cursor = if focused { focus } else { 0. };
            // Retain link focus when regrouping shifts the card's position.
            let id = ElementId::from((ElementId::from("message"), message.id.clone()));
            let block = draw_message((id, index), message, cursor, live);
            let block = if index == 0 {
                div()
                    .pt(px(CONVERSATION_TOP_PX))
                    .child(block)
                    .into_any_element()
            } else {
                block
            };
            let added = regroup.filter(|frame| frame.arriving.contains(&message.id));
            let block = if let Some(alpha) = frame.card_alphas.get(&message.id) {
                div().opacity(*alpha).child(block).into_any_element()
            } else {
                block
            };
            let block = if let Some(added) = added {
                GrowingMessage {
                    inner: div()
                        .opacity(added.progress)
                        .child(block)
                        .into_any_element(),
                    width: px(columns.pane_right + 2. * MESSAGE_PAD_PX),
                    from: 0.,
                    progress: added.progress,
                    gap: px(if message.expanded {
                        MESSAGE_GAP_PX * added.progress
                    } else {
                        0.
                    }),
                }
                .into_any_element()
            } else {
                match frame.heights.get(&message.id) {
                    Some(&(from, progress))
                        if progress < 1.0
                            && message.expanded
                            && !frame.body_probes.contains_key(&message.id) =>
                    {
                        GrowingMessage {
                            inner: block,
                            width: px(columns.pane_right + 2. * MESSAGE_PAD_PX),
                            from,
                            progress,
                            gap: px(MESSAGE_GAP_PX),
                        }
                        .into_any_element()
                    }
                    _ => block,
                }
            };
            let block = if let Some(padding) = padding.filter(|_| index + 1 == shown.len()) {
                padding.wrap_newest(block)
            } else {
                block
            };
            let block = match &hold {
                Some(probes) => probes.wrap(index, block),
                None => block,
            };
            messages.push(if let Some(closing) = closing {
                div().child(closing).child(block).into_any_element()
            } else {
                block
            });
        } else if let Some(closing) = closing {
            messages.push(closing.into_any_element());
        }
    }
    let content = div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .when(!subject.is_empty(), |pane| {
            pane.child(
                div()
                    .pt(px(22.))
                    .pb(px(14.))
                    .text_size(px(theme.ui_px + 11.0))
                    .font_weight(FontWeight::BOLD)
                    .line_height(px(theme.ui_px + 16.0))
                    .border_b(px(1.))
                    .border_color(rgb(theme.border))
                    .child(
                        div()
                            .relative()
                            .px(px(CONVERSATION_PAD_PX + MESSAGE_PAD_PX))
                            .when(title_opacity < 1.0, |text| text.opacity(title_opacity))
                            .map(|title| {
                                let swap = regroup
                                    .and_then(|fade| fade.title.as_ref())
                                    .filter(|(old, _)| !old.is_empty() && old != &subject);
                                let (incoming, outgoing) = match swap {
                                    Some((old, motion::SwapFrame::Leaving(alpha))) => {
                                        (0., Some((old, *alpha)))
                                    }
                                    Some((_, motion::SwapFrame::Arriving(alpha))) => (*alpha, None),
                                    None => (1., None),
                                };
                                let selectable = selection.is_some() && incoming > 0.;
                                let incoming = div()
                                    .opacity(incoming)
                                    .child(render_title(&subject, selectable));
                                let incoming = match title_message.filter(|_| selectable) {
                                    Some(message) => crate::render::selection_group(
                                        message.id.clone(),
                                        crate::render::copy_region(
                                            "subject",
                                            crate::render::CopyTarget::subject(&subject),
                                            theme.background,
                                            incoming.into_any_element(),
                                        ),
                                    )
                                    .into_any_element(),
                                    None => incoming.into_any_element(),
                                };
                                title
                                    .when_some(focus_title, |title, focus| {
                                        title.on_mouse_down(MouseButton::Left, focus)
                                    })
                                    .child(incoming)
                                    .children(outgoing.map(|(old, alpha)| {
                                        div()
                                            .absolute()
                                            .top_0()
                                            .left(px(CONVERSATION_PAD_PX + MESSAGE_PAD_PX))
                                            .right(px(CONVERSATION_PAD_PX + MESSAGE_PAD_PX))
                                            .opacity(alpha)
                                            .child(render_title(old, false))
                                    }))
                            }),
                    ),
            )
        })
        .children(
            frame
                .pin
                .zip(frame.agent_note.as_ref())
                .map(|(mut pin, note)| {
                    pin.alpha *= arrival;
                    pin.divider *= arrival;
                    agent_notes::pinned_header(
                        theme,
                        session,
                        columns,
                        note,
                        frame.note_expanded_in_band,
                        pin,
                        live,
                        cx,
                    )
                }),
        )
        .child(match leaving {
            Some((reader, _)) => div()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(
                    div()
                        .relative()
                        .top(px(reader.offset))
                        .px(px(CONVERSATION_PAD_PX))
                        .opacity(arrival)
                        .children(messages),
                )
                .into_any_element(),
            None => {
                let note = frame
                    .agent_note
                    .as_ref()
                    .filter(|_| !session.messages.is_empty())
                    .map(|note| {
                        agent_notes::slot(
                            theme,
                            session,
                            columns,
                            note,
                            !frame.note_details_only,
                            frame.pin.is_some(),
                            live,
                            window,
                            cx,
                        )
                    })
                    .map(IntoElement::into_any_element);
                let body = conversation_body(
                    note.into_iter().chain(messages),
                    scroll.clone(),
                    hold,
                    (
                        leaving
                            .is_none()
                            .then(|| {
                                frame.web.values().find_map(|web| {
                                    web.continuation.clone().map(BodyLanding::Continuation)
                                })
                            })
                            .flatten()
                            .or_else(|| chip_probe.map(BodyLanding::Attachment)),
                        frame.body_scroll.clone(),
                    ),
                    padding,
                    arrival,
                    frame.frames.clone(),
                );
                if let Some(opening) = opening {
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .child(opening_reader_card(theme, columns, focus, opening))
                        .child(body)
                        .into_any_element()
                } else {
                    body
                }
            }
        })
        .into_any_element();
    let content = match selection {
        Some(((state, (color, head), motion), now)) => {
            crate::render::SelectionScope::new(state, content, (now, motion), color, scroll)
                .head_color(head)
                .copy_buttons(copy_button_colors(theme), {
                    let inbox = cx.weak_entity();
                    std::rc::Rc::new(move |target, _, cx| {
                        let _ = inbox.update(cx, |inbox, cx| {
                            // Never write an empty string over the clipboard.
                            if target.is_empty() {
                                inbox.nothing_to_copy(target.nothing(), cx);
                            } else {
                                inbox.copy_text(target.text(), target.notice(), cx);
                            }
                        });
                    })
                })
                .into_any_element()
        }
        None => content,
    };
    div()
        .id("conversation")
        .relative()
        .when(opacity < 1.0, |pane| pane.opacity(opacity))
        .when(leaving.is_some(), |pane| pane.bg(rgb(theme.background)))
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .flex()
        .flex_col()
        .overflow_hidden()
        .border_l(px(CONVERSATION_RULE_PX))
        .border_color(rgb(motion::mix(
            theme.background,
            theme.accent,
            focus * (1.0 - columns.progress),
        )))
        .child(content)
        .when(retained, |pane| {
            pane.child(preview_shield(
                theme,
                leaving.is_none() && session.search_results_current() && !frame.quiet_preview,
            ))
        })
}

/// Reserve the first card's space until we have its real headers and body.
fn opening_reader_card(
    theme: &Theme,
    columns: ReaderColumns,
    focus: f32,
    opening: OpeningCard,
) -> gpui::Div {
    let fill = expanded_card_fill(theme, focus);
    let alpha = if opening.pending {
        1.
    } else {
        ((1. - opening.entrance) / (1. - motion::ARRIVE_FROM)).clamp(0., 1.)
    };
    let card = div()
        .absolute()
        .top(px(CONVERSATION_TOP_PX))
        .left(px(CONVERSATION_PAD_PX + columns.card.inset))
        .w(px(columns.card.width + 2. * MESSAGE_PAD_PX))
        .h(px(20. + 3. * fell_render::reader_line_height(theme.ui_px)))
        .rounded_md()
        .bg(rgb(fill))
        .opacity(alpha)
        .when(focus > 0., |card| {
            card.border_1()
                .border_color(rgb(motion::mix(fill, theme.accent, focus)))
        })
        .when(opening.notice > 0., |card| {
            card.child(
                div()
                    .absolute()
                    .top(px(14. + fell_render::reader_line_height(theme.ui_px)))
                    .right(px(MESSAGE_PAD_PX))
                    .text_color(rgb(theme.dimmed))
                    .text_size(px(theme.ui_px - 1.))
                    .opacity(opening.notice)
                    .child("Loading message…"),
            )
        });
    #[cfg(test)]
    let card = card.on_children_prepainted(|_, _, _| {
        tests::READER_OPENING_CARDS.with(|count| count.set(count.get() + 1));
    });
    card
}

/// The reader's copy buttons: as quiet as the address beside them until
/// the pointer reaches one.
fn copy_button_colors(theme: &Theme) -> crate::render::CopyColors {
    let fills = [theme.background, theme.surface];
    let readable = |color| crate::theme::ensure_all(color, &fills, crate::theme::TEXT_CONTRAST);
    crate::render::CopyColors {
        icon: readable(theme.dimmed),
        hover_icon: readable(theme.foreground),
        hover_fill: theme.recipient_selection,
        done: crate::theme::ensure_all(theme.accent, &fills, crate::theme::LINK_TEXT_CONTRAST),
    }
}

fn expanded_card_fill(theme: &Theme, focus: f32) -> u32 {
    motion::mix(
        theme.background,
        theme.surface,
        motion::lerp(0.4, 1.0, focus),
    )
}

enum BodyLanding {
    Attachment(LayoutSlot),
    Continuation(Continuation),
}

fn conversation_body(
    children: impl IntoIterator<Item = gpui::AnyElement>,
    scroll: Option<ScrollHandle>,
    hold: Option<MessageProbes>,
    (landing, bodies): (Option<BodyLanding>, Option<BodyScrollHold>),
    tail_padding: Option<&ReaderTailPadding>,
    arrival: f32,
    frames: Option<SharedFrameLog>,
) -> gpui::AnyElement {
    let bottom = tail_padding.map_or(
        px(CONVERSATION_BOTTOM_PX),
        ReaderTailPadding::bottom_padding,
    );
    let resize = tail_padding
        .map(|padding| padding.viewport)
        .zip(scroll.clone());
    let body = div()
        .when_some(resize, |body, (height, scroll)| {
            body.on_children_prepainted(move |_, window, _| {
                if scroll.bounds().size.height != height {
                    window.request_animation_frame();
                }
            })
        })
        .id("conversation-scroll")
        .flex_1()
        .min_h(px(0.))
        .map(|body| match &scroll {
            Some(scroll) => body.overflow_y_scroll().track_scroll(scroll),
            None => body.overflow_hidden(),
        })
        .px(px(CONVERSATION_PAD_PX))
        .pb(bottom)
        .when(arrival < 1.0, |body| body.opacity(arrival))
        .children(children)
        .into_any_element();
    let Some(scroll) = scroll else {
        return body;
    };
    let mut landing = match (hold, landing) {
        (_, Some(BodyLanding::Continuation(continuation))) => {
            LandingHold::continue_body(body, scroll, continuation, frames)
        }
        (Some(hold), _) => hold.hold(body, scroll, bottom, frames),
        (_, Some(BodyLanding::Attachment(probe))) => {
            LandingHold::reveal(body, scroll, probe, frames)
        }
        _ if bodies.is_some() => LandingHold::reveal(body, scroll, LayoutSlot::default(), frames),
        _ => return body,
    };
    landing.bodies = bodies;
    landing.into_any_element()
}

fn preview_shield(theme: &Theme, show_feedback: bool) -> impl IntoElement {
    div()
        .id("retained-preview")
        .absolute()
        .size_full()
        .top_0()
        .left_0()
        .occlude()
        .when(show_feedback, |shield| {
            shield.child(
                div()
                    .absolute()
                    .top(px(4.))
                    .right(px(16.))
                    .text_size(px(theme.ui_px - 1.0))
                    .text_color(rgb(theme.dimmed))
                    .bg(rgb(theme.background))
                    .child("Updating preview…"),
            )
        })
}

/// Conversation elements measure during render, before the root's font is active.
fn conversation_line_style(window: &Window, theme: &Theme, size: gpui::Pixels) -> TextStyle {
    let mut style = window.text_style();
    style.font_size = size.into();
    if let Some(family) = &theme.ui_family {
        style.font_family = SharedString::from(family.clone());
    }
    style
}

/// Give the date its own space while the leading fields ellipsize.
fn message_date_row<T: Styled + ParentElement>(
    row: T,
    gap: f32,
    leading: gpui::Div,
    date: Option<gpui::Div>,
) -> T {
    row.flex()
        .items_center()
        .gap(px(gap))
        .child(div().flex_1().min_w_0().overflow_hidden().child(leading))
        .children(date)
}

#[derive(Default)]
struct GroupingMarker<'a> {
    current: Option<&'a str>,
    previous: Option<&'a str>,
    progress: f32,
    hint: Option<&'a str>,
    hint_alpha: f32,
}

impl GroupingMarker<'_> {
    fn render(
        &self,
        room: f32,
        shape_label: impl Fn(&str) -> Option<gpui::ShapedLine>,
        shape_hint: impl Fn(&str) -> Option<gpui::ShapedLine>,
        line_height: gpui::Pixels,
    ) -> Option<(gpui::Div, f32)> {
        if self.current.is_none() && self.previous.is_none() {
            return None;
        }
        let hint = self.hint.and_then(shape_hint);
        let fit = |text| {
            let line = shape_label(text)?;
            let width = f32::from(line.width).ceil();
            if width > room {
                return None;
            }
            let hint = hint
                .as_ref()
                .filter(|hint| (line.width + hint.width).ceil() <= px(room));
            let slot = hint.map_or(width, |hint| f32::from(line.width + hint.width).ceil());
            let label = div()
                .flex()
                .child(paint_shaped_text(line, line_height, false))
                .children(hint.filter(|_| self.hint_alpha > 0.).map(|hint| {
                    div().opacity(self.hint_alpha).child(paint_shaped_text(
                        hint.clone(),
                        line_height,
                        false,
                    ))
                }));
            Some((label, slot))
        };
        let current = self.current.and_then(&fit);
        let previous = self.previous.filter(|_| self.progress < 1.).and_then(&fit);
        let slot = motion::lerp(
            previous.as_ref().map_or(0., |(_, width)| *width),
            current.as_ref().map_or(0., |(_, width)| *width),
            self.progress,
        );
        let label = div().relative().w(px(slot)).flex_none().overflow_hidden();
        let label = match (current, previous) {
            (Some((current, _)), previous) => label
                .child(div().opacity(self.progress).child(current))
                .children(previous.map(|(line, _)| {
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .opacity(1. - self.progress)
                        .child(line)
                })),
            (None, Some((previous, _))) => label.opacity(1. - self.progress).child(previous),
            (None, None) => return None,
        };
        Some((label, slot))
    }
}

#[allow(clippy::too_many_arguments)]
fn collapsed_message(
    theme: &Theme,
    message: &ConvMessage,
    (id, index): (ElementId, usize),
    (cursor, marker): (f32, GroupingMarker<'_>),
    columns: ReaderColumns,
    rows: &CollapsedRows,
    frame: &ConvFrame,
    live: Live,
    window: &Window,
    cx: &mut Context<Inbox>,
) -> gpui::AnyElement {
    let now = now_unix();
    let mut date = present::relative_date(now, message.date_unix);
    let dimmed = motion::mix(theme.dimmed, theme.on_selection, cursor);
    let (body, outgoing) = frame.body_labels(message);
    let missing = (message.body_state == fell_core::BodyState::TooLarge)
        .then(|| present::missing_body_line(message.body_state, frame.syncing))
        .flatten();
    let snippet = missing.as_deref().unwrap_or(&message.snippet);
    let measure =
        |text: &str| line_px_with_style(window, &rows.style, text, FontWeight::NORMAL).ceil();
    let snippet_preview = if snippet.is_empty() {
        0.
    } else {
        rows.snippet_preview
    };
    let mut date_w = measure(&date);
    let date_limit = if rows.align_senders {
        (rows.room - COLLAPSED_SENDER_PX - snippet_preview).max(0.)
    } else {
        rows.room
    };
    if !rows.align_senders || date_w > date_limit {
        let compact = present::compact_relative_date(now, message.date_unix);
        let width = measure(&compact);
        if width < date_w {
            date = compact;
            date_w = width;
        }
    }
    let date_w = date_w.min(date_limit);
    let remaining = rows.room - date_w;
    let sender_budget = if rows.align_senders {
        COLLAPSED_SENDER_PX
    } else {
        collapsed_sender_budget(
            remaining,
            rows.sender_ellipsis,
            rows.snippet_ellipsis,
            snippet_preview,
        )
    };
    let clip = |text: &str, width, weight| {
        clip_shaped(window, &rows.style, text, width, weight, None)
            // The clipping helper can return a lone ellipsis at any width.
            .filter(|line| line.width <= px(width))
    };
    let sender = message
        .sender
        .contains(['\r', '\n', '\u{2028}', '\u{2029}'])
        .then(|| present::one_line(&message.sender));
    let sender = clip(
        sender.as_deref().unwrap_or(&message.sender),
        sender_budget,
        FontWeight::MEDIUM,
    );
    // Keep the aligned column in wide panes. In narrow ones, let a short
    // sender give its unused pixels to the preview.
    let sender_w = if rows.align_senders {
        sender_budget
    } else {
        sender
            .as_ref()
            .map_or(0., |line| f32::from(line.width).ceil())
    };
    let marker_room = (remaining - sender_w).max(0.);
    let marker = marker.render(
        marker_room,
        |text| {
            clip_shaped(
                window,
                &rows.style,
                text,
                marker_room,
                FontWeight::NORMAL,
                Some(dimmed),
            )
        },
        |text| shape_ui_line(window, &rows.style, text, FontWeight::NORMAL, Some(dimmed)),
        rows.style.line_height_in_pixels(window.rem_size()),
    );
    let mark_w = marker.as_ref().map_or(0., |(_, width)| width + rows.gap);
    let snippet_w = (remaining - sender_w - mark_w).max(0.);
    let dates = columns.date_column();
    let row = div()
        .id(id)
        .h(px(40.))
        .ml(px(dates.inset - MESSAGE_PAD_PX))
        .w(px(dates.width + 2.0 * MESSAGE_PAD_PX))
        .min_w(px(0.))
        .px(px(MESSAGE_PAD_PX))
        .overflow_hidden()
        .rounded_md()
        .bg(rgb(motion::mix(theme.background, theme.selection, cursor)))
        .text_color(rgb(motion::mix(
            theme.foreground,
            theme.on_selection,
            cursor,
        )))
        .when(live.0, |row| {
            row.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |inbox, _, window, cx| {
                    if !inbox.search_conversation_live() {
                        return;
                    }
                    window.focus(&inbox.focus);
                    inbox.cancel_pending_keys(cx);
                    inbox.focus_message(index);
                    if let Some(message) = inbox.session.messages.get_mut(index) {
                        message.expanded = true;
                    }
                    cx.notify();
                }),
            )
        });
    let leading = div()
        .flex()
        .items_center()
        .gap(px(rows.gap))
        .child(
            div()
                .w(px(sender_w))
                .flex_none()
                .whitespace_nowrap()
                .font_weight(FontWeight::MEDIUM)
                .children(sender.map(|line| line.text)),
        )
        .children(marker.map(|(label, _)| label))
        .when(snippet_w > 0., |leading| {
            leading.child(
                div()
                    .w(px(snippet_w))
                    .flex_none()
                    .relative()
                    .whitespace_nowrap()
                    .text_color(rgb(dimmed))
                    .child(div().opacity(body).children(
                        clip(snippet, snippet_w, FontWeight::NORMAL).map(|line| line.text),
                    ))
                    .children(
                        outgoing
                            .and_then(|line| clip(&line, snippet_w, FontWeight::NORMAL))
                            .map(|line| {
                                div()
                                    .absolute()
                                    .left_0()
                                    .top_0()
                                    .opacity(1. - body)
                                    .child(line.text)
                            }),
                    ),
            )
        });
    message_date_row(
        row,
        rows.gap,
        leading,
        Some(
            div()
                .w(px(date_w))
                .flex_none()
                .whitespace_nowrap()
                .text_right()
                .text_color(rgb(dimmed))
                .children(clip(&date, date_w, FontWeight::NORMAL).map(|line| line.text)),
        ),
    )
    .into_any_element()
}

#[derive(PartialEq, Eq, Hash)]
struct ReaderAddressKey {
    address: String,
    font: gpui::Font,
    size: u32,
    color: u32,
    width: u32,
    min_local: usize,
}

type ReaderAddressLines = HashMap<ReaderAddressKey, Option<gpui::ShapedLine>>;

thread_local! {
    // A header is rebuilt on every animation frame, even when the width
    // and address are unchanged. Keep both visible fits and hidden stubs.
    static READER_ADDRESSES: RefCell<ReaderAddressLines> = RefCell::default();
}

fn clip_address(
    window: &Window,
    style: &TextStyle,
    address: &str,
    room: f32,
    color: u32,
    min_local: usize,
) -> Option<gpui::ShapedLine> {
    if room <= 0.0 || address.is_empty() {
        return None;
    }
    let fit = || {
        fit_reader_address(address, min_local, |text| {
            shape_ui_line(window, style, text, FontWeight::NORMAL, Some(color))
                .filter(|line| f32::from(line.width).ceil() <= room)
        })
    };
    if address.len() > 2048 {
        return fit();
    }
    let mut font = style.font();
    font.weight = FontWeight::NORMAL;
    let key = ReaderAddressKey {
        address: address.to_owned(),
        font,
        size: f32::from(style.font_size.to_pixels(window.rem_size())).to_bits(),
        color,
        width: room.to_bits(),
        min_local,
    };
    READER_ADDRESSES.with_borrow_mut(|cache| {
        if let Some(line) = cache.get(&key) {
            return line.clone();
        }
        let line = fit();
        if cache.len() >= 1024 {
            cache.clear();
        }
        cache.insert(key, line.clone());
        line
    })
}

fn fit_reader_address<T>(
    address: &str,
    min_local: usize,
    fit: impl Fn(&str) -> Option<T>,
) -> Option<T> {
    if let Some(full) = fit(address) {
        return Some(full);
    }
    let (local, domain) = address.rsplit_once('@')?;
    if domain.is_empty() {
        return None;
    }
    // A clipped address keeps the whole domain and enough ink to be useful.
    let minimum = 8usize
        .saturating_sub(1 + domain.graphemes(true).count())
        .max(min_local);
    let ends: Vec<_> = local
        .grapheme_indices(true)
        .skip(minimum)
        .map(|(end, _)| end)
        .filter(|&end| !local[..end].ends_with(['.', '-', '_']))
        .collect();
    let candidate = |end| format!("{}…@{domain}", &local[..end]);
    let count = ends.partition_point(|&end| fit(&candidate(end)).is_some());
    fit(&candidate(*ends.get(count.checked_sub(1)?)?))
}

const MESSAGE_HEADER_GAP_PX: f32 = 10.0;

fn expanded_header_gaps([sender, email, ..]: [f32; 4]) -> f32 {
    // The status group also acts as the spacer before the date when empty.
    (1 + usize::from(sender > 0.0) + usize::from(email > 0.0)) as f32 * MESSAGE_HEADER_GAP_PX
}

fn expanded_header_widths(width: f32, fields: [f32; 4]) -> [f32; 4] {
    // Subtracting a fractional badge width can put a fully fitting address
    // just under its measured width, where rounding down would truncate it.
    if width >= fields.iter().sum::<f32>() + expanded_header_gaps(fields) {
        return fields;
    }
    let [sender, email, triage, date] = fields;
    let date = date.min(width);
    let room = (width - date - expanded_header_gaps([sender, 0., triage, date])).max(0.0);
    let email_gap = if email > 0.0 {
        MESSAGE_HEADER_GAP_PX
    } else {
        0.0
    };
    // Let whole labels use any spare room beside the identity. When they
    // compete for space, keep enough room for the sender.
    let triage_room = (room - sender - email - email_gap).max(room * 0.6);
    let triage = if triage <= triage_room { triage } else { 0.0 };
    let identity = room - triage;
    let sender = sender.min(identity);
    let email = email.min((identity - sender - email_gap).max(0.0));
    [sender, email, triage, date]
}

fn expanded_header_flow(
    columns: ReaderColumns,
    fields: [f32; 4],
    layer: impl FnMut(f32, bool) -> gpui::AnyElement,
) -> gpui::AnyElement {
    // A header that fits both modes keeps one layer, just like a short subject.
    let full_width = fields.iter().sum::<f32>() + expanded_header_gaps(fields);
    columns.flow(
        |columns| ReaderColumn {
            width: columns.header.width.min(full_width),
            ..columns.header
        },
        layer,
    )
}

type ReaderStatusSlot<'a> = (&'a ReaderStatusFrame, &'a str);

fn reader_status_width(theme: &Theme, retry: &str, limit: f32, window: &Window) -> f32 {
    let style = conversation_line_style(window, theme, px(13.));
    let (longest, _) = ReaderLabel::Offline.text(retry);
    line_px_with_style(window, &style, &longest, FontWeight::NORMAL)
        .ceil()
        .min(limit.max(0.))
}

fn reader_status_text(
    theme: &Theme,
    (status, retry): ReaderStatusSlot<'_>,
    width: f32,
) -> gpui::Div {
    div()
        .w(px(width))
        .flex_none()
        .relative()
        .h(px(18.))
        .text_right()
        .text_size(px(13.))
        .children(status.layers.into_iter().flatten().map(|(label, alpha)| {
            let (text, failed) = label.text(retry);
            div()
                .absolute()
                .inset_0()
                .opacity(alpha)
                .text_color(rgb(if failed { theme.error } else { theme.dimmed }))
                .truncate()
                .child(text)
        }))
}

struct WebHeaderAction {
    label: &'static str,
    inbox: gpui::WeakEntity<Inbox>,
}

fn expanded_message_header(
    theme: &Theme,
    (message, snoozed_folder, live): (&ConvMessage, bool, Live),
    columns: ReaderColumns,
    status: Option<ReaderStatusSlot<'_>>,
    marker: GroupingMarker<'_>,
    (web_frame, fill, metadata_below, web_action): (
        Option<&web_mail::Frame>,
        u32,
        bool,
        Option<WebHeaderAction>,
    ),
    window: &Window,
) -> gpui::Div {
    let style = conversation_line_style(window, theme, px(theme.ui_px - 1.));
    let sender_style = conversation_line_style(window, theme, px(theme.ui_px));
    // The live reader is built before the inbox font is active. The cached
    // search preview is built inside it, so both need the same themed height.
    let line_height = sender_style.line_height_in_pixels(window.rem_size());
    let now = now_unix();
    let date = present::relative_date(now, message.date_unix);
    let date_width = line_px_with_style(window, &sender_style, &date, FontWeight::NORMAL).ceil();
    let web_alpha = web_action.as_ref().map_or_else(
        || web_frame.and_then(|frame| frame.web_tag).unwrap_or(0.),
        |_| 1.,
    );
    let pending_alpha = web_frame.map_or(0., |frame| frame.pending_tag);
    let tag_color = crate::theme::note_text(theme.dimmed, fill);
    // Grouped mail uses the same label before and during a renderer switch.
    // Other native cards use that room whenever the renderer tag is hidden.
    let grouped = marker.current.is_some() || marker.previous.is_some();
    let reserve_web = web_action.is_some()
        || web_alpha > 0.
        || grouped && web_frame.is_some_and(|frame| frame.web_capable);
    let web = reserve_web
        .then(|| {
            shape_ui_line(
                window,
                &style,
                web_action.as_ref().map_or("web", |action| action.label),
                FontWeight::NORMAL,
                Some(if web_action.is_some() {
                    crate::theme::ensure_all(
                        theme.accent,
                        &[fill],
                        crate::theme::LINK_TEXT_CONTRAST,
                    )
                } else {
                    tag_color
                }),
            )
        })
        .flatten();
    let action_width = web_action.as_ref().map(|_| {
        [web_mail::SIMPLE_VIEW, web_mail::WIDE_VIEW]
            .into_iter()
            .map(|label| line_px_with_style(window, &style, label, FontWeight::NORMAL).ceil())
            .fold(0., f32::max)
    });
    let dots = (reserve_web && web_action.is_none())
        .then(|| shape_ui_line(window, &style, "…", FontWeight::NORMAL, Some(tag_color)))
        .flatten();
    // The renderer tag and grouping marker keep their own space as the tag fades.
    let web_width = web.as_ref().map_or(0., |line| {
        action_width.unwrap_or_else(|| {
            (f32::from(line.width) + dots.as_ref().map_or(0., |dots| f32::from(dots.width))).ceil()
        }) + MESSAGE_HEADER_GAP_PX
    });
    let status_width = status.map_or(0.0, |(_, retry)| {
        reader_status_width(
            theme,
            retry,
            columns.card.width - date_width - web_width - 96.,
            window,
        )
    });
    let sender = present::display_safe(&message.sender);
    let email = present::display_safe(&message.email);
    let wake = message.wake_at.and_then(|at| {
        let text = crate::model::snooze::wake_time(now, at);
        shape_ui_line(
            window,
            &style,
            &format!("Snoozed until {text}"),
            FontWeight::NORMAL,
            Some(theme.dimmed),
        )
    });
    let short_wake = || {
        let at = message.wake_at?;
        let (prefix, text, font_size) = if snoozed_folder {
            (
                "Until",
                crate::model::snooze::toast_time(now, at),
                theme.ui_px - 1.,
            )
        } else {
            (
                "Snoozed ·",
                crate::model::snooze::compact_header_time(now, at),
                (theme.ui_px - 2.).max(11.),
            )
        };
        let style = conversation_line_style(window, theme, px(font_size));
        shape_ui_line(
            window,
            &style,
            &format!("{prefix} {text}"),
            FontWeight::NORMAL,
            Some(theme.dimmed),
        )
    };
    let mute_width = message.muted.then(|| mute_chip_width(theme, window));
    let mute_room = mute_width.map_or(0.0, |width| width + MESSAGE_HEADER_GAP_PX);
    let measure = |style: &TextStyle, text: &str, weight, color| {
        shape_ui_line(window, style, text, weight, Some(color))
            .map_or(0.0, |line| f32::from(line.width).ceil())
    };
    let triage_width = |wake: Option<&gpui::ShapedLine>| {
        mute_room + wake.map_or(0.0, |line| f32::from(line.width).ceil())
    };
    let mut widths = [
        measure(
            &sender_style,
            &sender,
            FontWeight::SEMIBOLD,
            theme.foreground,
        ),
        measure(&style, &email, FontWeight::NORMAL, theme.dimmed),
        triage_width(wake.as_ref()),
        date_width
            + web_width
            + if status.is_some() {
                status_width + MESSAGE_HEADER_GAP_PX
            } else {
                0.
            },
    ];
    // Grouping metadata only uses the room left after the sender and date.
    let marker_room = columns.card.width
        - widths.iter().sum::<f32>()
        - expanded_header_gaps(widths)
        - MESSAGE_HEADER_GAP_PX;
    let shape_marker =
        |text: &str| shape_ui_line(window, &style, text, FontWeight::NORMAL, Some(theme.dimmed));
    let marker = marker.render(marker_room, shape_marker, shape_marker, line_height);
    if let Some((_, width)) = &marker {
        widths[3] += width + MESSAGE_HEADER_GAP_PX;
    }
    let fit = |style: &TextStyle, text: &str, width: f32, weight, color| {
        clip_shaped(window, style, text, width.floor(), weight, Some(color))
            .filter(|line| !line.text.is_empty() && f32::from(line.width).ceil() <= width)
    };
    let leading = expanded_header_flow(columns, widths, |width, active| {
        let layout = |wake: Option<&gpui::ShapedLine>| {
            let triage = triage_width(wake);
            expanded_header_widths(width, [widths[0], widths[1], triage, widths[3]])
        };
        let fits = |line: &gpui::ShapedLine| layout(Some(line))[2] >= triage_width(Some(line));
        let full = wake.clone().filter(fits);
        let wake = match full {
            Some(line) if layout(Some(&line))[0] == widths[0] => Some(line),
            full => short_wake().filter(fits).or(full),
        };
        let [sender_width, email_width, reserved_triage, _] = layout(wake.as_ref());
        let fitted_email =
            clip_address(window, &style, &email, email_width.floor(), theme.dimmed, 1);
        let fitted_sender = fit(
            &sender_style,
            &sender,
            sender_width,
            FontWeight::SEMIBOLD,
            theme.foreground,
        );
        let identity = [
            (
                fitted_sender,
                sender.as_str(),
                "sender-name",
                HeaderPart::Sender,
            ),
            (
                fitted_email,
                email.as_str(),
                "sender-address",
                HeaderPart::SenderAddress,
            ),
        ]
        .into_iter()
        .filter_map(|(line, full, id, part)| {
            line.map(|line| {
                header_line(line, line_height).when(active && live.0, |line| {
                    line.selectable(id.into(), part).full_text(full)
                })
            })
        })
        .collect::<Vec<_>>();
        // The name and address are one person, with one copy button.
        let identity = (!identity.is_empty()).then(|| {
            let identity = div()
                .flex()
                .items_center()
                .gap(px(MESSAGE_HEADER_GAP_PX))
                .children(identity)
                .into_any_element();
            if active && live.0 && !message.email.trim().is_empty() {
                crate::render::copy_region(
                    format!("{}/from", message.id),
                    crate::render::CopyTarget::person(
                        message.sender_name.as_deref(),
                        &message.email,
                    ),
                    fill,
                    identity,
                )
            } else {
                identity
            }
        });
        let row = div()
            .flex()
            .items_center()
            .gap(px(MESSAGE_HEADER_GAP_PX))
            .children(identity)
            .children(wake.map(|line| paint_shaped_text(line, line_height, false)))
            .children(
                mute_width
                    .filter(|_| reserved_triage >= mute_room)
                    .map(|width| mute_chip(theme, width, theme.dimmed)),
            )
            .into_any_element();
        crate::render::join_header_text(row)
    });
    let date = fit(
        &sender_style,
        &date,
        columns.header.width,
        FontWeight::NORMAL,
        theme.dimmed,
    );
    // Only the leading clip changes width. The date sits at the padded
    // card edge throughout the slide, independently of either header measure.
    let web = web.filter(|_| web_alpha > 0.).map(|tag| {
        let tag = div()
            .when_some(action_width, |tag, width| tag.w(px(width)).justify_end())
            .flex()
            .child(
                div()
                    .opacity(web_alpha)
                    .child(paint_shaped_text(tag, line_height, false)),
            )
            .children(dots.filter(|_| pending_alpha > 0.).map(|dots| {
                div()
                    .opacity(pending_alpha)
                    .child(paint_shaped_text(dots, line_height, false))
            }));
        if let Some(WebHeaderAction { inbox, .. }) = web_action {
            let id = message.id.clone();
            tag.id(ElementId::from((
                ElementId::from("web-view-action"),
                id.clone(),
            )))
            .cursor(gpui::CursorStyle::PointingHand)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                let _ = inbox.update(cx, |inbox, cx| {
                    window.focus(&inbox.focus);
                    inbox.click_html_action(&id, Action::ToggleWebView, cx);
                });
                cx.stop_propagation();
            })
            .into_any_element()
        } else {
            tag.into_any_element()
        }
    });
    message_date_row(
        div()
            .w(px(columns.card_right()))
            // The recipient line belongs to this header, so it sits close.
            .pb(px(if metadata_below { 2. } else { 8. })),
        MESSAGE_HEADER_GAP_PX,
        div().child(leading),
        date.map(|line| {
            div()
                .flex_none()
                .max_w(px(columns.card.width))
                .flex()
                .justify_end()
                .gap(px(MESSAGE_HEADER_GAP_PX))
                .overflow_hidden()
                .children(status.map(|slot| reader_status_text(theme, slot, status_width)))
                .children(marker.map(|(label, _)| label))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .when(web_width > 0., |lane| {
                            lane.child(
                                div()
                                    .flex_none()
                                    .w(px(web_width))
                                    .h(line_height)
                                    .overflow_hidden()
                                    .children(web),
                            )
                        })
                        .child(paint_shaped_text(line, line_height, false)),
                )
        }),
    )
}

#[allow(clippy::too_many_arguments)]
fn expanded_message(
    theme: &Theme,
    session: &Session,
    message: &ConvMessage,
    (id, index): (ElementId, usize),
    (cursor, fill, marker): (f32, u32, GroupingMarker<'_>),
    columns: ReaderColumns,
    live: Live,
    frame: &ConvFrame,
    chip_probe: Option<&LayoutSlot>,
    window: &Window,
    cx: &mut Context<Inbox>,
) -> gpui::AnyElement {
    let status = frame.reader_feedback().part_status.get(&message.id);
    let retry = status.map(|_| keymap::binding_text(&session.keymap, Action::SyncNow));
    let status = status.zip(retry.as_deref());
    let folder_only = message
        .recipients
        .is_none()
        .then(|| reader_folder_caption(&message.folders, columns.card.width, theme, window))
        .flatten();
    let metadata_below = message.recipients.is_some() || folder_only.is_some();
    let snoozed_folder = session.list_folder == fell_core::store::SNOOZED
        && session.search.is_none()
        && session.list_label.is_none();
    let dim = theme.dimmed;
    let card = div()
        .id(id)
        .px(px(MESSAGE_PAD_PX))
        .py(px(10.))
        .mb(px(MESSAGE_GAP_PX))
        .relative()
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(columns.card.inset))
                .w(px(columns.card.width + 2.0 * MESSAGE_PAD_PX))
                .rounded_md()
                .bg(rgb(fill))
                .when(cursor > 0., |card| {
                    card.border_1()
                        .border_color(rgb(motion::mix(fill, theme.accent, cursor)))
                }),
        )
        .when(live.0, |card| {
            card.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |inbox, _, window, cx| {
                    if !inbox.search_conversation_live() {
                        return;
                    }
                    window.focus(&inbox.focus);
                    inbox.cancel_pending_keys(cx);
                    inbox.focus_message(index);
                    cx.notify();
                }),
            )
        })
        .child(expanded_message_header(
            theme,
            (message, snoozed_folder, live),
            columns,
            status.filter(|_| message.recipients.is_none()),
            marker,
            (
                frame.web_frame(&message.id),
                fill,
                metadata_below,
                frame
                    .web
                    .get(&message.id)
                    .filter(|_| live.0)
                    .and_then(|frame| frame.view_action(columns.card.width))
                    .map(|label| WebHeaderAction {
                        label,
                        inbox: cx.entity().downgrade(),
                    }),
            ),
            window,
        ))
        // Recipients follow the moving card at full opacity.
        .children(message.recipients.as_ref().map(|line| {
            div()
                .id(gpui::ElementId::named_usize("recipients", index))
                .child(columns.card.place(recipient_lines(
                    theme,
                    line,
                    frame.leaving.as_ref().map_or_else(
                        || session.recipients_are_open(&message.id),
                        |(reader, _)| reader.recipients.contains(&message.id),
                    ),
                    frame.disclosures().recipients.get(&message.id).copied(),
                    index,
                    (columns.card.width, fill),
                    &message.folders,
                    status,
                    live,
                    window,
                    cx,
                )))
        }))
        .children(folder_only.map(|folder| {
            columns.card.place(
                div()
                    .flex()
                    .justify_end()
                    .pb(px(10.))
                    .text_size(px(theme.ui_px - 1.))
                    .child(folder_caption(theme, folder)),
            )
        }))
        .child(
            columns.card.place(
                div()
                    .children(
                        frame
                            .match_line
                            .render(theme, message, columns.card.width, window),
                    )
                    // What a draft answers, under who it goes to, as in its window.
                    .children(message.context.as_ref().map(|line| {
                        div()
                            .max_w(px(680.))
                            // Keep the context with the rest of the header.
                            .when(metadata_below, |line| line.mt(px(-6.)))
                            .pb(px(10.))
                            .text_size(px(theme.ui_px - 1.0))
                            .text_color(rgb(dim))
                            .truncate()
                            .child(line.clone())
                    })),
            ),
        )
        .children(
            frame
                .web_frame(&message.id)
                .and_then(|frame| frame.prompt.as_ref())
                .map(|prompt| {
                    columns.card.place(web_mail::prompt(
                        prompt,
                        theme,
                        &message.id,
                        (
                            live.0,
                            ((live.0 && frame.preview_current || session.search.is_some())
                                && web_mail::reading_key_target(session)
                                    == Some(message.id.as_str()))
                            .then(|| web_mail::PromptKeys {
                                keymap: &session.keymap,
                                search_alpha: session.search.as_ref().map(|search| {
                                    if search.editing {
                                        0.
                                    } else {
                                        frame.image_key_alpha.unwrap_or(1.)
                                    }
                                }),
                            }),
                        ),
                        columns.card.width,
                        cx,
                    ))
                }),
        )
        // `q` opens every collapsed block in the message at once, so only
        // the first fold of the reader's message names the key.
        .when(frame.warm_card.is_none_or(|(_, body)| body), |card| {
            card.child(measured_message_body(
                message,
                columns,
                frame,
                message_body(
                    theme,
                    message,
                    FoldView {
                        open: frame.leaving.as_ref().map_or_else(
                            || session.is_open(&message.id),
                            |(reader, _)| reader.quotes.contains(&message.id),
                        ),
                        columns,
                        name_key: index
                            == frame
                                .leaving
                                .as_ref()
                                .map_or(session.message_cursor, |(reader, _)| {
                                    reader.layout.message_cursor
                                }),
                        focused: cursor,
                        fill,
                        index,
                        live: live.0,
                        image_consent: frame.web_frame(&message.id).is_some_and(|frame| {
                            frame.image_consent && !frame.native_caption_is_blocked()
                        }),
                    },
                    frame,
                    window,
                    cx,
                ),
            ))
        })
        .when(
            frame.warm_card.is_none() && frame.show_attachment_row(message),
            |card| {
                card.child(
                    div()
                        .id("attachment-layout")
                        .opacity(frame.attachment_alpha(&message.id))
                        .child(columns.flow(
                            |columns| columns.header,
                            |width, active| {
                                div()
                                    .id(("attachment-measure", width as usize))
                                    .child(attachment_chips::row(
                                        theme,
                                        session,
                                        message,
                                        index,
                                        width,
                                        Live(live.0 && active),
                                        frame,
                                        chip_probe.filter(|_| active),
                                        window,
                                        cx,
                                    ))
                                    .into_any_element()
                            },
                        )),
                )
            },
        )
        .into_any_element();
    crate::render::selection_group(message.id.clone(), card).into_any_element()
}

/// The reader's selection highlight: the theme's selection colour, kept
/// apart from the card it lies on and under readable text.
pub(crate) fn reader_selection_color(theme: &Theme) -> u32 {
    let card = theme.surface;
    let mut color = theme.selection;
    if crate::theme::contrast(color, card) < 1.2 {
        color = crate::theme::mix(card, theme.accent, 0.3);
    }
    // Selected text is recoloured to AA on the highlight, so the highlight
    // is free to lift until it reads at a glance on large selections.
    for _ in 0..10 {
        if crate::theme::contrast(color, card) >= 1.4 {
            break;
        }
        color = crate::theme::mix(color, theme.foreground, 0.04);
    }
    color
}

/// Visual mode's mark on the head: the accent, kept clear of the
/// highlight and the card as a control is (3:1).
pub(crate) fn reader_selection_head_color(theme: &Theme) -> u32 {
    crate::theme::ensure_all(
        theme.accent,
        &[reader_selection_color(theme), theme.surface],
        3.0,
    )
}

fn measured_message_body(
    message: &ConvMessage,
    columns: ReaderColumns,
    frame: &ConvFrame,
    body: gpui::AnyElement,
) -> gpui::AnyElement {
    let body = if message.rich == Rich::PendingWeb {
        // The stored text may be just a snippet while the formatted body is read.
        div().min_h(px(100.)).child(body).into_any_element()
    } else {
        body
    };
    let probe = frame.body_probes.get(&message.id).cloned();
    let web = frame.web_frame(&message.id);
    let web_probe = web.and_then(|web| web.height.clone());
    let renderer_painted = web.and_then(|web| web.renderer_painted.clone());
    let body_paint = web.and_then(|web| web.body_paint.clone());
    if probe.is_none() && web_probe.is_none() {
        return body;
    }
    let body = match frame.heights.get(&message.id) {
        Some(&(from, progress))
            if progress < 1.0
                && probe.is_some()
                && !web.is_some_and(web_mail::Frame::owns_body) =>
        {
            GrowingMessage {
                inner: body,
                width: px(columns.pane_right),
                from,
                progress,
                gap: px(0.),
            }
            .into_any_element()
        }
        _ => body,
    };
    let body = div()
        .relative()
        .child(body)
        .child(
            gpui::canvas(
                move |bounds, _, _| {
                    let height = f32::from(bounds.size.height);
                    if let Some(probe) = probe {
                        probe.set(height);
                    }
                    if let Some(probe) = web_probe {
                        probe.set(Some(height));
                    }
                },
                move |_, _, _, _| {
                    if let Some((painted, body)) = body_paint {
                        painted.set(Some(body));
                    }
                    if let Some(painted) =
                        renderer_painted.filter(|painted| painted.get().is_none())
                    {
                        painted.set(Some(Instant::now()));
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
        .into_any_element();
    let body = match web.and_then(|web| web.native_probes.as_ref()) {
        Some(probes) => LayoutProbe {
            inner: body,
            slot: probes.body.clone(),
        }
        .into_any_element(),
        None => body,
    };
    if let Some(continuation) = web.and_then(|web| web.continuation.as_ref()) {
        LayoutProbe {
            inner: body,
            slot: continuation.body.clone(),
        }
        .into_any_element()
    } else {
        body
    }
}

/// How one message's folds paint.
#[derive(Clone, Copy)]
struct FoldView {
    /// `q` has opened them.
    open: bool,
    columns: ReaderColumns,
    /// The first fold names `q`: this is the reader's message.
    name_key: bool,
    /// How much the message shows the cursor in the focused
    /// conversation, 0 to 1: the fold `q` acts on takes the accent with it.
    focused: f32,
    fill: u32,
    index: usize,
    /// Drawn on screen, not as an unseen copy: a click opens the fold.
    live: bool,
    image_consent: bool,
}

/// Height a folded line takes, its margin included.
const FOLD_ROW_PX: f32 = 34.0;
const FOLD_GAP_PX: f32 = 6.0;

/// The body under an expanded message's header: prepared HTML, the stored
/// text, or the room kept while the HTML is prepared.
fn message_body(
    theme: &Theme,
    message: &ConvMessage,
    folds: FoldView,
    frame: &ConvFrame,
    window: &Window,
    cx: &mut Context<Inbox>,
) -> gpui::AnyElement {
    if let Rich::Html(body) = &message.rich
        && let Some(web) = frame.web_frame(&message.id).filter(|web| web.owns_body())
    {
        let style = conversation_line_style(window, theme, px(theme.ui_px));
        let markers =
            crate::render::ListMarkerFont::new(window, style, theme.mono_family.as_deref());
        return web_message_body(theme, (message, body), folds, frame, web, &markers, cx);
    }
    let managed = frame
        .reader_feedback()
        .part_status
        .contains_key(&message.id);
    let (alpha, outgoing) = if managed {
        (frame.body_alpha(&message.id), None)
    } else {
        frame.body_labels(message)
    };
    let style = conversation_line_style(window, theme, px(theme.ui_px));
    let markers = crate::render::ListMarkerFont::new(window, style, theme.mono_family.as_deref());
    let body = if managed
        && (message.body_state == fell_core::BodyState::Pending
            || (message.rich == Rich::Pending && !frame.fallback_text.contains(&message.id)))
    {
        div().into_any_element()
    } else {
        match present::missing_body_line(message.body_state, frame.syncing) {
            Some(line) => missing_message_body(theme, folds.columns, &line, alpha),
            None => native_link_scope(&message.id)
                .child(stored_message_body(
                    theme, message, folds, frame, alpha, &markers, cx,
                ))
                .into_any_element(),
        }
    };
    let old = if let Some(line) = outgoing {
        missing_message_body(theme, folds.columns, &line, 1.0 - alpha)
    } else if let Some(text) = frame.replacing_text.get(&message.id)
        && alpha < 1.0
    {
        let mut previous = message.clone();
        previous.rich = Rich::Plain;
        previous.body = text.clone();
        stored_message_body(
            theme,
            &previous,
            FoldView {
                live: false,
                ..folds
            },
            frame,
            1.0 - alpha,
            &markers,
            cx,
        )
    } else {
        return body;
    };
    div()
        .relative()
        .child(body)
        .child(div().absolute().inset_0().child(old))
        .into_any_element()
}

impl ConvFrame {
    fn web_frame(&self, id: &str) -> Option<&web_mail::Frame> {
        self.leaving
            .as_ref()
            .map_or(&self.web, |(reader, _)| &reader.web)
            .get(id)
    }

    fn body_labels(&self, message: &ConvMessage) -> (f32, Option<String>) {
        use fell_core::BodyState::Pending;

        let (alpha, was_downloading) = if message.body_state == Pending
            && !self.syncing
            && let Some(alpha) = self.missing_fade
        {
            (alpha, Some(true))
        } else {
            (
                self.body_alpha(&message.id),
                self.outgoing_placeholders.get(&message.id).copied(),
            )
        };
        let outgoing = was_downloading
            .filter(|_| alpha < 1.)
            .and_then(|downloading| present::missing_body_line(Pending, downloading));
        (alpha, outgoing)
    }
}

fn missing_message_body(
    theme: &Theme,
    columns: ReaderColumns,
    line: &str,
    alpha: f32,
) -> gpui::AnyElement {
    columns.flow(
        |columns| columns.prose,
        |_, _| {
            div()
                .pb(px(8.))
                .line_height(px(theme.ui_px * 1.45))
                .text_color(rgb(theme.dimmed))
                .opacity(alpha)
                .child(line.to_owned())
                .into_any_element()
        },
    )
}

fn web_message_body(
    theme: &Theme,
    (message, body): (&ConvMessage, &mail_body::HtmlBody),
    folds: FoldView,
    frame: &ConvFrame,
    web: &web_mail::Frame,
    markers: &crate::render::ListMarkerFont,
    cx: &mut Context<Inbox>,
) -> gpui::AnyElement {
    use web_mail::Body;
    let reveal = frame.disclosures().quotes.get(&message.id).copied();
    let colorless =
        web.body.is_colorless() || web.outgoing.as_ref().is_some_and(Body::is_colorless);
    let native_images = web.native_image_frame();
    let handoff = if web.image_consent
        && web.steady_images
        && native_images.is_some_and(|images| images.pictures.is_some())
    {
        match (&web.outgoing, &web.body) {
            (Some(Body::Native), Body::Web(picture)) | (Some(Body::Web(picture)), Body::Native) => {
                crate::render::ImageHandoff::new(picture)
            }
            _ => None,
        }
    } else {
        None
    };
    let mut layer = |shown: &Body, live, probes: Option<&NativeBodyProbes>| match shown {
        Body::Placeholder => web_placeholder(theme, message, folds.columns, web.placeholder_height),
        Body::StoredText => native_link_scope(&message.id)
            .child(plain_message_body(
                theme,
                &message.body,
                FoldView { live, ..folds },
                reveal,
                markers,
                cx,
            ))
            .into_any_element(),
        Body::Native => {
            let native = native_link_scope(&message.id)
                // The card already paints this fill. A second copy would
                // dim the outgoing text under a partially opaque layer.
                .when(!colorless, |native| native.bg(rgb(folds.fill)))
                .children(html_sections(
                    theme,
                    (body, web.continuation.as_ref(), false, probes),
                    native_images.map(|mut images| {
                        images.handoff = handoff.as_ref();
                        images
                    }),
                    FoldView { live, ..folds },
                    reveal,
                    markers,
                    cx,
                ))
                .into_any_element();
            let native = match probes {
                Some(probes) => LayoutProbe {
                    inner: native,
                    slot: probes.root.clone(),
                }
                .into_any_element(),
                None => native,
            };
            if let Some(continuation) = &web.continuation {
                LayoutProbe {
                    inner: native,
                    slot: continuation.native_body.clone(),
                }
                .into_any_element()
            } else {
                native
            }
        }
        Body::Web(picture) => {
            let continuation = picture.clipped.then(|| {
                let id = message.id.clone();
                crate::render::web_continuation_row(
                    folds.fill,
                    theme.dimmed,
                    if web.preparing_continuation {
                        "Opening simple view…"
                    } else {
                        "Continue in simple view"
                    },
                    live,
                )
                .id("continue-in-simple-view")
                .gap(px(6.))
                .children(
                    frame
                        .continuation_key
                        .as_ref()
                        .filter(|(target, _)| *target == message.id && !web.preparing_continuation)
                        .map(|(_, key)| web_mail::reading_key_chip(theme, key.clone())),
                )
                .when(live && !web.preparing_continuation, |row| {
                    row.cursor(gpui::CursorStyle::PointingHand)
                        .hover(|row| row.text_color(rgb(theme.foreground)))
                        .on_click(cx.listener(move |inbox, _, window, cx| {
                            window.focus(&inbox.focus);
                            inbox.click_html_action(&id, Action::ToggleWebView, cx);
                            cx.stop_propagation();
                        }))
                })
                .into_any_element()
            });
            let snapshot = div()
                .relative()
                .children(handoff.as_ref().map(crate::render::ImageHandoff::web_probe))
                .child(crate::render::web_snapshot(
                    picture,
                    folds.columns.card.width,
                    folds.fill,
                    theme.dimmed,
                    live.then_some((message.id.as_str(), theme.accent)),
                    continuation,
                    (
                        web.pan_left,
                        (live && web.pan_focused).then_some(theme.accent),
                    ),
                ))
                .when(picture.wide && live, |snapshot| {
                    let wheel = message.id.clone();
                    let focus = message.id.clone();
                    snapshot
                        .on_scroll_wheel(cx.listener(move |inbox, event, _, cx| {
                            inbox.scroll_wide_web(&wheel, event, cx);
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |inbox, _, window, cx| {
                                if inbox.focus_wide_web(&focus, cx) {
                                    window.focus(&inbox.focus);
                                    cx.stop_propagation();
                                }
                            }),
                        )
                })
                .when(picture.clipped && live, |snapshot| {
                    let geometry = web.snapshot_geometry.clone();
                    let height = picture.display_height(folds.columns.card.width);
                    snapshot.child(
                        gpui::canvas(
                            move |bounds, window, _| {
                                if geometry
                                    .replace(Some((f32::from(bounds.top()), height)))
                                    .is_none()
                                {
                                    window.request_animation_frame();
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    )
                });
            let colorless = shown.is_colorless();
            div()
                .id(ElementId::from((
                    ElementId::from("snapshot-body"),
                    message.id.clone(),
                )))
                .child(folds.columns.card.place(snapshot))
                .when(!picture.fallback_links.is_empty(), |card| {
                    card.child(div().mt(px(7.)).child(crate::render::blocks_column_spaced(
                        &picture.fallback_links,
                        &mail_body::palette(theme),
                        false,
                        &body.gallery,
                        folds.columns.blocks(folds.fill).with_links(live),
                        3.0,
                        markers,
                    )))
                })
                .when(colorless && body.web.mapped_history(), |card| {
                    card.children(html_sections(
                        theme,
                        (body, None, true, None),
                        None,
                        FoldView { live, ..folds },
                        reveal,
                        markers,
                        cx,
                    ))
                })
                .into_any_element()
        }
    };
    let incoming = layer(
        &web.body,
        folds.live && (handoff.is_none() || web.body_alpha[1] > 0.),
        web.native_probes.as_ref(),
    );
    let incoming = if let Some(batch) = &web.continuation_batch {
        let palette = mail_body::palette(theme);
        let gap = fell_render::reader_paragraph_gap(theme.ui_px);
        let blocks = &body.folded.document.blocks[batch.blocks.clone()];
        let markers = markers
            .with_reader_decimal_lists(body.web.has_reader_decimal_lists())
            .with_top_level_lists(&body.folded.document.blocks);
        div()
            .child(incoming)
            .child(
                batch.warm(
                    div()
                        .w(px(folds.columns.pane_right))
                        .child(crate::render::blocks_column_spaced(
                            blocks,
                            &palette,
                            web.image_consent,
                            &body.gallery,
                            folds
                                .columns
                                .blocks(folds.fill)
                                .with_remote_images(web.native_image_frame())
                                .with_links(false),
                            gap,
                            &markers,
                        ))
                        .into_any_element(),
                ),
            )
            .into_any_element()
    } else {
        incoming
    };
    let body = if let Some(outgoing) = &web.outgoing {
        disclosure::body_transition(
            folds.columns.pane_right,
            web.body_alpha,
            web.height_progress,
            web.from_height,
            [layer(outgoing, false, None), incoming],
            web.web_probes
                .as_ref()
                .map(|probes| probes.layer_offsets.clone()),
            handoff.clone(),
        )
    } else {
        incoming
    };
    match &web.web_probes {
        Some(probes) => LayoutProbe {
            inner: body,
            slot: probes.body.clone(),
        }
        .into_any_element(),
        None => body,
    }
}

fn native_link_scope(message_id: &str) -> gpui::Stateful<gpui::Div> {
    div().id(ElementId::from((
        ElementId::from("native-body"),
        message_id.to_owned(),
    )))
}

fn web_placeholder(
    theme: &Theme,
    message: &ConvMessage,
    columns: ReaderColumns,
    height: f32,
) -> gpui::AnyElement {
    let line_height = theme.ui_px * 1.45;
    columns
        .card
        .place(
            div()
                .h(px(height))
                .rounded_md()
                .bg(rgb(theme.recipient_surface))
                .px(px(12.))
                .py(px(8.))
                .line_height(px(line_height))
                .text_color(rgb(crate::theme::note_text(
                    theme.recipient_text.1,
                    theme.recipient_surface,
                )))
                .child(
                    div()
                        .truncate()
                        .child(present::display_safe(&message.snippet)),
                ),
        )
        .into_any_element()
}

fn stored_message_body(
    theme: &Theme,
    message: &ConvMessage,
    folds: FoldView,
    frame: &ConvFrame,
    alpha: f32,
    markers: &crate::render::ListMarkerFont,
    cx: &mut Context<Inbox>,
) -> gpui::AnyElement {
    let reveal = frame.disclosures().quotes.get(&message.id).copied();
    if let Rich::Html(body) = &message.rich {
        let web = frame.web.get(&message.id);
        let probes = web.and_then(|web| web.native_probes.as_ref());
        let native = div()
            .opacity(alpha)
            .children(html_sections(
                theme,
                (body, None, false, probes),
                web.and_then(web_mail::Frame::native_image_frame),
                folds,
                reveal,
                markers,
                cx,
            ))
            .into_any_element();
        return match probes {
            Some(probes) => LayoutProbe {
                inner: native,
                slot: probes.root.clone(),
            }
            .into_any_element(),
            None => native,
        };
    }
    let body = match &message.rich {
        Rich::Pending if message.body.blocks.is_empty() => return div().into_any_element(),
        Rich::PlainPart(plain) => plain,
        _ => &message.body,
    };
    div()
        .opacity(alpha)
        .child(plain_message_body(theme, body, folds, reveal, markers, cx))
        .into_any_element()
}

fn plain_message_body(
    theme: &Theme,
    body: &RenderedBody,
    folds: FoldView,
    reveal: Option<f32>,
    markers: &crate::render::ListMarkerFont,
    cx: &mut Context<Inbox>,
) -> gpui::AnyElement {
    let blocks: Vec<_> = {
        // A signature and the quote next to it fold as one, as in HTML.
        // A draft's markdown is painted as its compose window shows it.
        let palette = mail_body::palette(theme);
        let quiet = mail_body::history_palette(theme);
        let mut runs: Vec<(
            usize,
            Option<fell_render::Fold>,
            Vec<&crate::text_render::PlainText>,
        )> = Vec::new();
        let markers = markers.with_top_level_lists(
            body.blocks
                .iter()
                .filter_map(|block| match block {
                    BodyBlock::List(blocks) => Some(blocks.iter()),
                    _ => None,
                })
                .flatten(),
        );
        for (at, block) in body.blocks.iter().enumerate() {
            let (kind, text) = match block {
                BodyBlock::Text(text) => (None, text),
                BodyBlock::List(_) | BodyBlock::Markdown { .. } => {
                    runs.push((at, None, Vec::new()));
                    continue;
                }
                BodyBlock::Quote(text) => (Some(fell_render::Fold::Quote), text),
                BodyBlock::Signature(text) => (Some(fell_render::Fold::Signature), text),
            };
            match (runs.last_mut(), kind) {
                (Some((_, Some(above), texts)), Some(next)) => {
                    *above = joined_fold(*above, next);
                    texts.push(text);
                }
                _ => runs.push((at, kind, vec![text])),
            }
        }
        let first_hidden = runs
            .iter()
            .position(|(_, kind, _)| kind.is_some())
            .filter(|_| folds.name_key);
        runs.into_iter()
            .enumerate()
            .map(|(run, (at, kind, texts))| match kind {
                None if let BodyBlock::List(blocks) = &body.blocks[at] => div()
                    .pt(px(14.))
                    .pb(px(22.))
                    .child(
                        crate::render::blocks_column_spaced(
                            blocks,
                            &palette,
                            false,
                            &crate::render::ImageGallery::default(),
                            folds.columns.blocks(folds.fill).with_links(folds.live),
                            crate::render::BLOCK_GAP,
                            &markers,
                        )
                        .line_height(px(theme.ui_px * 1.45)),
                    )
                    .into_any_element(),
                None => folds.columns.flow(
                    |columns| columns.prose,
                    |_, live| {
                        div()
                            .pb(px(8.))
                            .line_height(px(theme.ui_px * 1.45))
                            .map(|block| match &body.blocks[at] {
                                BodyBlock::Markdown { doc, agent } => block
                                    .child(crate::compose_ui::render_draft_doc(doc, *agent, theme)),
                                BodyBlock::Text(text) => block.child(crate::render::plain_text(
                                    text,
                                    palette,
                                    (at, crate::render::TextCtx::default()),
                                    folds.live && live,
                                )),
                                _ => block,
                            })
                            .into_any_element()
                    },
                ),
                Some(kind) => {
                    let lines = texts
                        .iter()
                        .flat_map(|text| text.lines())
                        .filter(|line| !line.trim().is_empty())
                        .count();
                    let rtl = texts
                        .iter()
                        .find(|text| text.chars().any(char::is_alphabetic))
                        .is_some_and(|text| crate::render::is_right_to_left(text));
                    let line_height = px(theme.ui_px * 1.4);
                    fold_section(
                        theme,
                        FoldLabel {
                            kind,
                            lines,
                            show_key: Some(run) == first_hidden,
                            rtl,
                        },
                        folds,
                        (folds.columns.card, folds.columns.pane_right),
                        reveal,
                        || {
                            folds.columns.flow(
                                |columns| columns.prose,
                                |_, live| {
                                    history_rule(div(), rtl, crate::theme::strong_border(theme))
                                        .text_color(rgb(theme.dimmed))
                                        .line_height(line_height)
                                        .flex()
                                        .flex_col()
                                        .gap(line_height)
                                        .children(texts.iter().enumerate().map(|(index, text)| {
                                            let quoted = matches!(
                                                body.blocks[at + index],
                                                BodyBlock::Quote(_)
                                            );
                                            let select = crate::render::TextCtx {
                                                quote: u8::from(quoted),
                                                ..Default::default()
                                            };
                                            crate::render::plain_text(
                                                text,
                                                quiet,
                                                (at + index, select),
                                                folds.live && folds.open && live,
                                            )
                                        }))
                                        .into_any_element()
                                },
                            )
                        },
                        cx,
                    )
                }
            })
            .collect()
    };
    div().children(blocks).into_any_element()
}

/// A prepared HTML body, one section at a time: what the sender wrote is
/// painted; quoted history and the signature fold to one line until `q`.
fn html_sections(
    theme: &Theme,
    (body, continuation, only_folds, probes): (
        &HtmlBody,
        Option<&Continuation>,
        bool,
        Option<&NativeBodyProbes>,
    ),
    remote_images: Option<crate::render::RemoteImageFrame<'_>>,
    folds: FoldView,
    reveal: Option<f32>,
    markers: &crate::render::ListMarkerFont,
    cx: &mut Context<Inbox>,
) -> Vec<gpui::AnyElement> {
    let palette = mail_body::palette(theme);
    let quiet = mail_body::history_palette(theme);
    let line = px(fell_render::reader_line_height(theme.ui_px));
    let folded = &body.folded;
    let top_level_markers = markers
        .with_reader_decimal_lists(body.web.has_reader_decimal_lists())
        .with_top_level_lists(&folded.document.blocks);
    let columns = folds.columns;
    let first_fold = folded
        .sections
        .iter()
        .position(|section| section.fold.is_some())
        .filter(|_| folds.name_key);
    folded
        .sections
        .iter()
        .enumerate()
        .filter(|(_, section)| !only_folds || section.fold.is_some())
        .map(|(at, section)| {
            let rtl = body.rtl.get(at).copied().unwrap_or(false);
            let blocks = folded.blocks(section);
            let probes = probes.map(|probes| probes.section(section.blocks.start));
            let layout = columns
                .blocks(folds.fill)
                .with_remote_images(remote_images)
                .with_links(folds.live && (section.fold.is_none() || folds.open));
            match section.fold {
                // A quote the sender answers under it: open, under the
                // history rule, in the dimmed colour.
                // A quote the sender answers sits a step apart from the
                // answers around it, closer than two paragraphs.
                None if section.quoted => div()
                    .pt(px(8.))
                    .pb(px(16.))
                    .child(history_section(
                        blocks,
                        None,
                        &quiet,
                        &body.gallery,
                        (theme, rtl, layout, markers, folds.image_consent),
                        probes.as_ref(),
                    ))
                    .into_any_element(),
                // A short signature shown in place ("Sent from my iPhone")
                // is the dimmed colour, as history is.
                None => div()
                    .pb(px(8.))
                    // A paragraph's gap above it, and the dimmed colour.
                    .when(section.quiet, |quiet| {
                        quiet.pt(px(16.)).text_color(rgb(theme.dimmed))
                    })
                    .child(
                        crate::render::blocks_column_with_headings(
                            blocks,
                            if section.quiet { &quiet } else { &palette },
                            folds.image_consent,
                            &body.gallery,
                            layout,
                            (
                                fell_render::reader_paragraph_gap(theme.ui_px),
                                continuation,
                                probes.as_ref(),
                            ),
                            &top_level_markers,
                        )
                        .line_height(line),
                    )
                    .into_any_element(),
                Some(kind) => {
                    let history = mail_body::history_palette(theme);
                    fold_section(
                        theme,
                        FoldLabel {
                            kind,
                            lines: body.fold_lines.get(at).copied().unwrap_or(0),
                            show_key: Some(at) == first_fold,
                            rtl,
                        },
                        folds,
                        (columns.card, columns.pane_right),
                        reveal,
                        || {
                            history_section(
                                blocks,
                                Some(kind),
                                &history,
                                &body.gallery,
                                (theme, rtl, layout, markers, folds.image_consent),
                                probes
                                    .as_ref()
                                    .filter(|_| reveal.is_none_or(|progress| progress >= 1.)),
                            )
                        },
                        cx,
                    )
                }
            }
        })
        .collect()
}

#[cfg(test)]
pub(crate) fn gmail_reply_geometry(
    body: &HtmlBody,
    snapshot: &crate::render::webview::Snapshot,
    card: f32,
) -> [(f32, f32); 2] {
    use gpui::{VisualTestContext, point, size};

    let (mut app, inbox) = tests::pending_inbox();
    let entity = inbox.root(&mut app).unwrap();
    let mut app = VisualTestContext::from_window(*inbox, &app);
    let width = card + CONVERSATION_RULE_PX + 2. * (CONVERSATION_PAD_PX + MESSAGE_PAD_PX);
    let columns = ReaderColumns::split(width, 15.);
    [false, true].map(|web| {
        let measured = Rc::new(Cell::new(None));
        let output = measured.clone();
        app.draw(
            point(px(0.), px(0.)),
            size(px(width), px(400.)),
            |window, cx| {
                entity.update(cx, |inbox, cx| {
                    let mut theme = inbox.theme.clone();
                    theme.ui_px = 15.;
                    let style = conversation_line_style(window, &theme, px(theme.ui_px));
                    let markers = crate::render::ListMarkerFont::new(
                        window,
                        style,
                        theme.mono_family.as_deref(),
                    );
                    let folds = FoldView {
                        open: false,
                        columns,
                        name_key: true,
                        focused: 1.,
                        fill: theme.surface,
                        index: 0,
                        live: false,
                        image_consent: false,
                    };
                    div()
                        .text_size(px(theme.ui_px))
                        .when(web, |body| {
                            body.child(columns.card.place(crate::render::web_snapshot(
                                snapshot,
                                columns.card.width,
                                theme.surface,
                                theme.dimmed,
                                None,
                                None,
                                (0., None),
                            )))
                        })
                        .children(html_sections(
                            &theme,
                            (body, None, web, None),
                            None,
                            folds,
                            None,
                            &markers,
                            cx,
                        ))
                        .on_children_prepainted(move |bounds, _, _| {
                            let [reply, fold] = bounds.as_slice() else {
                                panic!("expected a reply and a fold row");
                            };
                            output.set(Some((
                                f32::from(fold.top() - reply.top()),
                                f32::from(fold.bottom() - reply.top()),
                            )));
                        })
                })
            },
        );
        measured.get().expect("measured reply and fold row")
    })
}

fn history_section(
    blocks: &[fell_render::Block],
    kind: Option<fell_render::Fold>,
    palette: &crate::render::Palette,
    gallery: &crate::render::ImageGallery,
    (theme, rtl, layout, markers, image_consent): (
        &Theme,
        bool,
        crate::render::BlockColumns<'_>,
        &crate::render::ListMarkerFont,
        bool,
    ),
    probes: Option<&NativeElementProbes<'_>>,
) -> gpui::AnyElement {
    let (rule, layout) = layout.quote(
        div(),
        HISTORY_INDENT_PX,
        2.0,
        crate::theme::strong_border(theme),
        rtl,
    );
    // Only quoted mail copies with `> `: a signature's rule is not a quote,
    // and a quote sharing its fold has a rule of its own.
    let layout = match kind {
        None | Some(fell_render::Fold::Quote) => layout,
        Some(_) => layout.unquoted(),
    };
    rule.text_color(rgb(theme.dimmed))
        .child(history_blocks(
            blocks,
            kind,
            palette,
            gallery,
            (theme, rtl, layout, markers, image_consent),
            probes,
        ))
        .into_any_element()
}

/// Space between a history rule and the text it marks.
const HISTORY_INDENT_PX: f32 = 12.0;

/// The 2 px rule history hangs off, with its 10 px indent: on the left, or
/// on the right of text written right to left.
fn history_rule(block: gpui::Div, rtl: bool, color: u32) -> gpui::Div {
    let block = block.border_color(rgb(color));
    if rtl {
        block.pr(px(10.)).border_r(px(2.))
    } else {
        block.pl(px(10.)).border_l(px(2.))
    }
}

/// History under its rule. A quote's own rule is the section's, so it is
/// not drawn again, except where a signature shares the fold: there the
/// quote keeps a rule of its own inside, so the sender's signature and the
/// mail it answers read as two things. History reads as a block: lines
/// closer than the sender's own paragraphs.
fn history_blocks(
    blocks: &[fell_render::Block],
    kind: Option<fell_render::Fold>,
    history: &crate::render::Palette,
    gallery: &crate::render::ImageGallery,
    (theme, rtl, layout, markers, image_consent): (
        &Theme,
        bool,
        crate::render::BlockColumns<'_>,
        &crate::render::ListMarkerFont,
        bool,
    ),
    probes: Option<&NativeElementProbes<'_>>,
) -> gpui::AnyElement {
    use fell_render::{Block, Fold};
    let nested = matches!(
        kind,
        Some(Fold::SignatureAndQuote | Fold::QuoteAndSignature)
    );
    let line_height = px(theme.ui_px * 1.4);
    let column = |run: &[Block], layout, probes: Option<&NativeElementProbes<'_>>| {
        crate::render::blocks_column_with_headings(
            run,
            history,
            image_consent,
            gallery,
            layout,
            (8., None, probes),
            markers,
        )
        .line_height(line_height)
    };
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .children(blocks.iter().enumerate().map(|(index, block)| match block {
            Block::Quote { blocks } => {
                let children = probes.map(|probes| probes.child(index));
                if nested {
                    let (rule, nested_layout) = layout.quote(
                        div(),
                        HISTORY_INDENT_PX,
                        2.0,
                        crate::theme::strong_border(theme),
                        rtl,
                    );
                    rule.child(column(blocks, nested_layout, children.as_ref()))
                        .into_any_element()
                } else {
                    column(blocks, layout, children.as_ref()).into_any_element()
                }
            }
            other => {
                let position = probes.map(|probes| probes.offset(index));
                column(std::slice::from_ref(other), layout, position.as_ref()).into_any_element()
            }
        }))
        .into_any_element()
}

/// The fold a run of two kinds of history makes.
fn joined_fold(above: fell_render::Fold, next: fell_render::Fold) -> fell_render::Fold {
    use fell_render::Fold;
    match (above, next) {
        (Fold::Signature, Fold::Signature) => Fold::Signature,
        (Fold::Quote, Fold::Quote) => Fold::Quote,
        (Fold::Signature | Fold::SignatureAndQuote, _) => Fold::SignatureAndQuote,
        (Fold::Quote | Fold::QuoteAndSignature, _) => Fold::QuoteAndSignature,
    }
}

/// What a folded line says.
struct FoldLabel {
    kind: fell_render::Fold,
    lines: usize,
    show_key: bool,
    /// The history is written right to left: the rule is on the right and
    /// the line is set flush right, as the text it stands for.
    rtl: bool,
}

impl FoldLabel {
    /// `··· Quoted text · 12 lines`, and ` · q` on the first fold of the
    /// reader's message.
    fn text(&self) -> String {
        let name = match self.kind {
            fell_render::Fold::Quote => "Quoted text",
            fell_render::Fold::Signature => "Signature",
            fell_render::Fold::SignatureAndQuote => "Signature and quoted text",
            fell_render::Fold::QuoteAndSignature => "Quoted text and signature",
        };
        let mut text = format!("\u{b7}\u{b7}\u{b7} {name}");
        match self.lines {
            0 => {}
            1 => text.push_str(" \u{b7} 1 line"),
            lines => text.push_str(&format!(" \u{b7} {lines} lines")),
        }
        if self.show_key {
            text.push_str(" \u{b7} q");
        }
        text
    }
}

/// A fold's summary and details share an edge. The disclosure keeps both
/// at their natural heights while it moves the blocks below.
fn fold_section(
    theme: &Theme,
    label: FoldLabel,
    folds: FoldView,
    (summary, width): (ReaderColumn, f32),
    reveal: Option<f32>,
    opened: impl FnOnce() -> gpui::AnyElement,
    cx: &mut Context<Inbox>,
) -> gpui::AnyElement {
    disclosure(
        width,
        folds.open,
        reveal,
        || {
            summary
                .place(folded_line(theme, &label, folds, cx))
                // Keep the gap inside the measured row across renderer swaps.
                .pb(px(FOLD_GAP_PX))
                .into_any_element()
        },
        || {
            div()
                .min_h(px(FOLD_ROW_PX))
                .pb(px(8.))
                .child(opened())
                .into_any_element()
        },
    )
}

/// The one line a folded quote or signature shows. A click opens it, as
/// `q` does. It hangs off the same rule as the opened history, and the rule
/// and text take the accent under the pointer, or when the message is the
/// one `q` acts on.
fn folded_line(
    theme: &Theme,
    label: &FoldLabel,
    folds: FoldView,
    cx: &mut Context<Inbox>,
) -> gpui::AnyElement {
    let index = folds.index;
    let rule = if label.show_key {
        motion::mix(theme.border, theme.accent, folds.focused)
    } else {
        theme.border
    };
    let accent = theme.accent;
    history_rule(div(), label.rtl, rule)
        .h(px(FOLD_ROW_PX - FOLD_GAP_PX))
        .flex()
        .items_center()
        .truncate()
        .when(label.rtl, |line| {
            line.max_w(px(reading_measure(theme.ui_px))).justify_end()
        })
        .text_color(rgb(theme.dimmed))
        .child(label.text())
        .when(folds.live, |line| {
            line.cursor_pointer()
                .hover(move |style| style.text_color(rgb(accent)).border_color(rgb(accent)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |inbox, _, window, cx| {
                        if !inbox.search_conversation_live() {
                            return;
                        }
                        window.focus(&inbox.focus);
                        inbox.cancel_pending_keys(cx);
                        inbox.focus_message(index);
                        inbox.session.toggle_quotes(index);
                        cx.notify();
                    }),
                )
        })
        .into_any_element()
}

fn reader_folder_caption(
    folders: &[String],
    width: f32,
    theme: &Theme,
    window: &Window,
) -> Option<gpui::ShapedLine> {
    let first = folders.first()?;
    if width <= 0.0 {
        return None;
    }
    let style = conversation_line_style(window, theme, px(theme.ui_px - 1.));
    let fit = |text: &str| {
        shape_ui_line(window, &style, text, FontWeight::NORMAL, Some(theme.dimmed))
            .filter(|line| f32::from(line.width).ceil() <= width)
    };
    let first_folder = || {
        fit_folder_path(
            &present::display_safe(first),
            FolderFit::Header,
            fit,
            |line| &line.text,
        )
    };
    if folders.len() == 1 {
        return first_folder();
    }
    let labels: Vec<_> = folders
        .iter()
        .map(|folder| present::display_safe(folder))
        .collect();
    fit(&labels.join(" · "))
        .or_else(|| {
            let leaves: Vec<_> = labels
                .iter()
                .map(|folder| folder.rsplit('/').next().unwrap_or(folder))
                .collect();
            fit(&leaves.join(" · "))
        })
        .or_else(first_folder)
}

fn folder_caption(theme: &Theme, folder: gpui::ShapedLine) -> gpui::Div {
    div()
        .flex_none()
        .whitespace_nowrap()
        .text_color(rgb(theme.dimmed))
        .child(folder.text)
}

/// Who else got the message, under its sender. Closed: one line of names
/// that never wraps, then "+N more" and the key. Open (`q`, or a click): a
/// row per group with every address.
#[allow(clippy::too_many_arguments)]
fn recipient_lines(
    theme: &Theme,
    line: &present::RecipientLine,
    open: bool,
    reveal: Option<f32>,
    index: usize,
    (width, fill): (f32, u32),
    folders: &[String],
    status: Option<ReaderStatusSlot<'_>>,
    live: Live,
    window: &Window,
    cx: &mut Context<Inbox>,
) -> gpui::AnyElement {
    let toggle = cx.listener(move |inbox, event: &gpui::ClickEvent, _, cx| {
        if event.standard_click() && !selection_consumed_click() && inbox.search_conversation_live()
        {
            if let gpui::ClickEvent::Mouse(mouse) = event
                && let Some(message) = inbox.session.messages.get(index)
            {
                inbox.recipient_click = Some(RecipientClick {
                    message: message.id.clone(),
                    down: mouse.down.clone(),
                    awaiting_release: false,
                });
            }
            inbox.session.toggle_recipients(index);
            cx.notify();
        }
    });
    let size = px(theme.ui_px - 1.0);
    let style = conversation_line_style(window, theme, size);
    let space = line_px_with_style(window, &style, " ", FontWeight::NORMAL);
    let status_width = status.map_or(0.0, |(_, retry)| {
        reader_status_width(theme, retry, width - 54., window)
    });
    const GAP: f32 = 8.;
    let status = status
        .filter(|_| status_width > 0.0)
        .map(|slot| reader_status_text(theme, slot, status_width));
    let occupied = if status.is_some() {
        status_width + GAP
    } else {
        0.
    };
    // The folder gets a steady place under the date. The recipient names
    // keep most of the row, and loading and retry feedback keep their slot.
    let room = (width * 0.45).min(width - occupied - 90. - GAP);
    let folder = reader_folder_caption(folders, room, theme, window);
    let folder_width = folder
        .as_ref()
        .map_or(0., |line| f32::from(line.width).ceil() + GAP);
    let recipient_width = (width - occupied - folder_width).min(680.);
    let height = style.line_height_in_pixels(window.rem_size());
    let shaped = |text: &str| shape_ui_line(window, &style, text, FontWeight::NORMAL, None);
    let recipient_text = |text: &str, part: Option<(ElementId, HeaderPart)>, round_width| {
        shaped(text).map(|line| {
            let line = header_line(line, height).inherit_style(round_width);
            match part.filter(|_| live.0) {
                Some((id, part)) => line.selectable(id, part),
                None => line,
            }
        })
    };
    let selectable = |id: ElementId, text: &str, part| recipient_text(text, Some((id, part)), true);
    let details = || {
        let rows = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .children(line.groups.iter().map(|group| {
                let field = HeaderField::recipient(group.label);
                div()
                    .id(group.label)
                    .flex()
                    .gap(px(space))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(rgb(theme.dimmed))
                            .children(selectable(
                                "label".into(),
                                group.label,
                                HeaderPart::RecipientLabel(field),
                            )),
                    )
                    .child({
                        // A person's name, address and comma wrap together.
                        let last = group.people.len().saturating_sub(1);
                        div()
                            .flex()
                            .flex_wrap()
                            .flex_1()
                            .min_w(px(0.))
                            .text_color(rgb(theme.foreground))
                            .children(group.people.iter().enumerate().map(|(at, person)| {
                                // The name leads; the address is quieter.
                                let (name, address) = person
                                    .split_once(" <")
                                    .map_or((person.as_str(), ""), |(name, _)| {
                                        (name, &person[name.len()..])
                                    });
                                let comma = if at < last { "," } else { "" };
                                let person_text = div()
                                    .id(ElementId::named_usize("person", at))
                                    .flex()
                                    .min_w(px(0.))
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .children(selectable(
                                        "name".into(),
                                        name,
                                        HeaderPart::Recipient(field),
                                    ))
                                    .child(div().text_color(rgb(theme.dimmed)).children(
                                        selectable(
                                            "address".into(),
                                            &format!("{address}{comma}"),
                                            HeaderPart::RecipientAddress(field),
                                        ),
                                    ));
                                // Each person offers a copy button of their own, in
                                // room kept after them so it never covers the next.
                                let person_text = match group.addresses.get(at).filter(|_| live.0) {
                                    Some(person) => crate::render::copy_region(
                                        format!("{index}/{}/{at}", group.label),
                                        crate::render::CopyTarget::person(
                                            person.name.as_deref(),
                                            &person.email,
                                        ),
                                        fill,
                                        person_text.into_any_element(),
                                    ),
                                    None => person_text.into_any_element(),
                                };
                                div()
                                    .flex()
                                    .min_w(px(0.))
                                    .child(person_text)
                                    .child(div().flex_none().w(px(crate::render::COPY_SLOT_PX)))
                            }))
                            .children(group.only_you.then(|| {
                                div()
                                    .whitespace_nowrap()
                                    .text_color(rgb(theme.dimmed))
                                    .child("only you")
                            }))
                    })
            }))
            .into_any_element();
        crate::render::join_header_text(rows)
    };
    let summary = || {
        // Keep the fitted summary's spaces and punctuation in the layout,
        // with only the recipient fields participating in selection.
        let measure = |text: &str| line_px_with_style(window, &style, text, FontWeight::NORMAL);
        let (full_names, tail, hidden) = present::fit_recipients(line, |names, tail| {
            measure(names) + measure(tail) <= recipient_width
        });
        let names = clip_line(
            window,
            &style,
            &full_names,
            (recipient_width - measure(&tail)).max(24.0),
            FontWeight::NORMAL,
        );
        let plain = |text: &str| recipient_text(text, None, false);
        let mut summary = div()
            .flex()
            .min_w(px(0.))
            .text_color(rgb(theme.dimmed))
            .when(live.0, |names| {
                names.hover(|style| style.text_color(rgb(theme.foreground)))
            });
        let mut shown = line
            .names
            .iter()
            .map(|(_, names)| names.len())
            .sum::<usize>()
            - hidden;
        let mut remaining = names.as_str();
        for (label, people) in &line.names {
            let take = shown.min(people.len());
            if take == 0 || remaining.is_empty() {
                break;
            }
            let bytes = label.len()
                + 1
                + 2 * (take - 1)
                + people[..take].iter().map(String::len).sum::<usize>();
            // Width fitting can clip the sole visible name with an ellipsis.
            let separator = remaining
                .get(bytes..)
                .and_then(|rest| rest.strip_prefix(" · "));
            let text = if separator.is_some() {
                &remaining[..bytes]
            } else {
                remaining
            };
            let group = recipient_text(
                text,
                Some((
                    ElementId::from((ElementId::from("recipient-summary"), *label)),
                    HeaderPart::RecipientSummary(HeaderField::recipient(label)),
                )),
                false,
            )
            .map(|element| {
                element.when(shown == 1 && names != full_names, |element| {
                    element.full_text(&full_names)
                })
            });
            summary = summary.children(group);
            let Some(rest) = separator else {
                break;
            };
            summary = summary.children(plain(" · "));
            remaining = rest;
            shown -= take;
        }
        if let Some((prefix, bcc)) = tail.split_once("bcc ") {
            let count = line
                .groups
                .iter()
                .find(|group| group.only_you)
                .map_or(0, |group| group.people.len().saturating_sub(1));
            let suffix = if count == 0 {
                " · q".into()
            } else {
                format!(" +{count} · q")
            };
            let name = bcc.strip_suffix(&suffix).unwrap_or(bcc);
            summary = summary
                .children(plain(prefix))
                .children(recipient_text(
                    &format!("bcc {name}"),
                    Some((
                        "recipient-summary-bcc".into(),
                        HeaderPart::RecipientSummary(HeaderField::Bcc),
                    )),
                    false,
                ))
                .children(plain(&suffix));
        } else {
            summary = summary.children(plain(&tail));
        }
        crate::render::join_header_text(summary.into_any_element())
    };
    div()
        .w(px(width))
        .pb(px(10.))
        .text_size(size)
        .child(
            div()
                .relative()
                .child(
                    div()
                        .id("recipient-disclosure")
                        .w(px(recipient_width))
                        .when(live.0, |body| body.cursor_pointer().on_click(toggle))
                        .child(disclosure(recipient_width, open, reveal, summary, details)),
                )
                .children((folder.is_some() || status.is_some()).then(|| {
                    div()
                        .absolute()
                        .right_0()
                        .top_0()
                        .flex()
                        .gap(px(GAP))
                        .children(status)
                        .children(folder.map(|folder| folder_caption(theme, folder)))
                })),
        )
        .into_any_element()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StatusPhase {
    OpeningDraft,
    Sync(std::mem::Discriminant<SyncKind>),
    Download,
    Reply(ReplyCheck),
    QueryError(QueryFault),
}

const DETAILS_SUFFIX: &str = " · ? details";

fn status_details_suffix(theme: &Theme) -> gpui::Div {
    let suffix = div()
        .flex_none()
        .whitespace_nowrap()
        .text_color(rgb(theme.error))
        .child(DETAILS_SUFFIX);
    #[cfg(test)]
    let suffix = suffix.on_children_prepainted(|_, _, _| {
        tests::STATUS_DETAILS_COUNT.set(tests::STATUS_DETAILS_COUNT.get() + 1);
    });
    suffix
}

#[derive(Clone)]
struct StatusLabel {
    phase: StatusPhase,
    text: String,
    download: Option<DownloadStatus>,
    color: u32,
    details: bool,
    steady_sync: bool,
}

impl StatusLabel {
    fn opening_draft(theme: &Theme, session: &Session) -> Self {
        Self {
            phase: StatusPhase::OpeningDraft,
            text: "Opening…".into(),
            download: None,
            color: theme.dimmed,
            details: session.has_status_details(),
            steady_sync: false,
        }
    }

    fn new(theme: &Theme, session: &Session, reply_check: Option<ReplyCheck>, width: f32) -> Self {
        let download = reply_check
            .is_none()
            .then(|| session.sync.download_status())
            .flatten();
        let phase = if let Some(check) = reply_check {
            StatusPhase::Reply(check)
        } else if download.is_some() {
            StatusPhase::Download
        } else {
            StatusPhase::Sync(std::mem::discriminant(&session.sync))
        };
        let details = session.has_status_details();
        if matches!(phase, StatusPhase::Sync(_))
            && !session.sync.is_error()
            && let Some(fault) = session.error_fault
        {
            let text = match fault {
                QueryFault::Folder => "Couldn't read folder",
                QueryFault::Message => "Couldn't read conversation",
            };
            return Self {
                phase: StatusPhase::QueryError(fault),
                text: text.into(),
                download: None,
                color: theme.error,
                details,
                steady_sync: false,
            };
        }
        let (text, color) = match reply_check {
            Some(ReplyCheck::Waiting) => ("Reply-To unverified".into(), theme.dimmed),
            Some(ReplyCheck::Checking) => ("Checking Reply-To…".into(), theme.dimmed),
            Some(ReplyCheck::Unavailable) => {
                let key = keymap::binding_text(&session.keymap, Action::SyncNow);
                let label = if width < present::NARROW_WIDTH {
                    format!("Retry Reply-To · {key}")
                } else {
                    format!("Reply-To unavailable · {key} to retry")
                };
                (label, theme.error)
            }
            Some(ReplyCheck::Verified) => (
                format!(
                    "Reply-To verified · {} to reply",
                    keymap::binding_text(&session.keymap, Action::Reply)
                ),
                theme.accent,
            ),
            None => (
                if download.is_some() {
                    String::new()
                } else {
                    session.sync.status()
                },
                if session.sync.is_error() {
                    theme.error
                } else {
                    theme.dimmed
                },
            ),
        };
        Self {
            phase,
            text,
            download,
            color,
            details,
            steady_sync: reply_check.is_none()
                && matches!(
                    session.sync,
                    SyncKind::Connecting
                        | SyncKind::Syncing { progress: None, .. }
                        | SyncKind::Synced { .. }
                ),
        }
    }

    fn draw(
        &self,
        theme: &Theme,
        size: f32,
        room: f32,
        window: &Window,
        fading_count: Option<(&str, f32)>,
    ) -> (gpui::Div, f32) {
        let ui = theme.ui_family.as_ref();
        let details_width = if self.details {
            bar_px(window, DETAILS_SUFFIX, size, ui)
        } else {
            0.
        };
        let label = div()
            .flex_none()
            .flex()
            .items_baseline()
            .whitespace_nowrap()
            .text_size(px(size))
            .text_color(rgb(self.color));
        let Some(DownloadStatus {
            prefix,
            done,
            total,
            suffix,
        }) = &self.download
        else {
            let width = (bar_px(window, &self.text, size, ui) + details_width).ceil();
            let label = label.child(self.text.clone()).when(self.details, |label| {
                label.child(status_details_suffix(theme))
            });
            return (label, width);
        };
        let figures = tabular_style(window, theme, size);
        let figure_width =
            |text| line_px_with_style(window, &figures, text, FontWeight::NORMAL).ceil();
        let count_room = figure_width(total)
            .max(figure_width(done))
            .max(fading_count.map_or(0., |(old, _)| figure_width(old)));
        let suffix_width = bar_px(window, suffix, size, ui).ceil();
        let prefix_room = room - count_room - suffix_width - details_width;
        let short;
        let prefix = if bar_px(window, prefix, size, ui).ceil() > prefix_room {
            short = format!("Downloading {total} · ");
            &short
        } else {
            prefix
        };
        let width =
            bar_px(window, prefix, size, ui).ceil() + count_room + suffix_width + details_width;
        let shown = fading_count.map_or(1.0, |(_, progress)| progress);
        let label = label
            .child(div().flex_none().child(prefix.clone()))
            .child(
                div()
                    .relative()
                    .w(px(count_room))
                    .flex_none()
                    .font(figures.font())
                    .child(div().text_right().opacity(shown).child(done.clone()))
                    .children(fading_count.map(|(old, progress)| {
                        div()
                            .absolute()
                            .right_0()
                            .top_0()
                            .opacity(1.0 - progress)
                            .child(old.to_owned())
                    })),
            )
            .child(div().flex_none().child(suffix.clone()))
            .when(self.details, |label| {
                label.child(status_details_suffix(theme))
            });
        (label, width)
    }
}

#[derive(Default)]
struct StatusLabels {
    current: Option<StatusLabel>,
    outgoing: Option<(StatusLabel, Transition)>,
    count_fade: motion::NumberFade<String>,
}

struct StatusLabelsFrame {
    pan_focused: bool,
    /// Keyboard visual mode is selecting reader text: its mode label.
    reader_visual: Option<&'static str>,
    /// A count typed in visual mode.
    visual_count: usize,
    /// A prefix typed in visual mode, such as the `g` of `gg`.
    visual_prefix: &'static str,
    image_failure: Option<web_mail::ImageFailurePaint>,
    current: StatusLabel,
    outgoing: Option<(StatusLabel, f32)>,
    count_fade: Option<(String, f32)>,
}

impl StatusLabels {
    fn update(&mut self, next: StatusLabel, motion: Motion, now: Instant) -> StatusLabelsFrame {
        let old = self.current.replace(next.clone());
        if self
            .outgoing
            .as_ref()
            .is_some_and(|(_, fade)| !fade.running(now))
        {
            self.outgoing = None;
        }
        if let Some(old) = old {
            if old.phase == StatusPhase::OpeningDraft
                && old.phase != next.phase
                && old.details == next.details
            {
                self.outgoing = None;
                self.count_fade = motion::NumberFade::default();
            } else if old.phase != next.phase || old.details != next.details {
                self.outgoing = motion.start(motion::FADE, now).map(|fade| (old, fade));
                self.count_fade = motion::NumberFade::default();
            } else if let (Some(old_download), Some(next_download)) =
                (&old.download, &next.download)
                && old_download.done != next_download.done
                && self.outgoing.is_none()
            {
                self.count_fade
                    .change(old_download.done.clone(), motion, now);
            }
        }
        StatusLabelsFrame {
            pan_focused: false,
            reader_visual: None,
            visual_count: 0,
            visual_prefix: "",
            image_failure: None,
            current: next,
            count_fade: self
                .count_fade
                .frame(now)
                .map(|(old, shown)| (old.clone(), shown)),
            outgoing: self
                .outgoing
                .as_ref()
                .map(|(prior, fade)| (prior.clone(), fade.linear(now))),
        }
    }
}

impl StatusLabelsFrame {
    fn details_opacity(&self) -> f32 {
        match &self.outgoing {
            Some((old, elapsed)) if old.details && !self.current.details => {
                motion::fade_out(*elapsed)
            }
            Some((old, elapsed)) if !old.details && self.current.details => {
                motion::ease_out(*elapsed)
            }
            _ => f32::from(self.current.details),
        }
    }

    fn fading_count(&self) -> Option<(&str, f32)> {
        self.count_fade
            .as_ref()
            .map(|(old, shown)| (old.as_str(), *shown))
    }

    fn draw(&self, theme: &Theme, size: f32, room: f32, window: &Window) -> (gpui::Div, f32) {
        let Some((old, elapsed)) = &self.outgoing else {
            return self
                .current
                .draw(theme, size, room, window, self.fading_count());
        };

        // Keep both measures while the phase changes. Only a brief, dim
        // overlap passes through the middle of the fade.
        let (current, width) = self.current.draw(theme, size, room, window, None);
        let (old, old_width) = old.draw(theme, size, room, window, None);
        let width = width.max(old_width);
        let incoming = motion::ease_out((*elapsed - 0.45) / 0.55);
        let outgoing = motion::fade_out(*elapsed / 0.6);
        (
            div()
                .flex_none()
                .relative()
                .w(px(width))
                .child(current.opacity(incoming))
                .child(old.absolute().top_0().left_0().opacity(outgoing)),
            width,
        )
    }
}

fn status_font_size(theme: &Theme) -> f32 {
    (theme.ui_px - 1.0).max(12.0)
}

/// Mode, sync state and one notice. Which-key and the optional frame
/// readout use the trailing room.
fn status_bar(
    theme: &Theme,
    session: &Session,
    status: StatusMotion,
    (labels, frame_readout): (StatusLabelsFrame, Option<(f32, gpui::Div)>),
    link_preview: reader_links::PreviewFrame,
    width: f32,
    window: &Window,
) -> gpui::Div {
    // A notice takes the room of the keys being typed (a count, a chord's
    // prefix), entering or leaving, so its text never re-flows as it fades.
    // Those keys fade under it at the right.
    let noticed = status.notice.is_some() || status.leaving.is_some();
    let narrow = width < present::NARROW_WIDTH;
    let notice_opacity = status
        .notice
        .iter()
        .chain(status.leaving.iter())
        .map(|(_, opacity)| *opacity)
        .fold(0.0, f32::max);
    let hint = if session.chord.is_empty() {
        String::new()
    } else {
        session.prefix_text()
    };
    let count = if labels.reader_visual.is_some()
        && (labels.visual_count > 0 || !labels.visual_prefix.is_empty())
    {
        let digits = if labels.visual_count > 0 {
            labels.visual_count.to_string()
        } else {
            String::new()
        };
        format!("{digits}{} ", labels.visual_prefix)
    } else if session.count.is_empty() {
        String::new()
    } else {
        format!("{} ", session.count)
    };
    let size = status_font_size(theme);
    let ui = theme.ui_family.as_ref();
    let mono = theme.mono_family.as_ref();
    let hint_opacity = status.hints;
    let (padding, gap) = if width < 420. { (8., 6.) } else { (14., 12.) };
    let readout_room = frame_readout.as_ref().map_or(0., |(width, _)| width + gap);
    let width = width - readout_room;
    let mode = if labels.pan_focused {
        "wide"
    } else if let Some(mode) = labels.reader_visual {
        mode
    } else {
        session.mode_label()
    };
    let mode_width = bar_px(window, mode, size, mono);
    let dot_width = bar_px(window, "·", size, ui);
    let outage = session.worker_outage();
    let details_opacity = labels.details_opacity();
    let status_has_details =
        labels.current.details || labels.outgoing.as_ref().is_some_and(|(old, _)| old.details);
    // Keep the sync label's room stable as a notice enters or leaves.
    let trailing = (gap + dot_width).max(16.)
        + if noticed || hint.is_empty() && count.is_empty() {
            0.
        } else {
            gap + bar_px(window, &format!("{count}{hint}"), size, mono)
        };
    let sync_room = width - 2. * padding - 3. * gap - mode_width - dot_width - trailing;
    // What the bar spends before the notice, measured as drawn: the
    // padding, the mode in mono, sync, the dots, the gaps between the
    // children. No typed keys show beside a notice, so no air after it.
    let draw_sync = |size| {
        if let Some(worker) = outage {
            let key = keymap::binding_text(&session.keymap, Action::OpenDiagnosticLog);
            let text = worker.outage_notice();
            let details_width = if details_opacity > 0.0 {
                bar_px(window, DETAILS_SUFFIX, size, ui)
            } else {
                0.
            };
            let width = bar_px(window, text, size, ui)
                + status_hint_width(window, (&key, " for log"), size, ui, mono)
                + details_width;
            let label = div()
                .flex()
                .items_baseline()
                .text_size(px(size))
                .whitespace_nowrap()
                .text_color(rgb(theme.error))
                .child(status_text(
                    text.to_owned(),
                    Some((&key, " for log")),
                    theme,
                ))
                .when(details_opacity > 0.0, |label| {
                    label.child(status_details_suffix(theme).opacity(details_opacity))
                });
            (label, width)
        } else if !noticed
            && !narrow
            && labels.current.steady_sync
            && labels
                .outgoing
                .as_ref()
                .is_none_or(|(old, _)| old.steady_sync)
        {
            // Keep the routine sync slot fixed even while its text fades.
            let width = bar_px(window, "synced just now · 0000 new", size, ui).ceil();
            let (label, label_width) = labels.draw(theme, size, sync_room, window);
            let width = width.max(label_width);
            (label.w(px(width)).truncate(), width)
        } else {
            labels.draw(theme, size, sync_room, window)
        }
    };
    let (label, sync_width) = draw_sync(size);
    // The count slot is measured for every digit of the total. Tight
    // windows give the full label room even when both numbers are long.
    let (label, sync_width) = if sync_width > sync_room {
        let fitted_size = (size * (sync_room - 3.).max(0.) / sync_width).max(1.);
        draw_sync(fitted_size)
    } else {
        (label, sync_width)
    };
    let shared_width = 2. * padding + 2. * gap + mode_width + dot_width;
    let used = shared_width
        + if narrow {
            0.
        } else {
            sync_width + 2. * gap + dot_width
        };
    let scale = window.scale_factor();
    let notice_text = |toast: &Toast, opacity: f32, dy: f32| {
        let hint = toast
            .hint
            .as_ref()
            .map(|(key, suffix)| (key.as_str(), *suffix));
        // The sync hint stays with the sync label as it fades. Only a
        // notice that offers details of its own can show the hint here.
        let own_details = toast.details && (narrow || !status_has_details);
        let tail_width = |size| {
            let hint_width =
                hint.map_or(0.0, |hint| status_hint_width(window, hint, size, ui, mono));
            hint_width
                + if own_details {
                    bar_px(window, DETAILS_SUFFIX, size, ui)
                } else {
                    0.
                }
        };
        let room = (width - used).max(0.0);
        let text = toast.text.as_str();
        let notice_size = if narrow
            && toast.alert
            && toast.label.is_none()
            && (hint.is_none() || !toast.text.contains('“'))
        {
            let natural = bar_px(window, text, size, ui) + tail_width(size);
            if natural > room {
                (size * (room - 2.).max(0.) / natural).max(11.)
            } else {
                size
            }
        } else {
            size
        };
        let room = (room - tail_width(notice_size)).max(0.0);
        let measure = |text: &str| bar_px(window, text, notice_size, ui);
        let text = toast.label.as_ref().map_or_else(
            || present::fit_notice(text, room, measure),
            |label| label.fit(room, measure),
        );
        #[cfg(test)]
        let fitted = text.clone();
        let notice = div()
            .flex()
            .items_baseline()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .text_size(px(notice_size))
            .text_color(rgb(
                if toast.text == present::DRAFT_SAVE_PREFIX
                    || present::is_pending_draft_save_warning(&toast.text)
                {
                    theme.star
                } else if toast.alert {
                    theme.error
                } else {
                    theme.foreground
                },
            ))
            .when(opacity < 1.0, |text| text.opacity(opacity))
            .when(dy.abs() >= 0.01, |text| {
                text.relative().top(px(motion::snap(dy, scale)))
            })
            .child(status_text(text, hint, theme))
            .when(own_details, |text| {
                let details = status_details_suffix(theme).when(!toast.alert, |details| {
                    details.text_color(rgb(theme.dimmed))
                });
                text.child(details)
            });
        #[cfg(test)]
        let notice = notice.on_children_prepainted(move |_, _, _| {
            tests::STATUS_NOTICE_TEXT.replace(Some(fitted.clone()));
        });
        notice
    };
    let label = label.opacity(status.sync_opacity);
    let (wide_sync, narrow_sync) = if narrow {
        (None, Some(label))
    } else {
        (Some(label), None)
    };
    let (notice_dy, leaving_dy) = (status.notice_dy, status.leaving_dy);
    let hints = (!count.is_empty() || !hint.is_empty()).then(|| {
        div()
            .font_family_opt(theme.mono_family.clone())
            .text_color(rgb(if session.chord.is_empty() {
                theme.dimmed
            } else {
                theme.accent
            }))
            .when(hint_opacity < 1.0, |hints| hints.opacity(hint_opacity))
            .child(format!("{count}{hint}"))
    });
    let link_visible = link_preview
        .visible
        .filter(|_| hints.is_none() && (!narrow || !status_has_details));
    let link_layer = link_visible.and_then(|(preview, alpha)| {
        let notice_room = if narrow {
            0.0
        } else {
            // Wide layouts leave a place for link notices next to the preview.
            bar_px(window, reader_links::OPEN_FAILED, size, ui).ceil() + gap
        };
        let room = (width - used - notice_room - 2.).max(0.).floor();
        let style = conversation_line_style(window, theme, px(size));
        let text = preview.fitted_text(room, window, &style)?;
        Some((text, preview.mismatch, alpha))
    });
    let link_opacity = link_layer.as_ref().map_or(0.0, |(_, _, alpha)| *alpha);
    // The narrow preview takes turns with sync in one cell. The link
    // itself can swap destinations independently during its turn.
    let link_visibility = link_layer
        .as_ref()
        .map_or(0.0, |_| link_preview.link_visibility);
    // A wide notice can already be visible when a resize puts it in the
    // same cell as sync and the preview.
    let narrow_opacity = if notice_opacity > 0.0 {
        0.0
    } else {
        status.sync
    };
    let narrow_sync_opacity = narrow_opacity * (1.0 - 2.0 * link_visibility).max(0.0);
    let link_opacity = (if narrow {
        narrow_opacity * link_opacity.min((2.0 * link_visibility - 1.0).max(0.0))
    } else {
        link_opacity
    }) * (1.0 - status.notice_slot);
    #[cfg(test)]
    tests::STATUS_TEXT_OPACITIES.set((link_opacity, narrow_sync_opacity));
    let text = status
        .leaving
        .filter(|(_, opacity)| *opacity > 0.0)
        .map(|(toast, opacity)| (toast, opacity, leaving_dy, None))
        .or_else(|| {
            status
                .notice
                .filter(|(_, opacity)| *opacity > 0.0)
                .map(|(toast, opacity)| (toast, opacity, notice_dy, labels.image_failure))
        });
    div()
        .relative()
        .h(px(30.))
        .px(px(padding))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(gap))
        .border_t(px(1.))
        .border_color(rgb(theme.border))
        .bg(rgb(theme.surface))
        .text_size(px(size))
        .child(
            div()
                .font_family_opt(theme.mono_family.clone())
                .text_color(rgb(if session.visual {
                    theme.accent
                } else {
                    theme.dimmed
                }))
                .child(mode),
        )
        .when(!narrow, |bar| {
            bar.child(div().flex_none().text_color(rgb(theme.dimmed)).child("·"))
                .child(wide_sync.unwrap().flex_none())
        })
        // In a narrow window sync and the notice share a separator and cell.
        .when(narrow || noticed, |bar| {
            bar.child(
                div()
                    .flex_none()
                    .text_color(rgb(theme.dimmed))
                    .opacity(if narrow {
                        (narrow_sync_opacity * status.sync_opacity).max(notice_opacity)
                    } else {
                        notice_opacity
                    })
                    .child("·"),
            )
        })
        .child(
            div()
                .relative()
                .flex_1()
                .h_full()
                .min_w(px(0.))
                .flex()
                .items_center()
                // Air before the typed keys, so a long message never runs into them.
                .when(!noticed, |cell| cell.pr(px(16.)))
                .overflow_hidden()
                .when(narrow && status.sync > 0.0, |cell| {
                    cell.child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .opacity(narrow_sync_opacity)
                            .child(narrow_sync.unwrap().min_w_0().truncate()),
                    )
                })
                .when_some(text, |cell, (toast, opacity, dy, image_failure)| {
                    cell.child(
                        notice_text(&toast, opacity, dy)
                            .when_some(image_failure, |notice, failure| {
                                notice.relative().child(failure.element())
                            }),
                    )
                })
                .children(link_layer.map(|(text, mismatch, _)| {
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_end()
                        .opacity(link_opacity)
                        .child(
                            div()
                                .flex_none()
                                .whitespace_nowrap()
                                .text_color(rgb(if mismatch {
                                    theme.error
                                } else {
                                    theme.foreground
                                }))
                                .child(text),
                        )
                })),
        )
        .map(|bar| match hints {
            Some(hints) if !noticed => bar.child(hints),
            // Beside a notice the hints sit where they would be, out of its
            // way, while they fade.
            Some(hints) if hint_opacity > 0.0 => bar.child(
                div()
                    .absolute()
                    .top(px(0.))
                    .bottom(px(0.))
                    .right(px(padding + readout_room))
                    .flex()
                    .items_center()
                    .child(hints),
            ),
            _ => bar,
        })
        .children(frame_readout.map(|(_, readout)| readout))
}

fn overlay_live_draft(
    mut draft: DraftSummary,
    snap: fell_core::compose::Snapshot,
    lock: Option<fell_core::compose::SendLock>,
    receipt: Option<fell_core::compose::SaveReceipt>,
    write_back: bool,
) -> Option<DraftSummary> {
    use fell_core::compose::{AddressView, SaveReceipt, SendLock};

    let raw = |items: Vec<AddressView>| -> Vec<String> {
        items.into_iter().map(|item| item.raw).collect()
    };
    let to = raw(snap.to);
    let cc = raw(snap.cc);
    let bcc = raw(snap.bcc);
    match lock {
        Some(SendLock::Sent) => return None,
        Some(_) => {
            draft.maybe_sent = true;
            draft.not_on_server = false;
            draft.server_save_failed = false;
        }
        None if write_back => match receipt {
            Some(SaveReceipt::ServerFailed) => {
                draft.not_on_server = true;
                draft.server_save_failed = true;
                draft.local_server_save_failed = true;
            }
            Some(SaveReceipt::Server(_)) if draft.local_server_save_failed => {
                // This revision reached the outbox. A stale local failure
                // cannot keep it red, even when the Markdown is unchanged.
                draft.not_on_server = false;
                draft.server_save_failed = false;
            }
            _ if draft.server_save_failed => {
                // Editing a failed save starts a retry. An ordinary pending
                // revision stays quiet until its own save runs late.
                draft.server_save_failed =
                    draft.matches_saved_text(&snap.text).unwrap_or_else(|| {
                        draft.from == snap.from
                            && draft.to == to
                            && draft.cc == cc
                            && draft.bcc == bcc
                            && draft.subject == snap.subject
                            && draft.body.trim_end_matches('\n') == snap.body.trim_end_matches('\n')
                            && draft.in_reply_to == snap.in_reply_to
                    });
            }
            _ => {}
        },
        None => {}
    }
    draft.local_server_save_failed &= draft.server_save_failed;
    draft.to = to;
    draft.cc = cc;
    draft.bcc = bcc;
    draft.subject = snap.subject;
    draft.unavailable_attachments = snap
        .attachments
        .into_iter()
        .filter_map(|file| file.missing.then_some(file.path))
        .collect();
    draft.body = snap.body;
    draft.from = snap.from;
    draft.reply_context = snap.reply_context;
    draft.forwarded = snap.forwarded;
    draft.in_reply_to = snap.in_reply_to.filter(|id| !id.trim().is_empty());
    Some(draft)
}

fn draft_notice(keymap: &keymap::Keymap, text: String, alert: bool) -> Toast {
    let hint = text
        .starts_with(fell_core::compose::SERVER_DRAFT_SAVE_FAILED)
        .then(|| {
            (
                keymap::binding_text(keymap, Action::OpenDiagnosticLog),
                " for log",
            )
        });
    Toast {
        text,
        alert,
        hint,
        details: false,
        label: None,
    }
}

fn status_hint_width(
    window: &Window,
    (key, suffix): (&str, &str),
    size: f32,
    ui: Option<&String>,
    mono: Option<&String>,
) -> f32 {
    bar_px(window, " · ", size, ui)
        + bar_px(window, key, size, mono)
        + bar_px(window, suffix, size, ui)
}

fn status_text(text: String, hint: Option<(&str, &str)>, theme: &Theme) -> gpui::Div {
    let Some((key, suffix)) = hint else {
        return div().child(text);
    };
    div()
        .flex()
        .items_baseline()
        .child(format!("{text} · "))
        .child(
            div()
                .font_family(
                    theme
                        .mono_family
                        .clone()
                        .unwrap_or_else(|| "monospace".into()),
                )
                .text_color(rgb(theme.accent))
                .child(key.to_owned()),
        )
        .child(suffix.to_owned())
}

/// `(opacity, rise)`: the popup fades in as it rises the last few pixels.
fn which_key_popup(
    theme: &Theme,
    session: &Session,
    window: &Window,
    (opacity, rise): (f32, f32),
) -> gpui::Div {
    let items = session.which_items();
    let font_size = px(theme.ui_px);
    let label_style = conversation_line_style(window, theme, font_size);
    let mut key_style = label_style.clone();
    if let Some(family) = &theme.mono_family {
        key_style.font_family = family.clone().into();
    }
    let key_width = which_key_column_width(&items, theme.ui_px, |key| {
        window
            .text_system()
            .shape_line(
                key.to_owned().into(),
                font_size,
                &[key_style.to_run(key.len())],
                None,
            )
            .width
    });
    let has_groups = items.iter().any(|item| item.is_group);
    let text = window.text_system();
    let label_line = text.shape_line("x".into(), font_size, &[label_style.to_run(1)], None);
    let x_height = label_line
        .font_id_for_index(0)
        .map(|font| text.x_height(font, font_size))
        .filter(|height| *height > px(0.))
        .unwrap_or(font_size * 0.55);
    let chevron_offset = (label_line.ascent - label_line.descent - x_height) / 2.;
    div()
        .absolute()
        .bottom(px(40. - rise))
        .opacity(opacity)
        .left(px(16.))
        .bg(rgb(theme.surface))
        .border_1()
        .border_color(rgb(theme.border))
        .rounded_md()
        .shadow_lg()
        .px(px(12.))
        .py(px(10.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(
            div()
                .pb(px(4.))
                .text_color(rgb(theme.dimmed))
                .font_family_opt(theme.mono_family.clone())
                .child(session.prefix_text()),
        )
        .children(items.into_iter().map(|item| {
            div()
                .flex()
                .items_center()
                .child(
                    div()
                        .w(key_width)
                        .flex_none()
                        .font_family_opt(theme.mono_family.clone())
                        .text_color(rgb(theme.accent))
                        .child(item.key),
                )
                .child(div().flex_1().child(item.label))
                .when(has_groups, |row| {
                    row.child(
                        div()
                            .ml(font_size)
                            .w(font_size)
                            .flex_none()
                            .flex()
                            .justify_end()
                            .children(item.is_group.then(|| {
                                which_key_chevron(font_size, chevron_offset, theme.dimmed)
                            })),
                    )
                })
        }))
}

fn which_key_chevron(font_size: Pixels, offset: Pixels, color: u32) -> impl IntoElement {
    gpui::canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let center = bounds.center();
            let y = center.y + offset;
            let half_width = font_size * 0.15;
            let half_height = font_size * 0.29;
            let mut path = gpui::PathBuilder::stroke(font_size * 0.13);
            path.move_to(point(center.x - half_width, y - half_height));
            path.line_to(point(center.x + half_width, y));
            path.line_to(point(center.x - half_width, y + half_height));
            if let Ok(path) = path.build() {
                window.paint_path(path, rgb(color));
            }
        },
    )
    .w(font_size * 0.5)
    .h(font_size)
}

fn which_key_column_width(
    items: &[keymap::WhichItem],
    ui_px: f32,
    measure: impl Fn(&str) -> Pixels,
) -> Pixels {
    let widest = items
        .iter()
        .map(|item| measure(&item.key))
        .fold(px(0.), |widest, width| widest.max(width));
    widest.ceil() + px(ui_px * (16. / 15.))
}

const PALETTE_PX: f32 = 560.0;
const PICKER_PX: f32 = 420.0;
const PALETTE_MAX_PX: f32 = 420.0;
const PICKER_MAX_PX: f32 = 380.0;
const PALETTE_ROW_PX: f32 = 36.0;
const PALETTE_ROW_MARGIN: f32 = 4.0;
const PALETTE_ROW_PAD: f32 = 10.0;
const ABOUT_ROW_PAD_Y: f32 = 7.0;
const ABOUT_ROW_GAP: f32 = 2.0;
const PICKER_ROW_PX: f32 = 34.0;
const PICKER_GROUP_GAP: f32 = 8.0;
const PICKER_ROW_MARGIN: f32 = 4.0;
const PICKER_ROW_PAD: f32 = 10.0;
/// Where the palette, folder picker and help card sit below the window's top.
const CARD_TOP_PX: f32 = 72.0;
const AGENT_CARD_WIDTH: f32 = 560.0;

/// How tall the open palette or folder picker should be to hold its items
/// (its border, the 44 px query line and 4 px above and below the rows),
/// up to its maximum and the window. `None` for any other overlay.
fn card_fit(
    session: &Session,
    choices: &[PickerChoice],
    theme: &Theme,
    window: &Window,
) -> Option<f32> {
    let room = f32::from(window.viewport_size().height) - CARD_TOP_PX - 16.0;
    match session.visible_overlay() {
        Overlay::Palette => {
            let rows_px = session.palette().into_iter().map(|item| match item.action {
                Action::About => about_palette_height(theme, window),
                _ => PALETTE_ROW_PX,
            });
            Some(present::card_height(rows_px.sum(), PALETTE_MAX_PX, room))
        }
        Overlay::Folders => {
            let empty_row = choices.is_empty()
                && matches!(
                    session.folder_intent,
                    FolderIntent::Label
                        | FolderIntent::LabelList
                        | FolderIntent::Merge
                        | FolderIntent::Account
                        | FolderIntent::CopyAddress
                );
            Some(picker_card_height(
                choices
                    .iter()
                    .map(|choice| choice.divider)
                    .chain(empty_row.then_some(false)),
                room,
            ))
        }
        Overlay::Snooze => Some(snooze::card_height(session.snooze.error)),
        Overlay::Agents => Some(agents::card_height(&session.agents, room)),
        Overlay::AgentActivity => Some(activity::card_height(room)),
        Overlay::Settings => Some(settings::card_height(
            &session.settings_nav,
            room,
            window.viewport_size().width < px(500.),
            theme.ui_px,
        )),
        _ => None,
    }
}

fn picker_card_height(dividers: impl DoubleEndedIterator<Item = bool>, room: f32) -> f32 {
    let capacity = room.min(PICKER_MAX_PX) - present::CARD_CHROME_PX;
    // Measure from the last row so maximum scroll lands on a row boundary.
    // Only dividers between visible rows count toward the scroll viewport.
    let mut rows = 0.0;
    let mut divider = false;
    for before in dividers.rev() {
        let next = rows + PICKER_ROW_PX + if divider { PICKER_GROUP_GAP + 1.0 } else { 0.0 };
        if next > capacity {
            rows = rows.max(PICKER_ROW_PX);
            break;
        }
        rows = next;
        divider = before;
    }
    present::card_height(rows, PICKER_MAX_PX, room)
}

/// The build stamp wraps at the same width and line height used in the row.
fn about_palette_height(theme: &Theme, window: &Window) -> f32 {
    let mono_px = theme.mono_px.max(12.0);
    let mut style = conversation_line_style(window, theme, px(mono_px));
    if let Some(family) = &theme.mono_family {
        style.font_family = family.clone().into();
    }
    let width = f32::from(window.viewport_size().width).min(PALETTE_PX);
    let text_width = (width - 2.0 - 2.0 * (PALETTE_ROW_MARGIN + PALETTE_ROW_PAD)).max(1.0);
    let stamp = fell_version::VERSION;
    let lines = window.text_system().shape_text(
        stamp.into(),
        px(mono_px),
        &[style.to_run(stamp.len())],
        Some(px(text_width)),
        None,
    );
    let stamp_height = lines
        .ok()
        .and_then(|lines| {
            lines
                .first()
                .map(|line| f32::from(line.size(px(mono_px + 4.0)).height))
        })
        .unwrap_or(mono_px + 4.0);
    theme.ui_px + 4.0 + stamp_height + 2.0 * ABOUT_ROW_PAD_Y + ABOUT_ROW_GAP
}
/// `(opacity, drop)`: the card fades in as it settles the last few pixels
/// down; its width never changes, so nothing in it re-flows. `card`: the
/// palette's or folder picker's height, easing to fit its items. `live`: false
/// for one fading out after it closed, which takes no input: clicks go
/// through to what is under it.
#[allow(clippy::too_many_arguments)]
fn overlay(
    theme: &Theme,
    session: &Session,
    (opacity, drop): (f32, f32),
    card: Option<f32>,
    live: bool,
    snooze_anchor: (f32, f32),
    palette_scroll: &ScrollHandle,
    folder_scroll: &ScrollHandle,
    picker: PickerCard<'_>,
    help: Option<(f32, gpui::Div)>,
    section_card: Option<gpui::Div>,
    window: &Window,
    cx: &mut Context<Inbox>,
) -> gpui::Div {
    let snoozing = session.overlay == Overlay::Snooze;
    let top = if snoozing {
        snooze_anchor.1
    } else {
        help.as_ref().map_or(CARD_TOP_PX, |(top, _)| *top)
    };
    div()
        .absolute()
        .top(px(0.))
        .left(px(0.))
        .right(px(0.))
        .bottom(px(0.))
        .flex()
        .justify_center()
        .pt(px((top - drop).max(0.)))
        .when(snoozing, |layer| layer.pl(px(snooze_anchor.0)))
        .when(
            matches!(
                session.overlay,
                Overlay::About
                    | Overlay::Agents
                    | Overlay::AgentActivity
                    | Overlay::Settings
                    | Overlay::Snooze
            ),
            |layer| layer.items_start(),
        )
        .when(live, |layer| {
            layer.occlude().on_mouse_down(
                MouseButton::Left,
                cx.listener(|inbox, _, _, cx| {
                    inbox.session.dismiss_overlay();
                    cx.notify();
                }),
            )
        })
        .child(match session.overlay {
            Overlay::Palette => palette(theme, session, palette_scroll, cx)
                .when_some(card, |card, height| card.h(px(height)))
                .opacity(opacity)
                .into_any_element(),
            Overlay::Folders => {
                folder_picker(theme, session, folder_scroll, picker, live, window, cx)
                    .when_some(card, |card, height| card.h(px(height)))
                    .opacity(opacity)
                    .into_any_element()
            }
            Overlay::Snooze => snooze::card(
                theme,
                &session.snooze,
                opacity,
                card,
                f32::from(window.viewport_size().width) - snooze_anchor.0,
                cx,
            )
            .into_any_element(),
            Overlay::Help => help
                .map_or_else(div, |(_, content)| content)
                .opacity(opacity)
                .into_any_element(),
            Overlay::About => about(theme, cx).opacity(opacity).into_any_element(),
            Overlay::Agents | Overlay::AgentActivity | Overlay::Settings => section_card
                .unwrap_or_else(div)
                .opacity(opacity)
                .into_any_element(),
            Overlay::None => div().into_any_element(),
        })
}

fn palette_caret(theme: &Theme) -> gpui::Div {
    div().flex_none().w(px(2.)).h(px(16.)).bg(rgb(theme.accent))
}

fn palette(
    theme: &Theme,
    session: &Session,
    scroll: &ScrollHandle,
    cx: &mut Context<Inbox>,
) -> gpui::Div {
    let items = session.palette();
    let selected = session.palette_index;
    div()
        .w(px(PALETTE_PX))
        .max_w_full()
        .max_h(px(PALETTE_MAX_PX))
        .bg(rgb(theme.surface))
        .border_1()
        .border_color(rgb(theme.border))
        .rounded_md()
        .shadow_lg()
        .flex()
        .flex_col()
        .overflow_hidden()
        .on_mouse_down(
            MouseButton::Left,
            // A card fading out after it closed lets clicks through.
            cx.listener(|inbox, _, _, cx| {
                if inbox.session.overlay != Overlay::None {
                    cx.stop_propagation();
                }
            }),
        )
        .child(
            div()
                .h(px(44.))
                .px(px(14.))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .border_b(px(1.))
                .border_color(rgb(theme.border))
                .child(div().text_color(rgb(theme.accent)).child(":"))
                .child(div().child(session.palette_query.clone()))
                .child(palette_caret(theme)),
        )
        .child(
            div()
                .id("palette-rows")
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .track_scroll(scroll)
                .py(px(4.))
                .children(items.iter().enumerate().map(|(index, item)| {
                    let is_about = item.action == Action::About;
                    let detail = match item.action {
                        Action::About => fell_version::VERSION,
                        Action::Notifications(mode) if session.notification_mode == Some(mode) => {
                            "✓"
                        }
                        _ => item.binding.as_str(),
                    };
                    let choice = item.clone();
                    div()
                        .id(gpui::ElementId::named_usize("palette", index))
                        .when(!is_about, |row| row.h(px(PALETTE_ROW_PX)))
                        .mx(px(PALETTE_ROW_MARGIN))
                        .px(px(PALETTE_ROW_PAD))
                        .flex()
                        .flex_row()
                        .items_center()
                        .rounded_md()
                        .bg(rgb(if index == selected {
                            theme.selection
                        } else {
                            theme.surface
                        }))
                        .text_color(rgb(if index == selected {
                            theme.on_selection
                        } else {
                            theme.foreground
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |inbox, _, window, cx| {
                                // A palette fading out takes no clicks.
                                if inbox.session.overlay != Overlay::Palette {
                                    return;
                                }
                                cx.stop_propagation();
                                window.focus(&inbox.focus);
                                inbox.reveal.cancel_pending();
                                let page = inbox.page_rows();
                                let before = inbox.before_step();
                                let step = inbox.session.confirm_palette(choice.clone(), page);
                                inbox.apply_step_with_input(step, before, false, Some(window), cx);
                            }),
                        )
                        .when(is_about, |row| {
                            row.flex_col()
                                .items_start()
                                .py(px(ABOUT_ROW_PAD_Y))
                                .gap(px(ABOUT_ROW_GAP))
                        })
                        .child(
                            div()
                                .when(!is_about, |label| label.flex_1().min_w_0().truncate())
                                .when(is_about, |label| label.line_height(px(theme.ui_px + 4.0)))
                                .child(item.label.clone()),
                        )
                        .child(
                            div()
                                .when(detail != "✓", |slot| {
                                    slot.font_family_opt(theme.mono_family.clone())
                                })
                                .text_size(px(theme.mono_px.max(12.0)))
                                .when(is_about, |stamp| {
                                    stamp
                                        .w_full()
                                        .line_height(px(theme.mono_px.max(12.0) + 4.0))
                                })
                                .text_color(rgb(if index == selected {
                                    theme.on_selection
                                } else {
                                    theme.dimmed
                                }))
                                .child(detail.to_owned()),
                        )
                })),
        )
}

fn about(theme: &Theme, cx: &mut Context<Inbox>) -> gpui::Div {
    div()
        .w(px(420.))
        .mx(px(12.))
        .p(px(16.))
        .bg(rgb(theme.surface))
        .border_1()
        .border_color(rgb(theme.border))
        .rounded_md()
        .shadow_lg()
        .flex()
        .flex_col()
        .gap(px(8.))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|inbox, _, _, cx| {
                if inbox.session.overlay == Overlay::About {
                    cx.stop_propagation();
                }
            }),
        )
        .child(div().font_weight(FontWeight::SEMIBOLD).child("About Fell"))
        .child(
            div()
                .font_family_opt(theme.mono_family.clone())
                .text_size(px(theme.mono_px.max(12.0)))
                .child(fell_version::VERSION),
        )
}

struct PickerCard<'a> {
    choices: &'a [PickerChoice],
    prompt: &'a str,
    target: Option<&'a str>,
    mark_opacity: f32,
    merge_feedback: f32,
    content_opacity: f32,
}

fn folder_picker(
    theme: &Theme,
    session: &Session,
    scroll: &ScrollHandle,
    PickerCard {
        choices,
        prompt,
        target,
        mark_opacity,
        merge_feedback,
        content_opacity,
    }: PickerCard<'_>,
    live: bool,
    window: &Window,
    cx: &mut Context<Inbox>,
) -> gpui::Div {
    const MARGIN: f32 = 12.0;
    const PAD: f32 = 14.0;
    const GAP: f32 = 8.0;
    const CARET: f32 = 2.0;
    const CARET_GAP: f32 = 2.0;
    let query_gap = if session.folder_intent == FolderIntent::Label {
        8.0
    } else {
        0.0
    };
    let labeling = matches!(
        session.folder_intent,
        FolderIntent::Label | FolderIntent::LabelList
    );
    let merging = session.folder_intent == FolderIntent::Merge;
    let accounts = session.folder_intent == FolderIntent::Account;
    let copying_address = session.folder_intent == FolderIntent::CopyAddress;
    let selected = session.folder_index;
    let match_query = session.folder_query.trim().to_ascii_lowercase();
    let inset = if labeling || merging || accounts || copying_address {
        2.0 * MARGIN
    } else {
        0.0
    };
    let width = PICKER_PX.min((f32::from(window.viewport_size().width) - inset).max(0.0));
    let row_pad = if merging { 12.0 } else { PICKER_ROW_PAD };
    let label_room = (width - 2.0 - 2.0 * (PICKER_ROW_MARGIN + row_pad)).max(0.0);
    let style = conversation_line_style(window, theme, px(theme.ui_px));
    let measure = |text: &str| line_px_with_style(window, &style, text, FontWeight::NORMAL).ceil();
    let date_width = if merging {
        choices
            .iter()
            .filter_map(|choice| choice.date.as_deref())
            .map(measure)
            .fold(measure("Yesterday"), f32::max)
    } else {
        0.0
    };
    let prompt_dim = theme::ensure_all(theme.dimmed, &[theme.surface], 4.8);
    let query = present::display_safe(&session.folder_query);
    let target = target.and_then(|target| {
        let measure = |text| line_px_with_style(window, &style, text, FontWeight::NORMAL).ceil();
        let query_width = measure(&query) + CARET + if query.is_empty() { 0.0 } else { CARET_GAP };
        let room = width
            - 2.0 * (PAD + 1.0)
            - 3.0 * GAP
            - query_gap
            - measure(prompt)
            - measure("·")
            - query_width;
        let target = present::display_safe(target);
        clip_shaped(
            window,
            &style,
            &target,
            room.floor(),
            FontWeight::NORMAL,
            None,
        )
        .filter(|line| f32::from(line.width).ceil() <= room)
        .map(|line| line.text)
    });
    div()
        .w(px(width))
        .max_w_full()
        .when(labeling || merging || accounts || copying_address, |card| {
            card.mx(px(MARGIN))
        })
        .min_w_0()
        .max_h(px(PICKER_MAX_PX))
        .bg(rgb(theme.surface))
        .border_1()
        .border_color(rgb(theme.border))
        .rounded_md()
        .shadow_lg()
        .flex()
        .flex_col()
        .overflow_hidden()
        .on_mouse_down(
            MouseButton::Left,
            // A card fading out after it closed lets clicks through.
            cx.listener(|inbox, _, _, cx| {
                if inbox.session.visible_overlay() == Overlay::Folders {
                    cx.stop_propagation();
                }
            }),
        )
        .child(
            div()
                .flex_none()
                .h(px(present::CARD_QUERY_PX))
                .opacity(content_opacity)
                .px(px(PAD))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(GAP))
                .border_b(px(1.))
                .border_color(rgb(theme.border))
                .child(
                    div()
                        .flex_none()
                        .text_color(rgb(if session.folder_intent == FolderIntent::Move {
                            theme.accent
                        } else {
                            prompt_dim
                        }))
                        .child(prompt.to_owned()),
                )
                .when_some(target, |prompt, target| {
                    prompt
                        .child(div().flex_none().text_color(rgb(theme.dimmed)).child("·"))
                        .child(
                            div()
                                .flex_none()
                                .whitespace_nowrap()
                                .text_color(rgb(theme.dimmed))
                                .child(target),
                        )
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .ml(px(query_gap))
                        .gap(px(CARET_GAP))
                        .min_w_0()
                        .when(!query.is_empty(), |field| {
                            field.child(div().min_w_0().truncate().child(query))
                        })
                        .child(
                            div()
                                .flex_none()
                                .w(px(CARET))
                                .h(px(16.))
                                .bg(rgb(theme.accent)),
                        ),
                ),
        )
        .child(
            div()
                .id("folder-rows")
                .opacity(content_opacity)
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .track_scroll(scroll)
                .my(px(present::CARD_ROW_INSET_PX))
                .children(
                    ((labeling || merging || accounts || copying_address || session.all_inboxes)
                        && choices.is_empty())
                    .then(|| {
                        div()
                            .h(px(PICKER_ROW_PX))
                            .flex_none()
                            .flex()
                            .items_center()
                            .px(px(14.))
                            .text_color(rgb(theme.dimmed))
                            .child(if merging {
                                if !session.merge_loading {
                                    "No matching conversations"
                                } else if merge_feedback > 0. {
                                    "Searching…"
                                } else {
                                    ""
                                }
                            } else if accounts {
                                "No matching accounts"
                            } else if copying_address {
                                "No one matches"
                            } else if session.all_inboxes
                                && session.folder_intent == FolderIntent::Move
                            {
                                "No matching folders"
                            } else if session.folder_query.is_empty() {
                                "No labels yet"
                            } else {
                                "No matching labels"
                            })
                    }),
                )
                .children(choices.iter().enumerate().map(|(index, choice)| {
                    let selected = !choice.unavailable && index == selected;
                    let detail = choice
                        .detail
                        .as_deref()
                        .filter(|&detail| !copying_address || detail != choice.title)
                        .map(present::display_safe);
                    let note_room = detail
                        .as_deref()
                        .filter(|_| choice.unavailable || copying_address)
                        .map(|text| measure(text).min(label_room * 0.58));
                    let label = present::display_safe(&choice.title);
                    let room = label_room
                        - if session.folder_intent == FolderIntent::Label || accounts {
                            16.0 + 8.0
                        } else {
                            0.0
                        };
                    let room = if merging {
                        (room - date_width - 2.0 * GAP - measure("…")).max(0.0)
                    } else if let Some(note_room) = note_room {
                        (room - note_room - GAP).max(0.0)
                    } else {
                        room
                    };
                    let clip = |text: &str| {
                        clip_shaped(window, &style, text, room, FontWeight::NORMAL, None)
                            .filter(|line| f32::from(line.width).ceil() <= room)
                    };
                    let label = if labeling || merging || accounts || copying_address {
                        clip(&label)
                    } else {
                        fit_folder_path(&label, FolderFit::Picker(&match_query), clip, |line| {
                            &line.text
                        })
                    };
                    let detail = detail.and_then(|name| {
                        if !merging {
                            return Some(name);
                        }
                        let used = label
                            .as_ref()
                            .map_or(0.0, |line| f32::from(line.width).ceil());
                        let room = (label_room - date_width - 2.0 * GAP - used).max(0.0);
                        clip_shaped(window, &style, &name, room, FontWeight::NORMAL, None)
                            .filter(|line| f32::from(line.width).ceil() <= room)
                            .map(|line| line.text.to_string())
                    });
                    let detail_color = if selected {
                        theme.on_selection_dim
                    } else {
                        theme.dimmed
                    };
                    let detail_color = if accounts || choice.unavailable {
                        theme::account_detail_color(
                            detail_color,
                            if selected {
                                theme.selection
                            } else {
                                theme.surface
                            },
                        )
                    } else {
                        detail_color
                    };
                    let row = div()
                        .id(gpui::ElementId::named_usize("folder", index))
                        .h(px(PICKER_ROW_PX))
                        .mx(px(PICKER_ROW_MARGIN))
                        .px(px(row_pad))
                        .flex()
                        .items_center()
                        .rounded_md()
                        .when(merging && merge_feedback > 0., |row| {
                            row.opacity(motion::lerp(1., 0.6, merge_feedback))
                        })
                        .bg(rgb(if selected {
                            theme.selection
                        } else {
                            theme.surface
                        }))
                        .text_color(rgb(if selected {
                            theme.on_selection
                        } else if choice.unavailable {
                            theme.dimmed
                        } else {
                            theme.foreground
                        }))
                        .when(live && !choice.unavailable, |row| {
                            row.on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |inbox, _, window, cx| {
                                    // A picker fading out takes no clicks.
                                    if inbox.session.visible_overlay() != Overlay::Folders
                                        || (merging && inbox.session.merge_loading)
                                    {
                                        return;
                                    }
                                    cx.stop_propagation();
                                    window.focus(&inbox.focus);
                                    inbox.session.clear_toast();
                                    inbox.session.folder_index = index;
                                    let before = inbox.before_step();
                                    let step = inbox.session.confirm_folder();
                                    inbox.apply_step(step, before, cx);
                                }),
                            )
                        })
                        .gap(px(if merging { 0.0 } else { GAP }))
                        .overflow_hidden()
                        .when(
                            session.folder_intent == FolderIntent::Label || accounts,
                            |row| {
                                row.child(
                                    div()
                                        .w(px(16.))
                                        .flex_none()
                                        .opacity(if accounts || choice.mark == Some("+") {
                                            1.0
                                        } else {
                                            mark_opacity
                                        })
                                        .text_color(rgb(if selected {
                                            theme.on_selection
                                        } else {
                                            theme.accent
                                        }))
                                        .children(choice.mark),
                                )
                            },
                        )
                        .children(label.map(|line| {
                            let matched = (!choice.unavailable)
                                .then(|| folder_match(&line.text, &match_query))
                                .flatten();
                            let (label_dim, match_color) = if selected {
                                theme.selected_picker_match
                            } else {
                                theme.picker_match
                            };
                            let highlight = HighlightStyle {
                                color: Some(rgb(match_color).into()),
                                ..HighlightStyle::default()
                            };
                            div()
                                .flex_none()
                                .when(merging, |title| {
                                    title.w(px(f32::from(line.width).ceil())).mr(px(GAP))
                                })
                                .whitespace_nowrap()
                                .font_weight(FontWeight::NORMAL)
                                .when(matched.is_some(), |label| label.text_color(rgb(label_dim)))
                                .child(
                                    StyledText::new(line.text)
                                        .with_highlights(matched.map(|range| (range, highlight))),
                                )
                        }))
                        .children(detail.map(|name| {
                            div()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .when(merging, |sender| sender.flex_none().mr(px(GAP)))
                                .when_some(note_room, |note, width| note.ml_auto().max_w(px(width)))
                                .text_color(rgb(detail_color))
                                .child(name)
                        }))
                        .children(choice.date.as_ref().map(|date| {
                            div()
                                .ml_auto()
                                .w(px(date_width))
                                .flex_none()
                                .flex()
                                .justify_end()
                                .whitespace_nowrap()
                                .text_color(rgb(detail_color))
                                .child(div().flex_none().child(date.clone()))
                        }));
                    let divider = choice.divider;
                    div()
                        .flex_none()
                        .when(divider, |group| {
                            group.child(
                                div()
                                    .mx(px(14.))
                                    .h(px(PICKER_GROUP_GAP + 1.))
                                    .flex()
                                    .items_center()
                                    .child(div().w_full().h(px(1.)).bg(rgb(theme.border))),
                            )
                        })
                        .child(row)
                })),
        )
}

/// Land on the first restored row in the current folder's order. Use the
/// store's current keys so undo can land outside the loaded window too.
fn restored_folder_key(
    store: &fell_core::Store,
    account: &fell_core::AccountId,
    folder: &str,
    threads: &[ThreadId],
) -> Option<ListKey> {
    threads
        .iter()
        .filter_map(|id| store.folder_key_of(account, folder, id).ok().flatten())
        .min()
}

fn undo_notice(kind: fell_core::ActionKind, from_notification: bool) -> &'static str {
    match kind {
        fell_core::ActionKind::SplitThread => "Split undone",
        fell_core::ActionKind::MergeThreads => "Merge undone",
        fell_core::ActionKind::Read => "Marked unread",
        fell_core::ActionKind::Unread => "Marked read",
        fell_core::ActionKind::Archive if from_notification => "Moved back to Inbox",
        fell_core::ActionKind::Archive => "Moved back",
        _ => "Undone",
    }
}

/// How a triage action takes threads out of the current folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Removal {
    /// To Archive.
    Archive,
    /// To Trash.
    Delete,
    /// To Spam, or from Spam to the inbox.
    Spam,
    /// Out of Trash for good.
    Purge { server_expunge: bool },
}

impl Removal {
    fn in_folder(
        self,
        store: &fell_core::Store,
        account: &AccountId,
        threads: Vec<ThreadId>,
        folder: String,
    ) -> fell_core::Result<usize> {
        if let Self::Purge { server_expunge } = self {
            return store
                .purge_confirmed_threads(account, &threads, &folder, server_expunge)
                .map(|(_, count)| count);
        }
        let scopes: Vec<_> = threads.into_iter().map(|id| (id, folder.clone())).collect();
        match self {
            Self::Archive => store.archive_scoped_threads(account, &scopes),
            Self::Delete => store.delete_scoped_threads(account, &scopes),
            Self::Spam => store.spam_scoped_threads(account, &scopes),
            Self::Purge { .. } => unreachable!(),
        }
        .map(|(_, count)| count)
    }
}

/// "Moved to Trash · u", or "Moved 3 to Trash · u" for a selection.
fn moved_notice(count: usize, to: &str) -> String {
    match count {
        1 => format!("Moved to {to} · u"),
        n => format!("Moved {n} to {to} · u"),
    }
}

fn archived_notice(count: usize, selected: usize) -> String {
    if count == 1 && selected == 1 {
        "Archived · u".into()
    } else {
        format!("Archived {count} · u")
    }
}

fn archive_failure(err: &fell_core::Error) -> String {
    match err {
        fell_core::Error::Action(message) if message.contains("into Archive") => {
            "Already in Archive".into()
        }
        fell_core::Error::Action(message) if message.starts_with("no messages") => {
            "Nothing here to archive".into()
        }
        fell_core::Error::Action(message) if message.contains("no such thread") => {
            "No conversation".into()
        }
        other => other.to_string(),
    }
}

pub(crate) fn key_from(stroke: &Keystroke) -> Option<KeyId> {
    let bare = stroke.key.to_ascii_lowercase();
    if stroke.modifiers.control && stroke.modifiers.shift && bare == "p" {
        return Some(KeyId::CtrlShiftP);
    }
    if stroke.modifiers.control
        && !stroke.modifiers.alt
        && !stroke.modifiers.platform
        && let Some(ch) = ctrl_letter(&stroke.key)
    {
        return Some(KeyId::Ctrl(ch));
    }
    // Alt with a letter key is a chord, on any layout: AltGr arrives as a
    // level shift, not Alt, so Alt never types a character here.
    if stroke.modifiers.alt
        && !stroke.modifiers.control
        && !stroke.modifiers.platform
        && !stroke.modifiers.shift
        && let Some(ch) = physical_letter(&stroke.key)
    {
        return Some(KeyId::Alt(ch.to_ascii_lowercase()));
    }
    if stroke.modifiers.control || stroke.modifiers.alt || stroke.modifiers.platform {
        return None;
    }
    if let Some(ch) = physical_letter(&stroke.key) {
        return Some(KeyId::Char(if stroke.modifiers.shift {
            ch.to_ascii_uppercase()
        } else {
            ch.to_ascii_lowercase()
        }));
    }
    let typed = stroke
        .key_char
        .clone()
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| stroke.key.clone());
    match typed.as_str() {
        "escape" | "esc" => Some(KeyId::Escape),
        "backspace" => Some(KeyId::Backspace),
        "enter" | "return" => Some(KeyId::Enter),
        "space" | " " => Some(KeyId::Space),
        "up" => Some(KeyId::Up),
        "down" => Some(KeyId::Down),
        "left" => Some(KeyId::Left),
        "right" => Some(KeyId::Right),
        "tab" => Some(KeyId::Tab),
        "home" => Some(KeyId::Home),
        "end" => Some(KeyId::End),
        "delete" => Some(KeyId::Delete),
        other => {
            let mut chars = other.chars();
            let ch = chars.next()?;
            if chars.next().is_some() {
                return named_key(&stroke.key, stroke.modifiers.shift);
            }
            if stroke.modifiers.shift {
                Some(KeyId::Char(match ch {
                    '/' => '?',
                    ';' => ':',
                    '3' => '#',
                    '1' => '!',
                    other => other.to_ascii_uppercase(),
                }))
            } else {
                Some(KeyId::Char(ch))
            }
        }
    }
}

fn should_follow_visible(overlay: &Overlay, chord_empty: bool, pane: Pane, key: KeyId) -> bool {
    if *overlay != Overlay::None || !chord_empty {
        return false;
    }
    match key {
        KeyId::Char('j' | 'k' | 'q') => true,
        // Expand, reply, reply all, and forward act on the message on screen.
        KeyId::Enter | KeyId::Char('o' | 'r' | 'R' | 'f' | 'a' | 'w' | 'i' | 'I') => {
            pane == Pane::Conversation
        }
        _ => false,
    }
}

fn ctrl_letter(key: &str) -> Option<char> {
    let mut chars = key.chars();
    let ch = chars.next()?.to_ascii_lowercase();
    if chars.next().is_some() || !ch.is_ascii_alphabetic() {
        return None;
    }
    Some(ch)
}

fn physical_letter(key: &str) -> Option<char> {
    let mut chars = key.chars();
    let ch = chars.next()?;
    if chars.next().is_some() || !ch.is_ascii_alphabetic() {
        return None;
    }
    Some(ch)
}

fn named_key(key: &str, shift: bool) -> Option<KeyId> {
    match key {
        "escape" => Some(KeyId::Escape),
        "backspace" => Some(KeyId::Backspace),
        "enter" | "return" => Some(KeyId::Enter),
        "space" => Some(KeyId::Space),
        "up" => Some(KeyId::Up),
        "down" => Some(KeyId::Down),
        "g" if shift => Some(KeyId::Char('G')),
        "v" if shift => Some(KeyId::Char('V')),
        "slash" if shift => Some(KeyId::Char('?')),
        "slash" => Some(KeyId::Char('/')),
        "semicolon" if shift => Some(KeyId::Char(':')),
        "colon" => Some(KeyId::Char(':')),
        "comma" if !shift => Some(KeyId::Char(',')),
        other if other.chars().count() == 1 => {
            let ch = other.chars().next().unwrap();
            Some(KeyId::Char(if shift {
                ch.to_ascii_uppercase()
            } else {
                ch
            }))
        }
        _ => None,
    }
}

fn window_size() -> (f32, f32) {
    if let Ok(raw) = std::env::var("FELL_WINDOW")
        && let Some((width, height)) = raw.split_once('x')
        && let (Ok(width), Ok(height)) = (width.parse::<f32>(), height.parse::<f32>())
    {
        return (width, height);
    }
    (1180.0, 760.0)
}

trait FontOpt: Styled {
    fn font_family_opt(self, family: Option<String>) -> Self;
}

impl<T: Styled> FontOpt for T {
    fn font_family_opt(self, family: Option<String>) -> Self {
        if let Some(family) = family {
            self.font_family(family)
        } else {
            self
        }
    }
}

#[cfg(test)]
mod tests {
    thread_local! {
        pub(super) static INBOX_LABEL_X: std::cell::RefCell<Vec<(gpui::Pixels, gpui::SharedString)>> = const {
            std::cell::RefCell::new(Vec::new())
        };
        pub(super) static STATUS_DETAILS_COUNT: std::cell::Cell<usize> = const {
            std::cell::Cell::new(0)
        };
        pub(super) static READER_OPENING_CARDS: std::cell::Cell<usize> = const {
            std::cell::Cell::new(0)
        };
        pub(super) static READER_TITLES: std::cell::RefCell<Vec<String>> = const {
            std::cell::RefCell::new(Vec::new())
        };
        pub(super) static STATUS_NOTICE_TEXT: std::cell::RefCell<Option<String>> = const {
            std::cell::RefCell::new(None)
        };
        pub(super) static STATUS_TEXT_OPACITIES: std::cell::Cell<(f32, f32)> = const {
            std::cell::Cell::new((0.0, 0.0))
        };
    }
    use super::{
        FIRST_PREVIEW_WAIT, FirstPreview, FolderFit, LIST_BORDER_PX, MESSAGE_HEADER_GAP_PX,
        MESSAGE_PAD_PX, ReaderColumns, account_header, collapsed_sender_budget, ctrl_letter,
        expanded_header_flow, expanded_header_widths, fit_folder_path, key_from,
        message_content_width, picker_card_height, should_follow_visible, unread_bar_dx,
        useful_header_email, write_back_notice,
    };
    use crate::keymap::KeyId;
    use crate::model::{Overlay, SyncKind};
    use crate::motion;
    use crate::present::Pane;
    use gpui::{IntoElement, Keystroke, Modifiers, div};
    use std::time::{Duration, Instant};
    use unicode_segmentation::UnicodeSegmentation;

    #[test]
    fn fitted_lines_follow_the_width_text_font_and_color() {
        use super::{FITTED, FitLimit, LineQuery, LineStyle, clip_shaped};
        use gpui::{Context, FontWeight, Render, TestAppContext, TextStyle, Window, px};

        struct Empty;
        impl Render for Empty {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
            }
        }

        let mut app = TestAppContext::single();
        app.add_window(|window, _| {
            FITTED.with_borrow_mut(|cache| cache.clear());
            let style = TextStyle {
                font_size: px(10.).into(),
                ..TextStyle::default()
            };
            let large = TextStyle {
                font_size: px(18.).into(),
                ..style.clone()
            };
            let fit = |style, text, width, weight, color| {
                clip_shaped(window, style, text, width, weight, Some(color)).unwrap()
            };
            let text = "a longer subject";
            let normal = FontWeight::NORMAL;
            let wide = fit(&style, text, 110., normal, 0xffffff);
            let narrow = fit(&style, text, 54., normal, 0xffffff);
            assert_eq!(wide.text, text);
            assert!(narrow.text.ends_with('…'));
            assert!(narrow.width <= px(54.));
            assert_eq!(fit(&style, text, 110., normal, 0xffffff).text, text);
            assert!(
                fit(&large, text, 110., normal, 0xffffff)
                    .text
                    .ends_with('…')
            );
            assert_eq!(fit(&style, "edited", 110., normal, 0xffffff).text, "edited");
            fit(&style, text, 110., normal, 0xaaaaaa);
            fit(&style, text, 110., FontWeight::BOLD, 0xffffff);
            // The test shaper measures both weights alike. Verify both
            // variants, and both colors, still get their own fitted line.
            FITTED.with_borrow_mut(|cache| {
                assert_eq!(
                    cache
                        .recent
                        .values()
                        .filter(|cached| cached.text == text)
                        .count(),
                    5
                );
                let style = LineStyle::new(window, &style, normal, Some(0xffffff));
                let query = LineQuery::new(
                    text,
                    &style,
                    style.fingerprint(),
                    Some(FitLimit {
                        width: 110_f32.to_bits(),
                        has_suffix: false,
                    }),
                );
                assert!(cache.get(query).is_some());
                assert!(
                    cache
                        .get(LineQuery {
                            text: "unrelated",
                            ..query
                        })
                        .is_none()
                );
            });
            Empty
        });
    }

    #[test]
    fn later_batch_arrivals_paint_below_crossing_survivors() {
        use super::{ListChange, ListShift, ROW_PX, batch_slider_slot};

        // Mark old slots 0, 2, 4 and 6. Old slot 5 crosses several
        // later arrivals, one of which also owns the final paint slot.
        let start = Instant::now();
        let rows = [("a", 1), ("b", 3), ("c", 5), ("d", 7), ("e", 8), ("f", 9)];
        let mut shift = ListShift::start(
            &motion::Motion::new(true),
            rows.map(|(id, old)| (id.to_owned(), old as f32 * ROW_PX))
                .to_vec(),
            [0, 2, 4, 6].map(|old| (old, old as f32 * ROW_PX)).to_vec(),
            vec![],
            640.0,
            ListChange::BatchLeave { row_height: ROW_PX },
            start,
        )
        .unwrap();
        shift.begin_frame(start);
        let last_visible = rows.len() - 1;
        let mut crossed_later_arrival = false;
        for ms in 0..=120 {
            let now = start + Duration::from_millis(ms);
            let frames: [_; 6] = std::array::from_fn(|index| {
                let top = index as f32 * ROW_PX;
                let mut row = shift.row(rows[index].0, top, ROW_PX, None, now);
                row.dy = motion::snap(row.dy, 1.0);
                (top, row, batch_slider_slot(last_visible, true, row))
            });
            for (index, &(top, slider, host)) in frames.iter().enumerate() {
                if slider.dy == 0.0 {
                    continue;
                }
                for (slot, &(arrival_top, arrival, arrival_host)) in frames.iter().enumerate() {
                    let overlaps = (top + slider.dy - arrival_top).abs() < ROW_PX;
                    if slot > index && arrival.opacity < 1.0 && overlaps {
                        crossed_later_arrival = true;
                        assert_eq!(arrival_host, None);
                        assert_eq!(host, Some(last_visible), "at {ms} ms");
                    }
                }
            }
        }
        assert!(crossed_later_arrival);
    }

    #[test]
    fn batch_arrival_ink_waits_until_the_last_slider_clears_the_slot() {
        use super::{BatchSlider, ListChange, ListShift, ROW_PX};

        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut shift = ListShift::<u8>::start(
            &motion::Motion::new(true),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            640.0,
            ListChange::BatchLeave { row_height: ROW_PX },
            start,
        )
        .unwrap();
        shift.begin_frame(start);
        let slot = 2.0 * ROW_PX;
        let mut draw = |time, slides: &[BatchSlider]| {
            let covered = slides.iter().any(|slide| slide.crosses(slot));
            shift.batch_row("arrival", slot, covered, at(time)).opacity
        };
        let grazing = BatchSlider {
            slot: ROW_PX,
            start: ROW_PX + 1.0,
            painted: ROW_PX + 1.0,
            rows: crate::view::TEST_ROWS,
        };
        let approaching = BatchSlider {
            slot: 3.0 * ROW_PX,
            start: 0.0,
            painted: 0.0,
            rows: crate::view::TEST_ROWS,
        };
        assert!(
            !grazing.has_covered(slot),
            "a pixel in the padding leaves the exit visible"
        );
        assert!(!grazing.crosses(slot));
        assert!(!approaching.has_covered(slot));
        assert_eq!(draw(16, &[approaching]), 0.0, "a second slider will cross");
        let last = BatchSlider {
            slot: 3.0 * ROW_PX,
            start: 0.0,
            painted: 3.0 * ROW_PX - super::ROW_INK_INSET - 1.0,
            rows: crate::view::TEST_ROWS,
        };
        assert!(last.has_covered(slot));
        assert!(
            last.crosses(slot),
            "the slider fill still covers the first line"
        );
        assert_eq!(draw(83, std::slice::from_ref(&last)), 0.0);
        let padding = BatchSlider {
            painted: 3.0 * ROW_PX - super::ROW_INK_INSET,
            ..last
        };
        assert!(padding.has_covered(slot));
        assert!(!padding.crosses(slot));
        assert_eq!(draw(84, &[padding]), motion::ARRIVE_FROM);
        assert!(shift.running(at(163)));
        assert!(shift.batch_row("arrival", slot, false, at(124)).opacity > motion::ARRIVE_FROM);
        assert_eq!(
            shift.batch_row("arrival", slot, false, at(164)).opacity,
            1.0
        );
        assert!(!shift.running(at(164)));
    }

    #[test]
    fn batch_ghost_ink_stays_hidden_after_a_slider_passes() {
        use super::{BatchLayers, ListChange, ListShift, ROW_PX, ThreadGhost, overlaps_row_text};

        let start = Instant::now();
        let h = ROW_PX;
        let offset = -6.0 * h;
        let viewport = 12.0 * h;
        let threads: Vec<_> = (0..19).map(|index| row(&format!("live {index}"))).collect();
        let ghost = |id| ThreadGhost {
            row: row(id),
            selected: false,
        };
        let mut shift = ListShift::start(
            &motion::Motion::new(true),
            vec![(threads[8].id.clone(), 18.0 * h + offset)],
            vec![(ghost("passed"), 17.0 * h), (ghost("ahead"), 9.0 * h)],
            vec![],
            viewport,
            ListChange::BatchLeave { row_height: h },
            start,
        )
        .unwrap()
        .with_slide_offsets(h, Some(viewport), [10.0 * h].into_iter());
        shift.begin_frame(start);
        for ms in 0..40 {
            let now = start + Duration::from_millis(ms);
            let layers = BatchLayers::for_frame(
                &threads,
                6..18,
                &shift,
                (offset, viewport),
                now,
                (1., crate::view::TEST_ROWS),
            );
            let ink = |id| layers.ink.iter().any(|(ghost, _, _)| ghost.row.id == id);
            assert!(ink("ahead"), "slider has yet to reach this slot at {ms} ms");
            let slider = &layers.slides[0];
            if ms == 0 {
                assert!(ink("passed"));
            } else if ms >= 32 {
                assert!(shift.ghosts()[0].ink_opacity(now) > 0.0);
                assert!(!ink("passed"), "covered ink returned at {ms} ms");
            }
            if ms == 38 {
                assert!(!overlaps_row_text(
                    slider.painted,
                    slider.painted,
                    17.0 * h,
                    crate::view::TEST_ROWS
                ));
            }
        }
    }

    #[test]
    fn departure_ink_fades_through_padding_overlap_and_yields_as_one_layer() {
        use super::{BatchLayers, ListChange, ListShift, ROW_INK_PX, ROW_PX, ThreadGhost};

        let start = Instant::now();
        let h = ROW_PX;
        let threads = [row("slider")];
        let before = h + ROW_INK_PX + 4.0;
        for change in [ListChange::Shift, ListChange::BatchLeave { row_height: h }] {
            let mut shift = ListShift::start(
                &motion::Motion::new(true),
                vec![("slider".into(), before), ("leaving".into(), h)],
                vec![(
                    ThreadGhost {
                        row: row("leaving"),
                        selected: true,
                    },
                    h,
                )],
                vec![],
                320.0,
                change,
                start,
            )
            .unwrap();
            shift.begin_frame(start);
            let mut layers = BatchLayers::for_frame(
                &threads,
                0..1,
                &shift,
                (0.0, 320.0),
                start,
                (1.0, crate::view::TEST_ROWS),
            );
            assert_eq!(layers.departure_bands().next(), Some((h, 1.0)));
            layers.cover_ink(h);
            assert!(layers.ink.is_empty());
            assert!(layers.departure_bands().next().is_none());
            let mut last = 1.0;
            for ms in 0..40 {
                let now = start + Duration::from_millis(ms);
                let layers = BatchLayers::for_frame(
                    &threads,
                    0..1,
                    &shift,
                    (0.0, 320.0),
                    now,
                    (1.0, crate::view::TEST_ROWS),
                );
                let painted = motion::snap(shift.offset_of("slider", 0.0, now), 1.0);
                let opacity = layers.ink.first().map_or(0.0, |(_, _, alpha)| *alpha);
                assert_eq!(
                    layers
                        .departure_bands()
                        .next()
                        .map_or(0.0, |(_, alpha)| alpha),
                    opacity,
                    "the old selection follows its text at {ms} ms"
                );
                if painted >= h + ROW_INK_PX {
                    assert_eq!(opacity, shift.ghosts()[0].ink_opacity(now), "{ms} ms");
                } else {
                    assert_eq!(opacity, 0.0, "both lines yield at {ms} ms");
                }
                assert!(opacity <= last, "the ghost never reappears");
                last = opacity;
            }
        }
    }

    #[test]
    fn an_interrupted_arrival_uses_the_open_ink_space_before_the_sweep_ends() {
        use super::{BatchLayers, BatchSlider, ListChange, ListShift, ROW_INK_PX, ROW_PX};

        let first = Instant::now();
        let h = ROW_PX;
        let mut shift = ListShift::<()>::start(
            &motion::Motion::new(true),
            vec![("neighbor".into(), h + ROW_INK_PX - 1.0)],
            vec![],
            vec![],
            680.0,
            ListChange::BatchLeave { row_height: h },
            first,
        )
        .unwrap()
        .with_waiting_arrivals(["arrival".into()].into());
        shift.begin_frame(first);
        let mut fade_started = None;
        let mut previous_opacity = 0.0;
        for ms in 0..=120 {
            let at = first + Duration::from_millis(ms);
            let (start, dy) = shift.slide_offsets("neighbor", 2.0 * h, at);
            let mut layers = BatchLayers {
                slides: vec![BatchSlider {
                    slot: 2.0 * h,
                    start: 2.0 * h + start,
                    painted: 2.0 * h + dy,
                    rows: crate::view::TEST_ROWS,
                }],
                ink: vec![],
                rows: crate::view::TEST_ROWS,
            };
            let row = layers.row(&mut shift, "arrival", (h, h), at);
            assert!(row.opacity >= previous_opacity);
            previous_opacity = row.opacity;
            if layers.slides[0].remaining_distance(h) <= ROW_INK_PX {
                assert_eq!(row.opacity, 0.0);
            } else {
                let started = *fade_started.get_or_insert(ms);
                assert_eq!(row.reveal, None);
                assert!(row.opacity > 0.0);
                if started == ms {
                    assert!(layers.slides[0].crosses(h));
                    assert!(row.opacity < 0.05, "contrast builds with the gap");
                }
                if ms == 120 {
                    assert_eq!(row.opacity, 1.0);
                }
            }
        }
        assert!(fade_started.is_some_and(|ms| ms < 10));
    }

    #[test]
    fn batch_ink_hands_off_on_the_first_frame_at_half_opacity() {
        use super::{BatchLayers, ListChange, ListShift, ROW_PX};

        let start = Instant::now();
        let mut shift = ListShift::start(
            &motion::Motion::new(true),
            vec![],
            (0..10)
                .map(|index| (index, index as f32 * ROW_PX))
                .collect(),
            vec![],
            800.0,
            ListChange::BatchLeave { row_height: ROW_PX },
            start,
        )
        .unwrap();
        shift.begin_frame(start);
        for ms in 0..=40 {
            let now = start + Duration::from_millis(ms);
            let mut layers = BatchLayers {
                slides: vec![],
                ink: shift
                    .ghosts()
                    .iter()
                    .map(|ghost| (ghost.row, ghost.top, ghost.ink_opacity(now)))
                    .collect(),
                rows: crate::view::TEST_ROWS,
            };
            for index in 0..10 {
                let slot = index as f32 * ROW_PX;
                let incoming = layers.row(&mut shift, &index.to_string(), (slot, slot), now);
                let outgoing = layers.ink.iter().find(|&&(row, _, _)| row == index);
                if ms <= 11 {
                    assert_eq!(incoming.opacity, 0.0);
                    assert!(outgoing.is_some_and(|&(_, _, opacity)| opacity > 0.5));
                } else {
                    assert!(outgoing.is_none(), "one text layer at {ms} ms");
                    assert!(
                        incoming.opacity >= motion::ARRIVE_FROM,
                        "no empty frame at {ms} ms"
                    );
                    if ms == 12 {
                        assert_eq!(incoming.opacity, motion::ARRIVE_FROM);
                    }
                }
            }
        }
    }

    #[test]
    fn an_interrupted_shift_keeps_overlapping_survivors_as_arrivals() {
        use super::{BatchLayers, BatchSlider, ListChange, ListShift, ROW_PX, keep_ordered_starts};

        let start = Instant::now();
        let motion = motion::Motion::new(true);
        let batch = ListChange::BatchLeave { row_height: ROW_PX };
        let mut first = ListShift::<()>::start(
            &motion,
            vec![("slider".into(), 0.0)],
            vec![],
            vec![],
            800.0,
            batch,
            start,
        )
        .unwrap();
        let indices = [("arrival", 0), ("slider", 1)].into();
        let unpainted_slider_top = ROW_PX + first.offset_of("slider", ROW_PX, start);
        let mut unpainted = vec![
            ("arrival".into(), 0.0),
            ("slider".into(), unpainted_slider_top),
        ];
        let arrivals = [("arrival", 0.0), ("slider", ROW_PX)]
            .into_iter()
            .filter_map(|(id, top)| Some((id, first.in_place_visibility(id, top)?)))
            .collect();
        let waiting =
            keep_ordered_starts(&mut unpainted, &indices, &arrivals, crate::view::TEST_ROWS);
        assert!(waiting.contains("arrival"));
        assert_eq!(unpainted, [("slider".into(), 0.0)]);

        first.begin_frame(start);
        let interrupt = start + Duration::from_millis(12);
        let slider_top = ROW_PX + first.batch_row("slider", ROW_PX, false, interrupt).dy;
        let hidden = first.batch_row("arrival", 0.0, true, interrupt);
        assert_eq!(hidden.opacity, 0.0);
        assert!(slider_top < ROW_PX - 2.0 * super::ROW_INK_INSET);
        let mut before = vec![("arrival".into(), hidden.dy), ("slider".into(), slider_top)];
        let arrivals = [(
            "arrival",
            first.in_place_visibility("arrival", 0.0).unwrap(),
        )]
        .into();
        let waiting = keep_ordered_starts(&mut before, &indices, &arrivals, crate::view::TEST_ROWS);
        assert_eq!(before, [("slider".into(), slider_top)]);
        let mut overlapping = vec![("arrival".into(), 0.0), ("slider".into(), slider_top)];
        let waiting_visible = keep_ordered_starts(
            &mut overlapping,
            &indices,
            &[("arrival", true)].into(),
            crate::view::TEST_ROWS,
        );
        assert_eq!(waiting_visible, waiting);
        assert_eq!(overlapping, before);
        for change in [ListChange::Shift, batch] {
            let mut second = ListShift::<()>::start(
                &motion,
                before.clone(),
                vec![],
                vec![],
                800.0,
                change,
                interrupt,
            )
            .unwrap()
            .with_waiting_arrivals(waiting.clone());
            second.begin_frame(interrupt);
            assert!(second.batch_arrivals() && second.waits_for_slot("arrival"));
            let mut saw_arrival = false;
            for ms in 0..=120 {
                let now = interrupt + Duration::from_millis(ms);
                let slider = BatchSlider {
                    slot: ROW_PX,
                    start: slider_top,
                    painted: ROW_PX + second.offset_of("slider", ROW_PX, now),
                    rows: crate::view::TEST_ROWS,
                };
                let overlaps = slider.remaining_distance(0.0) <= super::ROW_INK_PX;
                let mut layers = BatchLayers {
                    slides: vec![slider],
                    ink: if ms == 0 {
                        vec![((), slider_top, 0.25)]
                    } else {
                        vec![]
                    },
                    rows: crate::view::TEST_ROWS,
                };
                let arrival = layers.row(&mut second, "arrival", (0.0, 0.0), now);
                let slider = layers.row(&mut second, "slider", (ROW_PX, ROW_PX), now);
                assert_eq!(slider.opacity, 1.0);
                assert!(layers.ink.is_empty());
                if ms == 0 {
                    assert!((ROW_PX + slider.dy - slider_top).abs() < 0.001);
                }
                assert_eq!(arrival.dy, 0.0);
                assert_eq!(arrival.opacity == 0.0, overlaps);
                saw_arrival |= arrival.opacity >= motion::ARRIVE_FROM;
            }
            assert!(saw_arrival);
        }
    }

    #[test]
    fn visible_arrivals_keep_their_painted_start_when_only_padding_overlaps() {
        use super::{ROW_PX, keep_ordered_starts};

        let h = ROW_PX;
        let indices = [("above", 0), ("arrival", 1), ("below", 2)].into();
        for (above, below, visible, kept) in [
            (8.0, 2.0 * h - 8.0, true, true),
            (13.0, 2.0 * h - 8.0, true, false),
            (8.0, 2.0 * h - 13.0, true, false),
            (2.0 * h, 3.0 * h, true, false),
            (-2.0 * h, -h, true, false),
            (8.0, 2.0 * h - 8.0, false, false),
        ] {
            let mut before = vec![
                ("above".into(), above),
                ("arrival".into(), h),
                ("below".into(), below),
            ];
            let waiting = keep_ordered_starts(
                &mut before,
                &indices,
                &[("arrival", visible)].into(),
                crate::view::TEST_ROWS,
            );
            assert_eq!(
                before
                    .iter()
                    .find(|(id, _)| id == "arrival")
                    .map(|(_, top)| *top),
                kept.then_some(h),
                "neighbours at {above} and {below}, arrival visible: {visible}"
            );
            assert_eq!(waiting.contains("arrival"), !kept);
        }
    }

    #[test]
    fn undoing_a_top_four_archive_slides_visible_arrivals_from_their_painted_tops() {
        use super::{BatchLayers, ListChange, ListShift, ROW_PX, keep_ordered_starts};

        let start = Instant::now();
        let motion = motion::Motion::new(true);
        let h = ROW_PX;
        let viewport = 10.0 * h;
        let survivors = ["first survivor", "second survivor"];
        let originals = ["archived 0", "archived 1", "archived 2", "archived 3"];
        let indices: std::collections::HashMap<_, _> =
            originals.into_iter().chain(survivors).zip(0..).collect();
        let removed: Vec<_> = originals
            .into_iter()
            .enumerate()
            .map(|(i, id)| (id, i as f32 * h))
            .collect();
        let mut archive = ListShift::start(
            &motion,
            indices
                .iter()
                .map(|(&id, &i)| (id.into(), i as f32 * h))
                .collect(),
            removed,
            vec![],
            viewport,
            ListChange::BatchLeave { row_height: h },
            start,
        )
        .unwrap();
        archive.begin_frame(start);
        let mut before = Vec::new();
        let mut arrivals = std::collections::HashMap::new();
        let undo_time = start + Duration::from_millis(100);
        for ms in [0, 12, 100] {
            let now = start + Duration::from_millis(ms);
            let mut layers = BatchLayers {
                slides: vec![],
                ink: archive
                    .ghosts()
                    .iter()
                    .map(|ghost| (ghost.row, ghost.top, ghost.ink_opacity(now)))
                    .collect(),
                rows: crate::view::TEST_ROWS,
            };
            for (i, id) in survivors.into_iter().enumerate() {
                let slot = i as f32 * h;
                let row = layers.row(&mut archive, id, (slot, slot), now);
                if now == undo_time {
                    assert_eq!(row.opacity, 1.0);
                    assert_eq!(row.dy, 0.0);
                    before.push((id.into(), slot));
                    arrivals.insert(id, archive.in_place_visibility(id, slot).unwrap());
                }
            }
        }
        assert!(archive.running(undo_time));
        let waiting = keep_ordered_starts(&mut before, &indices, &arrivals, crate::view::TEST_ROWS);
        let offsets: Vec<_> = before
            .iter()
            .map(|(id, top)| *top - indices[id.as_str()] as f32 * h)
            .collect();
        let mut undo = ListShift::<()>::start(
            &motion,
            before,
            vec![],
            vec![],
            viewport,
            ListChange::Shift,
            undo_time,
        )
        .unwrap()
        .with_waiting_arrivals(waiting)
        .with_slide_offsets(h, None, offsets.into_iter());
        undo.begin_frame(undo_time);
        for (i, id) in survivors.into_iter().enumerate() {
            let slot = indices[id] as f32 * h;
            let row = undo.row(id, slot, h, None, undo_time);
            assert_eq!(slot + row.dy, i as f32 * h);
            assert_eq!(row.opacity, 1.0);
            let later = undo.row(id, slot, h, None, undo_time + Duration::from_millis(16));
            assert!(later.dy > row.dy && later.dy < 0.0);
            assert_eq!(later.opacity, 1.0);
        }
    }

    #[test]
    fn interrupted_bottom_reversal_starts_from_the_painted_rows_with_no_gap() {
        use super::{InboxMotion, ListChange, ListShift, ROW_PX};

        let start = Instant::now();
        let motion = motion::Motion::new(true);
        let h = ROW_PX;
        let viewport = 10.0 * h;
        let mut outgoing = ListShift::<()>::start(
            &motion,
            vec![("first".into(), 0.0), ("last".into(), h)],
            vec![],
            vec![],
            viewport,
            ListChange::BatchLeave { row_height: h },
            start,
        )
        .unwrap()
        .with_slide_offsets(h, Some(viewport), [-6.0 * h].into_iter());
        outgoing.begin_frame(start);
        let painted = start + Duration::from_millis(64);
        let top = |id, slot| slot + outgoing.offset_of(id, slot, painted);
        let first_top = top("first", 6.0 * h);
        let last_top = top("last", 7.0 * h);
        let tail_dy = InboxMotion::batch_bottom_arrival_offset(None, last_top + h, 2.0 * h);
        assert!(first_top > 3.0 * h);
        let rows = [
            ("first", 0.0, first_top),
            ("last", h, last_top),
            ("tail", 2.0 * h, 2.0 * h + tail_dy),
            ("end", 3.0 * h, 3.0 * h + tail_dy),
        ];
        let interrupt = painted + Duration::from_millis(10);
        let mut reversal = ListShift::<()>::start(
            &motion,
            rows.map(|(id, _, top)| (id.into(), top)).to_vec(),
            vec![],
            vec![],
            viewport,
            ListChange::Shift,
            interrupt,
        )
        .unwrap()
        .with_sliding_arrivals(
            [
                ("tail".into(), motion::ARRIVE_FROM),
                ("end".into(), motion::ARRIVE_FROM),
            ]
            .into(),
        )
        .with_slide_offsets(h, None, rows.map(|(_, slot, top)| top - slot).into_iter());
        let first_frame = interrupt + motion::MAX_STEP;
        reversal.begin_frame(first_frame);
        for ms in 0..=160 {
            let now = first_frame + Duration::from_millis(ms);
            let mut previous = None;
            for (index, (id, slot, top)) in rows.into_iter().enumerate() {
                let row = reversal.row(id, slot, h, None, now);
                let expected = (top - slot) * (1.0 - motion::ease_out_quad(ms as f32 / 160.0));
                assert!((row.dy - expected).abs() < 0.001, "{id} at {ms} ms");
                let painted_top = slot + row.dy;
                if let Some(previous) = previous {
                    assert!(painted_top - previous <= h + 0.001);
                }
                previous = Some(painted_top);
                assert!(row.opacity >= motion::ARRIVE_FROM);
                if index >= 2 && ms == 0 {
                    assert_eq!(row.opacity, motion::ARRIVE_FROM);
                } else if index < 2 || ms >= 120 {
                    assert_eq!(row.opacity, 1.0);
                }
            }
        }
    }

    #[test]
    fn overflow_row_receives_the_click_above_a_hidden_arrival() {
        use gpui::{
            InteractiveElement, MouseButton, ParentElement, Render, Styled, TestAppContext, point,
            px,
        };
        use std::{cell::RefCell, rc::Rc};

        struct Rows(Rc<RefCell<Vec<&'static str>>>);

        impl Render for Rows {
            fn render(
                &mut self,
                _: &mut gpui::Window,
                _: &mut gpui::Context<Self>,
            ) -> impl IntoElement {
                let arrival = self.0.clone();
                let overflow = self.0.clone();
                div()
                    .relative()
                    .w(px(300.))
                    .h(px(super::ROW_PX))
                    .child(
                        super::slot_layer(0.0, 0.0, crate::view::ROW_PX).on_mouse_down(
                            MouseButton::Left,
                            move |_, _, _| {
                                arrival.borrow_mut().push("arrival");
                            },
                        ),
                    )
                    .child(super::overflow_row_layer(
                        8.0,
                        1.0,
                        crate::view::ROW_PX,
                        div()
                            .size_full()
                            .on_mouse_down(MouseButton::Left, move |_, _, _| {
                                overflow.borrow_mut().push("overflow");
                            })
                            .into_any_element(),
                    ))
            }
        }

        let clicks = Rc::new(RefCell::new(Vec::new()));
        let mut app = TestAppContext::single();
        let (_, cx) = app.add_window_view(|_, _| Rows(clicks.clone()));
        cx.simulate_click(point(px(20.), px(24.)), Modifiers::default());
        assert_eq!(*clicks.borrow(), ["overflow"]);
        cx.simulate_click(point(px(20.), px(4.)), Modifiers::default());
        assert_eq!(*clicks.borrow(), ["overflow", "arrival"]);
    }

    #[test]
    fn revealed_ink_takes_the_click_from_sliding_padding() {
        use gpui::{
            InteractiveElement, MouseButton, ParentElement, Render, Styled, TestAppContext, point,
            px,
        };
        use std::{cell::RefCell, rc::Rc};

        struct Rows(Rc<RefCell<Vec<&'static str>>>);

        impl Render for Rows {
            fn render(
                &mut self,
                _: &mut gpui::Window,
                _: &mut gpui::Context<Self>,
            ) -> impl IntoElement {
                let row = |id| {
                    let clicks = self.0.clone();
                    div()
                        .size_full()
                        .on_mouse_down(MouseButton::Left, move |_, _, _| {
                            clicks.borrow_mut().push(id);
                        })
                        .into_any_element()
                };
                div()
                    .relative()
                    .w(px(300.))
                    .h(px(super::ROW_PX))
                    .child(super::overflow_row_layer(
                        8.0,
                        1.0,
                        crate::view::ROW_PX,
                        row("slider"),
                    ))
                    .child(super::revealed_row_ink(
                        0.0,
                        0.5,
                        crate::view::TEST_ROWS,
                        row("restored"),
                    ))
            }
        }

        let clicks = Rc::new(RefCell::new(Vec::new()));
        let mut app = TestAppContext::single();
        let (_, cx) = app.add_window_view(|_, _| Rows(clicks.clone()));
        cx.simulate_click(point(px(20.), px(24.)), Modifiers::default());
        cx.simulate_click(point(px(20.), px(62.)), Modifiers::default());
        assert_eq!(*clicks.borrow(), ["restored", "slider"]);
    }

    #[test]
    fn clicking_departing_ink_cannot_select_a_hidden_batch_arrival() {
        use gpui::{
            InteractiveElement, MouseButton, ParentElement, Render, Styled, TestAppContext, point,
            px,
        };
        use std::{cell::Cell, rc::Rc};

        struct Rows {
            opacity: f32,
            clicked: Rc<Cell<bool>>,
        }

        impl Render for Rows {
            fn render(
                &mut self,
                _: &mut gpui::Window,
                _: &mut gpui::Context<Self>,
            ) -> impl IntoElement {
                let clicked = self.clicked.clone();
                div()
                    .relative()
                    .w(px(300.))
                    .h(px(super::ROW_PX))
                    .child(super::batch_arrival_layer(
                        &crate::theme::load(),
                        self.opacity,
                        1.0,
                        crate::view::ROW_PX,
                        Some(
                            div()
                                .size_full()
                                .on_mouse_down(MouseButton::Left, move |_, _, _| clicked.set(true))
                                .child("Arriving thread")
                                .into_any_element(),
                        ),
                    ))
                    .children((self.opacity == 0.0).then(|| {
                        super::slot_layer(0.0, 1.0, crate::view::ROW_PX).child("Departing thread")
                    }))
            }
        }

        let mut app = TestAppContext::single();
        for opacity in [0.0, motion::ARRIVE_FROM] {
            let clicked = Rc::new(Cell::new(false));
            let (_, cx) = app.add_window_view(|_, _| Rows {
                opacity,
                clicked: clicked.clone(),
            });
            cx.simulate_click(point(px(20.), px(10.)), Modifiers::default());
            assert_eq!(clicked.get(), opacity > 0.0);
        }
    }

    #[test]
    fn density_changes_keep_the_selected_row_where_it_was_drawn() {
        use crate::density::Density;
        use gpui::VisualTestContext;

        let (mut app, inbox) = pending_inbox();
        let mut view = VisualTestContext::from_window(*inbox, &app);
        inbox
            .update(&mut app, |inbox, _, _| {
                let rows: Vec<_> = (0..80).map(|index| row(&format!("t{index}"))).collect();
                inbox.session.cursor_id = Some("t40".into());
                inbox.session.set_threads(rows);
                inbox.session.loading = false;
            })
            .unwrap();
        view.update(|window, app| window.draw(app).clear());
        inbox
            .update(&mut app, |inbox, _, _| {
                inbox.scroll_list_to_cursor();
                let viewport = inbox.list_viewport().unwrap();
                // Put the selection mid-viewport so neither list edge clamps.
                inbox.set_list_offset(viewport / 2.0 - 40.5 * inbox.rows.height);
            })
            .unwrap();
        view.update(|window, app| window.draw(app).clear());
        let centre = |inbox: &super::Inbox| 40.5 * inbox.rows.height + inbox.list_offset();
        let viewport_offset =
            |inbox: &super::Inbox| inbox.list_viewport().unwrap() / 2.0 - 40.5 * inbox.rows.height;
        let drawn = inbox.update(&mut app, |inbox, _, _| centre(inbox)).unwrap();
        for density in [Density::Compact, Density::Spacious, Density::Comfortable] {
            inbox
                .update(&mut app, |inbox, _, _| {
                    let start = inbox.motion.clock.now();
                    let values = crate::settings::Values {
                        density,
                        ..inbox.settings_view.values()
                    };
                    assert!(inbox.apply_layout(values, motion::Motion::new(true)));
                    let (from, to, _) = inbox.density_shift.unwrap();
                    assert_eq!(to, density.rows());
                    assert_eq!(inbox.rows, from);
                    for ms in [0, 16, 33, 50, 66, 83, 100, 130] {
                        let now = start + Duration::from_millis(ms);
                        inbox.advance_layout_shifts(now, 2.0);
                        assert!(
                            (centre(inbox) - drawn).abs() < 0.01,
                            "{density:?} at {ms} ms"
                        );
                    }
                    assert!(inbox.density_shift.is_none());
                    assert_eq!(inbox.rows, density.rows());
                })
                .unwrap();
            view.update(|window, app| window.draw(app).clear());
        }
        // A list at its top stays there when the selection fits.
        inbox
            .update(&mut app, |inbox, _, _| {
                inbox.session.cursor_id = Some("t3".into());
                inbox.set_list_offset(0.0);
                for density in [Density::Spacious, Density::Compact, Density::Comfortable] {
                    inbox.set_rows(density.rows());
                    assert_eq!(inbox.list_offset(), 0.0);
                }
                inbox.session.cursor_id = Some("t40".into());
                inbox.set_list_offset(viewport_offset(inbox));
            })
            .unwrap();
        // A key during the change lands on the new density at once.
        inbox
            .update(&mut app, |inbox, _, _| {
                let values = crate::settings::Values {
                    density: Density::Compact,
                    ..inbox.settings_view.values()
                };
                assert!(inbox.apply_layout(values, motion::Motion::new(true)));
                inbox.settle_motion();
                assert!(inbox.density_shift.is_none());
                assert_eq!(inbox.rows, Density::Compact.rows());
                assert!((centre(inbox) - drawn).abs() < 0.01);
            })
            .unwrap();
    }

    #[test]
    fn inbox_paints_zero_or_one_row_after_a_batch_leave() {
        use super::{BatchLayers, ROW_PX};
        use gpui::VisualTestContext;

        for remaining in [0, 1] {
            let (mut app, inbox) = pending_inbox();
            let mut view = VisualTestContext::from_window(*inbox, &app);
            inbox
                .update(&mut app, |inbox, _, _| {
                    let mut rows = vec![row("first"), row("second")];
                    if remaining == 1 {
                        rows.push(row("survivor"));
                    }
                    inbox.session.cursor_id = Some(rows[0].id.clone());
                    inbox.session.set_threads(rows);
                    inbox.session.loading = false;
                })
                .unwrap();
            view.update(|window, app| window.draw(app).clear());
            inbox
                .update(&mut app, |inbox, _, cx| {
                    assert!(inbox.list_viewport().unwrap() >= ROW_PX);
                    inbox.remove_list_rows(&["first".into(), "second".into()], cx);
                    assert_eq!(inbox.session.threads.len(), remaining);
                    let shift = inbox.motion.list.as_ref().unwrap();
                    assert!(shift.batch_arrivals());
                    if remaining == 0 {
                        let layers = BatchLayers::for_frame(
                            &inbox.session.threads,
                            0..0,
                            shift,
                            (0.0, 300.0),
                            inbox.frame_now,
                            (1.0, crate::view::TEST_ROWS),
                        );
                        assert!(layers.slides.is_empty());
                    }
                })
                .unwrap();
            view.update(|window, app| window.draw(app).clear());
            if remaining == 1 {
                inbox
                    .update(&mut app, |inbox, _, _| {
                        let shift = inbox.motion.list.as_ref().unwrap();
                        assert_eq!(
                            shift.offset_of("survivor", 0.0, inbox.frame_now),
                            2.0 * ROW_PX
                        );
                        assert_eq!(
                            shift.offset_of("survivor", 0.0, inbox.frame_now + motion::SLIDE),
                            0.0
                        );
                    })
                    .unwrap();
            }
        }
    }

    #[test]
    fn all_inboxes_keeps_the_date_column_through_move_and_undo() {
        use super::{FolderIntent, Overlay, now_unix};
        use gpui::VisualTestContext;

        let (mut app, inbox) = pending_inbox();
        let mut view = VisualTestContext::from_window(*inbox, &app);
        inbox
            .update(&mut app, |inbox, _, _| {
                let mut departing = row("departing");
                departing.account_label = Some("Studio".into());
                departing.date_unix = 86_400; // Includes a year in the rendered date.
                let mut survivor = row("survivor");
                survivor.account_label = Some("Club".into());
                survivor.date_unix = now_unix();
                inbox.session.all_inboxes = true;
                inbox.session.cursor_id = Some(departing.id.clone());
                inbox.session.set_threads(vec![departing, survivor]);
                inbox.session.loading = false;
                inbox.session.overlay = Overlay::Folders;
                inbox.session.folder_intent = FolderIntent::Move;
            })
            .unwrap();
        view.update(|window, app| window.draw(app).clear());
        let date_slot = |inbox: &super::Inbox| {
            inbox
                .painted_list_rows
                .iter()
                .find(|painted| painted.row.id == "survivor")
                .unwrap()
                .look
                .date_slot
                .unwrap()
        };
        let (before, departing) = inbox
            .update(&mut app, |inbox, _, cx| {
                let width = date_slot(inbox);
                let departing = inbox.session.threads[0].clone();
                let now = inbox.motion.clock.now();
                inbox.session.dismiss_overlay();
                inbox.motion.accept_move_picker(now);
                assert!(inbox.motion.move_picker_exit_end().is_some());
                inbox.remove_list_rows(&["departing".into()], cx);
                (width, departing)
            })
            .unwrap();
        view.update(|window, app| window.draw(app).clear());
        inbox
            .update(&mut app, |inbox, _, _| {
                assert_eq!(date_slot(inbox), before);
                inbox.motion.list = None;
            })
            .unwrap();
        view.update(|window, app| window.draw(app).clear());
        inbox
            .update(&mut app, |inbox, _, _| {
                assert_eq!(date_slot(inbox), before);
                let survivor = inbox.session.threads[0].clone();
                inbox.session.set_threads(vec![departing, survivor]);
            })
            .unwrap();
        view.update(|window, app| window.draw(app).clear());
        inbox
            .update(&mut app, |inbox, _, _| assert_eq!(date_slot(inbox), before))
            .unwrap();
    }

    #[test]
    fn an_alternating_batch_archive_keeps_its_long_travel_survivors() {
        use super::{Drawn, ListChange, ROW_PX};

        let (mut app, inbox) = pending_inbox();
        inbox
            .update(&mut app, |inbox, _, _| {
                let rows: Vec<_> = (0..10).map(|i| row(&i.to_string())).collect();
                let leaves = |i| matches!(i, 1 | 3 | 5 | 7);
                let drawn = rows
                    .iter()
                    .enumerate()
                    .map(|(i, row)| Drawn {
                        row: row.clone(),
                        selected: leaves(i),
                        top: i as f32 * ROW_PX,
                        slot: i as f32 * ROW_PX,
                    })
                    .collect();
                inbox.session.set_threads(
                    rows.into_iter()
                        .enumerate()
                        .filter_map(|(i, row)| (!leaves(i)).then_some(row))
                        .collect(),
                );
                inbox.start_list_shift(
                    drawn,
                    ListChange::BatchLeave { row_height: ROW_PX },
                    None,
                    false,
                );
                let shift = inbox.motion.list.as_mut().unwrap();
                let now = inbox.motion.clock.now();
                shift.begin_frame(now);
                let slot = 4.0 * ROW_PX;
                let first = shift.batch_row("8", slot, false, now);
                assert_eq!(first.dy, 4.0 * ROW_PX);
                assert_eq!(first.opacity, 1.0);
                let mid = shift.batch_row("8", slot, false, now + motion::PANE / 2);
                assert!(mid.dy > 0.0 && mid.dy < first.dy);
                assert_eq!(mid.opacity, 1.0);
                assert_eq!(
                    shift.batch_row("8", slot, false, now + motion::PANE).dy,
                    0.0
                );
            })
            .unwrap();
    }

    #[test]
    fn undo_reuses_departures_on_the_first_frame_after_the_picker_hold() {
        use super::{
            Drawn, ListChange, ListRead, ListShift, ROW_PX, ReadIntent, ThreadGhost, row_key,
        };

        let (mut app, inbox) = pending_inbox();
        inbox
            .update(&mut app, |inbox, _, cx| {
                let painted = Instant::now();
                let h = ROW_PX;
                let old = ["first", "second", "survivor"].map(row);
                let departed = old[..2].iter().enumerate().map(|(index, row)| {
                    (
                        ThreadGhost {
                            row: row.clone(),
                            selected: true,
                        },
                        index as f32 * h,
                    )
                });
                let mut outgoing = ListShift::start(
                    &inbox.motion.motion,
                    old.iter()
                        .enumerate()
                        .map(|(i, row)| (row.id.clone(), i as f32 * h))
                        .collect(),
                    departed.collect(),
                    vec![],
                    680.0,
                    ListChange::BatchLeave { row_height: h },
                    painted - motion::QUICK,
                )
                .unwrap()
                .after_overlay(painted, true);
                outgoing.begin_frame(painted);
                let painted_alpha = outgoing.ghosts()[0].ink_opacity(painted);
                assert!(!outgoing.holding(painted));
                assert_eq!(outgoing.cursor_fill(painted), 0.0);
                inbox.motion.clock.idle();
                inbox.frame_now = painted;
                inbox.motion.list = Some(outgoing.clone());
                inbox.session.set_threads(old.to_vec());
                inbox.session.cursor_id = Some("first".into());
                inbox.start_list_shift(
                    vec![Drawn {
                        row: old[2].clone(),
                        selected: true,
                        top: 2.0 * h,
                        slot: 0.0,
                    }],
                    ListChange::Shift,
                    Some(["first".into(), "second".into()].into()),
                    false,
                );
                let mut undo = inbox.motion.list.take().unwrap();
                let first = painted;
                undo.begin_frame(first);
                assert!(undo.ghosts().is_empty());
                for (id, top) in [("first", 0.0), ("second", h)] {
                    assert_eq!(
                        undo.row(id, top, h, None, first),
                        motion::RowMotion {
                            opacity: painted_alpha,
                            ..motion::RowMotion::STILL
                        },
                    );
                }
                assert_eq!(undo.restored_mark_fill("first", first), None);
                let fill = undo.restored_mark_fill("second", first).unwrap();
                let opacity = undo.row("second", h, h, None, first).opacity;
                assert_eq!(fill * opacity, painted_alpha);

                inbox.motion.list = Some(outgoing);
                inbox.session.set_threads(vec![old[2].clone()]);
                inbox.session.cursor_id = Some("survivor".into());
                inbox.motion.observe(&inbox.session, (true, true), painted);
                inbox.show_threads(
                    (inbox.session.list_folder.clone(), None),
                    Ok(ListRead {
                        rows: old.to_vec(),
                        more_before: false,
                        more_after: false,
                        unread: old.len(),
                        names: vec![],
                        labels: None,
                        followed: None,
                        drafts: vec![],
                        roles: Default::default(),
                        partial_notice: None,
                    }),
                    ReadIntent {
                        changed: true,
                        select: Some(row_key(&old[0])),
                        restored: old[..2].iter().map(|row| row_key(row).thread_id).collect(),
                        ..ReadIntent::default()
                    },
                    false,
                    cx,
                );
                assert_eq!(inbox.session.cursor_id.as_deref(), Some("first"));
                inbox.motion.observe(&inbox.session, (true, true), painted);
                assert_eq!(inbox.motion.leaving_selection(painted), None);
            })
            .unwrap();
    }

    #[test]
    fn inbox_list_builds_each_visible_row_only_once() {
        use gpui::{Context, Render, Styled, TestAppContext, UniformListScrollHandle, Window, px};
        use std::{cell::RefCell, rc::Rc};

        #[derive(Default)]
        struct Counts {
            built: RefCell<Vec<usize>>,
            painted: RefCell<Vec<usize>>,
        }

        struct TestList {
            count: usize,
            visible: usize,
            scroll: UniformListScrollHandle,
            counts: Rc<Counts>,
        }

        impl Render for TestList {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let counts = self.counts.clone();
                super::fixed_inbox_rows(
                    "fixed-test-rows",
                    self.count,
                    crate::view::ROW_PX,
                    move |range, _, _| {
                        counts.built.borrow_mut().extend(range.clone());
                        range
                            .map(|index| {
                                let counts = counts.clone();
                                gpui::canvas(
                                    |_, _, _| (),
                                    move |_, (), _, _| counts.painted.borrow_mut().push(index),
                                )
                                .h(px(super::ROW_PX))
                                .w_full()
                                .into_any_element()
                            })
                            .collect()
                    },
                )
                .h(px(self.visible as f32 * super::ROW_PX))
                .w_full()
                .track_scroll(self.scroll.clone())
            }
        }

        let mut app = TestAppContext::single();
        for (count, visible, start) in [(1, 1, 0), (4, 1, 3), (4, 2, 0)] {
            let counts = Rc::new(Counts::default());
            let scroll = UniformListScrollHandle::new();
            scroll.scroll_to_item_strict(start, gpui::ScrollStrategy::Top);
            app.add_window(|_, _| TestList {
                count,
                visible,
                scroll,
                counts: counts.clone(),
            });
            let expected = (start..start + visible).collect::<Vec<_>>();
            assert_eq!(*counts.built.borrow(), expected);
            assert_eq!(*counts.painted.borrow(), expected);
        }
    }

    #[test]
    fn folder_switch_review_scroll_uses_the_live_list_during_the_fade() {
        use gpui::{
            Context, Entity, Render, ScrollDelta, ScrollStrategy, ScrollWheelEvent, Styled, Window,
            point, px,
        };

        struct FolderListProbe(Entity<super::Inbox>);

        impl Render for FolderListProbe {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                self.0.update(cx, |inbox, cx| {
                    super::thread_list(
                        &inbox.theme,
                        &inbox.session,
                        true,
                        340.,
                        inbox.list_scroll.clone(),
                        super::ListContent {
                            folder_arriving: Some(
                                inbox.motion.folder_list_opacities(inbox.frame_now).1,
                            ),
                            ..Default::default()
                        },
                        cx,
                    )
                    .h(px(2. * super::ROW_PX))
                })
            }
        }

        for elapsed in [Duration::ZERO, motion::FADE / 2] {
            let leaving = elapsed.is_zero();
            let (mut app, inbox) = pending_inbox();
            let entity = inbox.root(&mut app).unwrap();
            let now = inbox
                .update(&mut app, |inbox, window, _| {
                    inbox
                        .session
                        .set_threads((0..20).map(|n| row(&format!("row-{n}"))).collect());
                    inbox.session.more_after = leaving;
                    inbox.session.margin = 3;
                    inbox.session.take_fetch();
                    inbox
                        .list_scroll
                        .scroll_to_item_strict(17, ScrollStrategy::Top);
                    let start = inbox.motion.clock.now();
                    inbox.motion.observe_header("Sent", None, Some(0), start);
                    inbox.motion.observe_header("INBOX", None, Some(20), start);
                    let now = start + elapsed;
                    inbox.frame_now = now;
                    assert_eq!(inbox.motion.folder_list_opacities(now).1 == 0.0, leaving);
                    // Only the probe window should lay out this scroll handle.
                    window.remove_window();
                    now
                })
                .unwrap();
            let (_, app) = app.add_window_view(|_, _| FolderListProbe(entity.clone()));
            app.update(|window, app| window.draw(app).clear());
            let (before, requested) = app.update(|_, cx| {
                let inbox = entity.read(cx);
                (inbox.list_offset(), inbox.session.has_fetch())
            });
            assert!(
                before < -40.0,
                "the initially laid-out viewport is near the page edge"
            );
            assert_eq!(
                requested, leaving,
                "register the range even at opacity zero"
            );
            app.simulate_event(ScrollWheelEvent {
                position: point(px(100.), px(35.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(40.))),
                ..Default::default()
            });
            app.update(|_, cx| {
                let inbox = entity.read(cx);
                assert_eq!(inbox.list_offset(), before + 40.0);
                assert_eq!(inbox.motion.folder_list_opacities(now), (0.0, 1.0));
            });
        }
    }

    #[test]
    fn which_key_column_uses_the_widest_key_and_scaled_padding() {
        use crate::keymap::WhichItem;
        use gpui::px;

        let items = ["i", "space", "M"].map(|key| WhichItem {
            key: key.into(),
            label: "A long action label".into(),
            is_group: false,
        });
        for ui_px in [12., 15., 18.] {
            let width = super::which_key_column_width(&items, ui_px, |key| {
                px(key.len() as f32 * ui_px * 0.6)
            });
            let expected = (5. * ui_px * 0.6).ceil() + 16. * ui_px / 15.;
            assert!((f32::from(width) - expected).abs() < 0.001);
        }
        let width = super::which_key_column_width(&items[2..], 15., |_| px(9.5));
        assert_eq!(width, px(26.));
    }

    #[test]
    fn a_dropped_mailbox_reply_still_runs_failure_completion() {
        let (sender, reply) = futures::channel::oneshot::channel::<fell_core::Result<()>>();
        drop(sender);

        let mut outcome = None;
        futures::executor::block_on(super::finish_mailbox_change(reply, |result| {
            outcome = Some(result);
        }));

        assert!(matches!(
            outcome,
            Some(Err(fell_core::Error::Action(message))) if message == "Could not update this mailbox"
        ));
    }

    #[test]
    fn page_reads_retire_only_the_flags_they_could_have_seen() {
        let mut pending = super::PendingRowFlags {
            unread: Some(super::PendingFlag {
                write: 1,
                value: false,
                through: None,
            }),
            starred: Some(super::PendingFlag {
                write: 2,
                value: true,
                through: Some(12),
            }),
        };
        assert!(pending.land(12));
        assert!(pending.starred.as_ref().unwrap().value);
        assert!(pending.land(13));
        assert!(pending.starred.is_none());
        assert!(!pending.unread.as_ref().unwrap().value);
        pending.unread.as_mut().unwrap().through = Some(13);
        assert!(!pending.land(14));
    }

    #[test]
    fn folder_labels_keep_the_leaf_and_filter_match_in_view() {
        let fit = |path, capacity, mode| {
            fit_folder_path(
                path,
                mode,
                |candidate| {
                    let len = candidate.chars().count();
                    Some(if len <= capacity {
                        candidate.to_owned()
                    } else {
                        let head: String = candidate.chars().take(capacity - 1).collect();
                        crate::present::ellipsis(&head)
                    })
                },
                String::as_str,
            )
            .unwrap()
        };
        let path = "Projects/2026/Field survey";
        let picker = FolderFit::Picker("");
        assert_eq!(fit(path, 40, picker), path);
        assert_eq!(fit(path, 23, picker), "Projects/…/Field survey");
        assert_eq!(fit(path, 17, picker), "…/Field survey");
        assert_eq!(fit(path, 11, picker), "…survey");
        assert_eq!(fit(path, 10, picker), "…survey");
        assert_eq!(fit(path, 10, FolderFit::Picker("field")), "Field…");
        assert_eq!(fit(path, 10, FolderFit::Picker("2026")), "…2026…");
        let long = "Projects/2026/Field survey equipment provisioning for remote area planning and regional coordination";
        assert_eq!(
            fit(long, 41, picker),
            "…area planning and regional coordination"
        );
        let matched = fit(long, 45, FolderFit::Picker("equipment provisioning"));
        assert_eq!(matched, "…equipment provisioning … coordination");
        for query in ["equ", "equipme", "equipment"] {
            assert_eq!(
                fit(long, 45, FolderFit::Picker(query)),
                "…equipment … and regional coordination"
            );
        }
        assert_eq!(fit(path, 10, FolderFit::Search), "…survey");
        assert_eq!(fit(long, 16, FolderFit::Search), "…coordination");
        let sibling = long.replace("coordination", "training");
        assert_eq!(fit(&sibling, 16, FolderFit::Search), "…training");
        assert_eq!(fit(path, 23, FolderFit::Header), "Projects/…/Field survey");
        assert_eq!(fit(path, 17, FolderFit::Header), "…/Field survey");
        assert_eq!(fit(path, 12, FolderFit::Header), "Field survey");
        assert_eq!(fit("Field survey", 8, FolderFit::Search), "…survey");
        for mode in [FolderFit::Picker("2026"), FolderFit::Header] {
            assert_eq!(fit(path, 5, mode), "Fiel…");
        }
        assert_eq!(fit(path, 1, FolderFit::Picker("2026")), "…");
        assert!(fit_folder_path(path, FolderFit::Header, |_| Some("…"), |line| line).is_none());
        assert!(fit_folder_path(path, FolderFit::Search, |_| Some("…"), |line| line).is_none());
    }

    #[test]
    fn folder_picker_fits_complete_rows_at_the_end() {
        assert_eq!(picker_card_height([false; 20].into_iter(), 692.), 360.);
        assert_eq!(picker_card_height([false; 20].into_iter(), 331.), 326.);
        let mut dividers = [false; 20];
        dividers[16] = true;
        assert_eq!(picker_card_height(dividers.into_iter(), 692.), 369.);
        assert_eq!(picker_card_height([false, true].into_iter(), 692.), 131.);
    }

    fn row(id: &str) -> super::ThreadRow {
        use crate::present::NameSpan;
        super::ThreadRow {
            account_label: None,
            muted: false,
            wake_at: None,
            id: id.into(),
            spans: vec![NameSpan {
                text: id.into(),
                emphasis: true,
            }],
            extra: 0,
            message_count: 1,
            starred: false,
            has_attachment: false,
            date_unix: 0,
            subject: id.into(),
            snippet: "snippet".into(),
            labels: vec![],
            warn: false,
            unread: true,
            draft: None,
            server_draft: None,
            not_on_server: false,
            server_save_failed: false,
            draft_attachment_notice: None,
        }
    }

    #[test]
    fn optimistic_label_edits_survive_stale_pages_until_the_commit_is_read() {
        use super::{LabelEdit, PendingLabels};

        let mut pending = PendingLabels::default();
        let add = LabelEdit {
            ids: vec!["a".into()],
            name: "field notes".into(),
            add: true,
        };
        let first = pending.start(add.clone());
        let mut rows = [row("a"), row("b")];
        let mut names = Vec::new();
        pending.land(7, &mut rows, Some(&mut names), None);
        assert_eq!(rows[0].labels, ["field notes"]);
        assert!(rows[1].labels.is_empty());
        assert_eq!(names, ["field notes"]);

        let second = pending.start(LabelEdit { add: false, ..add });
        pending.finish(second, Some(8));
        // A callback for the later edit may arrive first. Its removal
        // still wins over the older optimistic add on the same row.
        pending.land(9, &mut rows, None, None);
        assert!(rows[0].labels.is_empty());
        pending.finish(first, Some(9));

        let mut lagged = [row("a")];
        lagged[0].labels.push("field notes".into());
        pending.land(9, &mut lagged, None, Some("field notes"));
        assert_eq!(lagged[0].labels, ["field notes"]);
        pending.land(9, &mut lagged, None, None);
        assert!(lagged[0].labels.is_empty());

        let mut current = [row("a")];
        let mut current_names = Vec::new();
        pending.land(10, &mut current, Some(&mut current_names), None);
        assert!(pending.edits.is_empty());
        assert!(current[0].labels.is_empty());
        assert!(current_names.is_empty());
    }

    #[test]
    fn a_page_hidden_by_pending_removals_does_not_request_another_read() {
        use super::{HashSet, prepare_list_rows};
        use crate::keymap::Keymap;
        use crate::model::{Session, SyncKind};

        let mut session = Session::new("A", "a@x", SyncKind::FixtureOffline, Keymap::default());
        session.set_page(vec![row("a"), row("b")], false, true, 3);
        session.remove_thread("a");
        session.remove_thread("b");
        assert!(session.take_fetch().is_some(), "the initial lookahead");
        let removals = HashSet::from(["a".to_owned(), "b".to_owned()]);
        for _ in 0..2 {
            let mut rows = vec![row("a"), row("b")];
            let mut unread = 3;
            let (before, after) =
                prepare_list_rows(&mut rows, &mut unread, Some(&removals), (false, true), true)
                    .expect("the store page still had rows");
            assert!(rows.is_empty());
            assert_eq!(unread, 1);
            session.set_page(rows, before, after, unread);
            assert!(!session.has_fetch(), "wait for the removal's own read");
        }
        assert_eq!(
            prepare_list_rows(
                &mut Vec::new(),
                &mut 1,
                Some(&removals),
                (true, false),
                true,
            ),
            None
        );
    }

    #[test]
    fn draft_notices_fit_at_490px_with_the_default_leader() {
        use crate::{
            keymap::{self, Action, Keymap},
            model::Session,
        };
        use fell_core::{
            Error,
            compose::{
                SERVER_DRAFT_SAVE_FAILED, SERVER_DRAFT_SAVE_RETRYING, server_draft_open_notice,
            },
        };

        let keys = Keymap::default();
        let mut session = Session::new("Demo", "demo@example.test", SyncKind::LocalOffline, keys);
        let mut theme = crate::theme::load();
        theme.ui_px = 15.;
        let fit = |session: &mut Session, text: String, hint| {
            let notice = super::draft_notice(&session.keymap, text, true);
            assert_eq!(notice.hint, hint);
            session.set_toast(notice);
            let label = super::StatusLabel::new(&theme, session, None, 490.);
            let frame = super::StatusLabels::default().update(
                label,
                motion::Motion::new(false),
                Instant::now(),
            );
            draw_status_bar(&theme, session, frame, 490.).0.unwrap()
        };
        assert_eq!(
            fit(
                &mut session,
                SERVER_DRAFT_SAVE_FAILED.into(),
                Some(("Space ? l".into(), " for log"))
            ),
            "Draft not on server · edit to retry",
        );
        assert_eq!(
            fit(&mut session, SERVER_DRAFT_SAVE_RETRYING.into(), None),
            "Draft not on server · retrying",
        );
        for error in [
            Error::DraftBodyUnavailable,
            Error::DraftFormattingUnavailable,
            Error::DraftNoLongerInFolder,
            Error::DraftUnavailable,
            Error::DraftAttachmentLimit,
            Error::DraftMessageLimit,
            Error::Backend("imap: LOGIN failed: NO".into()),
            Error::Backend("imap: connect 127.0.0.1 refused".into()),
            Error::Backend("password_command failed".into()),
            Error::Tls("fixture TLS error".into()),
        ] {
            let text = server_draft_open_notice(&error);
            assert!(text.contains(" · "), "{text}");
            assert_eq!(fit(&mut session, text.clone(), None), text);
        }

        let custom = keymap::keymap_from_text("leader = ','").unwrap();
        let notice = super::draft_notice(&custom, SERVER_DRAFT_SAVE_FAILED.into(), true);
        assert_eq!(notice.hint, Some((", ? l".into(), " for log")));
        assert_eq!(keymap::binding_text(&custom, Action::SendDraft), ", m s");
    }

    #[test]
    fn an_open_draft_keeps_its_saved_status_until_the_text_changes() {
        use fell_core::{
            AccountId,
            compose::{DraftFields, DraftSession, DraftSummary, SaveReceipt},
        };

        let tmp = tempfile::tempdir().unwrap();
        let stored = DraftSummary {
            id: "draft".into(),
            from: "demo@example.test".into(),
            to: vec![],
            cc: vec![],
            bcc: vec![],
            subject: "Pier map".into(),
            body: "Old text".into(),
            owner: String::new(),
            updated_unix: 0,
            maybe_sent: false,
            not_on_server: false,
            server_save_failed: false,
            local_server_save_failed: false,
            unavailable_attachments: Vec::new(),
            saved_text_digest: None,
            reply_context: None,
            forwarded: None,
            in_reply_to: None,
            known_names: Default::default(),
        };
        let mut editor = DraftSession::testing_create_local(
            tmp.path().to_path_buf(),
            &stored.id,
            AccountId("demo".into()),
            DraftFields {
                from: stored.from.clone(),
                subject: stored.subject.clone(),
                ..Default::default()
            },
            stored.body.clone(),
        )
        .unwrap();
        editor.open_for_edit();
        let overlay = |editor: &DraftSession, failed: bool, receipt, write_back| {
            super::overlay_live_draft(
                DraftSummary {
                    not_on_server: failed,
                    server_save_failed: failed,
                    ..stored.clone()
                },
                editor.snapshot(),
                editor.send_lock(),
                receipt,
                write_back,
            )
            .unwrap()
        };
        assert!(!overlay(&editor, false, None, true).not_on_server);
        assert!(overlay(&editor, true, None, true).server_save_failed);
        {
            use sha2::{Digest, Sha256};

            let snapshot = editor.snapshot();
            let local_failure = DraftSummary {
                not_on_server: true,
                server_save_failed: true,
                local_server_save_failed: true,
                saved_text_digest: Some(Sha256::digest(snapshot.text.as_bytes()).into()),
                ..stored.clone()
            };
            let live = |summary, receipt| {
                super::overlay_live_draft(
                    summary,
                    editor.snapshot(),
                    editor.send_lock(),
                    receipt,
                    true,
                )
                .unwrap()
            };
            for receipt in [None, Some(SaveReceipt::Pending), Some(SaveReceipt::Local)] {
                assert!(live(local_failure.clone(), receipt).server_save_failed);
            }
            let queued = Some(SaveReceipt::Server([0; 32]));
            let network_failure = DraftSummary {
                local_server_save_failed: false,
                ..local_failure.clone()
            };
            assert!(live(network_failure, queued).server_save_failed);
            let retried = live(local_failure, queued);
            assert!(!retried.server_save_failed);
            assert!(!retried.not_on_server);
            assert!(!retried.local_server_save_failed);
        }
        editor.set_body_from_user("New text".into());
        let draft = overlay(&editor, false, editor.save_receipt(), true);
        assert_eq!(draft.body, "New text");
        assert!(!draft.not_on_server);
        assert!(!draft.server_save_failed);
        let retried = overlay(&editor, true, editor.save_receipt(), true);
        assert!(retried.not_on_server);
        assert!(!retried.server_save_failed);
        assert!(overlay(&editor, false, Some(SaveReceipt::ServerFailed), true).server_save_failed);
    }

    #[test]
    fn draft_reader_list_items_have_a_26_pixel_pitch() {
        use gpui::{ParentElement, Styled, TestAppContext, div, point, px, size};

        let mut theme = crate::theme::load();
        theme.ui_px = 15.;
        let mut app = TestAppContext::single();
        let window = app.add_empty_window();
        let pitch = std::rc::Rc::new(std::cell::Cell::new(0.));
        let measured = pitch.clone();
        window.draw(point(px(0.), px(0.)), size(px(400.), px(200.)), |_, _| {
            div()
                .flex()
                .flex_col()
                .line_height(px(22.))
                .children(["- Gate", "- Gate\n- Lantern"].map(|markdown| {
                    let doc = fell_core::compose::markdown_to_doc(markdown);
                    crate::compose_ui::render_draft_doc(&doc, false, &theme)
                }))
                .on_children_prepainted(move |bounds, _, _| {
                    measured.set(f32::from(bounds[1].size.height - bounds[0].size.height));
                })
        });
        assert_eq!(pitch.get(), 26.);
    }

    #[test]
    fn a_status_error_and_attachment_notice_draw_only_one_details_hint() {
        use super::{StatusLabel, StatusLabels};
        use crate::model::{Session, SyncFailure, Toast};

        let theme = crate::theme::load();
        let mut session = Session::new(
            "Demo",
            "demo@example.test",
            SyncKind::LocalOffline,
            Default::default(),
        );
        let mut notice =
            Toast::with_hint("Couldn't save attachments", "space a R".into(), " to retry");
        notice.alert = true;
        notice.details = true;
        session.set_toast(notice);

        let now = Instant::now();
        let motion = motion::Motion::new(false);
        for sync in [
            SyncKind::LocalOffline,
            SyncKind::Failed(SyncFailure {
                kind: fell_core::SyncFailureKind::Unreachable,
                bridge: false,
                detail: "Connection refused".into(),
                recovery: None,
            }),
        ] {
            session.sync = sync;
            for width in [440., 1200.] {
                let status = StatusLabel::new(&theme, &session, None, width);
                let frame = StatusLabels::default().update(status, motion, now);
                let (_, suffixes) = draw_status_bar(&theme, &session, frame, width);
                assert_eq!(suffixes, 1, "{width} px, {:?}", session.sync);
            }
        }
    }

    #[test]
    fn a_narrow_label_notice_keeps_its_text_room_while_sync_details_change() {
        use super::{StatusLabel, StatusLabels};
        use crate::model::{QueryFault, Session};

        let mut theme = crate::theme::load();
        theme.ui_px = 14.;
        let mut session = Session::new(
            "Demo",
            "demo@example.test",
            SyncKind::LocalOffline,
            Default::default(),
        );
        session.show_label_toast(crate::present::LabelNotice {
            verb: "Removed",
            label: "travel".into(),
            relation: "from",
            subject: Some("Tickets to the annual meeting in the harbour".into()),
            count: 1,
            undo: true,
        });

        let mut labels = StatusLabels::default();
        let now = Instant::now();
        let motion = motion::Motion::new(true);
        session.fail_query(QueryFault::Folder, "database is locked".into());
        let failed = StatusLabel::new(&theme, &session, None, 440.);
        let frame = labels.update(failed.clone(), motion, now);
        let (fitted, suffixes) = draw_status_bar(&theme, &session, frame, 440.);
        assert_eq!(suffixes, 0);

        session.clear_query_fault(QueryFault::Folder);
        let recovered = StatusLabel::new(&theme, &session, None, 440.);
        labels.update(recovered.clone(), motion, now);
        let fading = labels.update(recovered.clone(), motion, now + motion::FADE / 2);
        assert_eq!(
            draw_status_bar(&theme, &session, fading, 440.),
            (fitted.clone(), 0)
        );

        let settled = labels.update(recovered, motion, now + motion::FADE);
        assert_eq!(
            draw_status_bar(&theme, &session, settled, 440.),
            (fitted.clone(), 0)
        );
        let fitted = fitted.unwrap();
        assert!(
            fitted.starts_with("Removed “travel” from “Tickets"),
            "{fitted}"
        );
        assert!(fitted.ends_with("…” · u"), "{fitted}");

        session.fail_query(QueryFault::Folder, "database is locked".into());
        session.clear_toast();
        let frame = StatusLabels::default().update(failed, motion, now);
        assert_eq!(draw_status_bar(&theme, &session, frame, 440.), (None, 1));
    }

    #[test]
    fn a_narrow_move_notice_does_not_show_an_unrelated_sync_details_hint() {
        use super::{StatusLabel, StatusLabels};
        use crate::model::{Session, SyncFailure};

        let theme = crate::theme::load();
        let mut session = Session::new(
            "Demo",
            "demo@example.test",
            SyncKind::Failed(SyncFailure {
                kind: fell_core::SyncFailureKind::Unreachable,
                bridge: false,
                detail: "Connection refused".into(),
                recovery: None,
            }),
            Default::default(),
        );
        let notice = "Clients is only in Studio · select mail from there";
        session.show_toast(notice, false);

        let status = StatusLabel::new(&theme, &session, None, 490.);
        assert!(status.details);
        let frame =
            StatusLabels::default().update(status, motion::Motion::new(false), Instant::now());
        let (text, suffixes) = draw_status_bar(&theme, &session, frame, 490.);
        let text = text.unwrap();
        assert!(text == notice || text == "Clients is only in Studio");
        assert_eq!(suffixes, 0);
    }

    #[test]
    fn a_narrow_notice_owns_the_shared_cell_during_resize() {
        use super::{InboxMotion, StatusLabel, StatusLabels, reader_links};
        use crate::model::Session;
        use gpui::{TestAppContext, point, px, size};

        let theme = crate::theme::load();
        let mut session = Session::new(
            "Demo",
            "demo@example.test",
            SyncKind::LocalOffline,
            Default::default(),
        );
        let width = 490.;
        let now = Instant::now();
        let motion = motion::Motion::new(true);
        let mut status_motion = InboxMotion::new(motion);
        status_motion.observe(&session, (true, true), now);
        let resting = status_motion.status(now);
        let resting_without_link = status_motion.status(now);

        // Start the notice in a wide window, then narrow the window during
        // the handoff. Sync is still fading while the notice is visible.
        session.show_toast(reader_links::OPEN_FAILED, true);
        status_motion.observe(&session, (true, true), now);
        status_motion.narrow_status = true;
        let entering = || status_motion.status(now + motion::FADE / 4);
        assert!(entering().sync > 0.0);
        assert!((0.0..1.0).contains(&entering().notice_slot));

        let link = || reader_links::PreviewFrame {
            visible: Some((
                reader_links::LinkPreview {
                    scheme: "https://",
                    destination: "field.example.test".into(),
                    tail: "/reports/2026/seasonal/routes/observation-sheet?view=field".into(),
                    mismatch: false,
                },
                1.0,
            )),
            link_visibility: 1.0,
        };
        let mut app = TestAppContext::single();
        let cx = app.add_empty_window();
        let notice = Some(reader_links::OPEN_FAILED);
        for (status, preview, opacities, notice) in [
            (resting, link(), (1.0, 0.0), None),
            (resting_without_link, Default::default(), (0.0, 1.0), None),
            (entering(), link(), (0.0, 0.0), notice),
            (entering(), Default::default(), (0.0, 0.0), notice),
        ] {
            let labels = StatusLabels::default().update(
                StatusLabel::new(&theme, &session, None, width),
                motion,
                now,
            );
            STATUS_NOTICE_TEXT.take();
            cx.draw(
                point(px(0.), px(0.)),
                size(px(width), px(30.)),
                |window, _| {
                    super::status_bar(
                        &theme,
                        &session,
                        status,
                        (labels, None),
                        preview,
                        width,
                        window,
                    )
                },
            );
            assert_eq!(STATUS_NOTICE_TEXT.take().as_deref(), notice);
            assert_eq!(STATUS_TEXT_OPACITIES.get(), opacities);
        }
    }

    fn draw_status_bar(
        theme: &crate::theme::Theme,
        session: &crate::model::Session,
        labels: super::StatusLabelsFrame,
        width: f32,
    ) -> (Option<String>, usize) {
        use gpui::{TestAppContext, point, px, size};

        let mut motion = super::InboxMotion::new(motion::Motion::new(false));
        motion.narrow_status = width < crate::present::NARROW_WIDTH;
        let now = Instant::now();
        motion.observe(session, (true, false), now);
        let status = motion.status(now);
        let mut app = TestAppContext::single();
        let cx = app.add_empty_window();
        STATUS_DETAILS_COUNT.set(0);
        STATUS_NOTICE_TEXT.take();
        cx.draw(
            point(px(0.), px(0.)),
            size(px(width), px(30.)),
            |window, _| {
                super::status_bar(
                    theme,
                    session,
                    status,
                    (labels, None),
                    Default::default(),
                    width,
                    window,
                )
            },
        );
        (STATUS_NOTICE_TEXT.take(), STATUS_DETAILS_COUNT.get())
    }

    #[test]
    fn a_status_error_keeps_its_details_hint_through_recovery() {
        use super::{Motion, QueryFault, ReplyCheck, StatusLabel, StatusLabels};
        use crate::model::{Session, SyncFailure};

        let theme = crate::theme::load();
        let mut session = Session::new(
            "Demo",
            "demo@example.test",
            SyncKind::LocalOffline,
            Default::default(),
        );
        let mut labels = StatusLabels::default();
        let now = Instant::now();
        let motion = Motion::new(true);

        session.fail_query(QueryFault::Folder, "database is locked".into());
        let failed = StatusLabel::new(&theme, &session, None, 1200.);
        assert_eq!(failed.text, "Couldn't read folder");
        assert!(failed.details);
        labels.update(failed, motion, now);

        session.clear_query_fault(QueryFault::Folder);
        let recovered = StatusLabel::new(&theme, &session, None, 1200.);
        let frame = labels.update(recovered.clone(), motion, now);
        assert_eq!(frame.current.text, "local · offline");
        assert!(!frame.current.details);
        assert_eq!(frame.details_opacity(), 1.0);
        assert!(frame.outgoing.unwrap().0.details);
        let settled = labels.update(recovered, motion, now + motion::FADE);
        assert!(settled.outgoing.is_none());
        assert_eq!(settled.details_opacity(), 0.0);

        session.sync = SyncKind::Failed(SyncFailure {
            kind: fell_core::SyncFailureKind::Unreachable,
            bridge: false,
            detail: "Connection refused".into(),
            recovery: None,
        });
        let reply = StatusLabel::new(&theme, &session, Some(ReplyCheck::Verified), 1200.);
        assert_eq!(reply.text, "Reply-To verified · r to reply");
        assert!(reply.details);

        session.sync = SyncKind::Syncing {
            new_messages: None,
            progress: Some(fell_core::SyncProgress {
                folder: "Inbox".into(),
                total: 85,
                done: 12,
            }),
        };
        session.fail_query(QueryFault::Folder, "database is locked".into());
        let download = StatusLabel::new(&theme, &session, None, 440.);
        assert_eq!(download.download.unwrap().done, "12");
        assert!(download.details);

        session.clear_query_fault(QueryFault::Folder);
        session.sync = SyncKind::Synced {
            at: i64::MAX,
            changed: false,
            new_messages: None,
        };
        session.record_startup_error("invalid keymap".into());
        let synced = StatusLabel::new(&theme, &session, None, 1200.);
        assert_eq!(synced.text, "synced just now");
        assert!(synced.steady_sync && synced.details);
        let opening = StatusLabel::opening_draft(&theme, &session);
        assert_eq!(opening.text, "Opening…");
        assert!(opening.details);
    }

    #[test]
    fn a_second_of_frame_rate_download_ticks_keeps_the_latest_count_visible() {
        use super::{Motion, StatusLabel, StatusLabels, StatusPhase};

        let mut labels = StatusLabels::default();
        let start = Instant::now();
        let next = |done| StatusLabel {
            phase: StatusPhase::Download,
            text: String::new(),
            download: SyncKind::Syncing {
                new_messages: None,
                progress: Some(fell_core::SyncProgress {
                    folder: "Inbox".into(),
                    total: 85,
                    done,
                }),
            }
            .download_status(),
            color: 0,
            details: false,
            steady_sync: false,
        };
        for count in 0..=60 {
            let now = start + Duration::from_secs_f64(f64::from(count) / 60.);
            let frame = labels.update(next(count), Motion::new(true), now);
            let current = &frame.current.download.as_ref().unwrap().done;
            let fading = frame.fading_count();
            let dominant = match fading {
                Some((old, shown)) if shown < 0.5 => old,
                _ => current,
            };
            assert_eq!(current, &count.to_string());
            if count >= 3 {
                assert_eq!(dominant, current, "frame {count}");
            }
            if count >= 9 {
                assert!(fading.is_none(), "a busy stream never restarts the fade");
            }
        }
        let next_burst = start + Duration::from_secs(2);
        let frame = labels.update(next(61), Motion::new(true), next_burst);
        assert_eq!(frame.fading_count(), Some(("60", 0.)));
    }

    fn stroke(key: &str, key_char: &str, shift: bool) -> Keystroke {
        Keystroke {
            modifiers: Modifiers {
                shift,
                ..Modifiers::default()
            },
            key: key.into(),
            key_char: Some(key_char.into()),
        }
    }

    #[test]
    fn account_header_only_shows_a_distinct_display_name() {
        let email = "reader@example.test";
        assert_eq!(account_header("", email), (email, None));
        assert_eq!(account_header("   ", email), (email, None));
        assert_eq!(account_header(email, email), (email, None));
        assert_eq!(
            account_header(" Reader@example.test ", email),
            (email, None)
        );
        assert_eq!(
            account_header("Demo Reader", email),
            ("Demo Reader", Some(email))
        );
        assert_eq!(account_header("Demo Reader", ""), ("Demo Reader", None));
    }

    #[test]
    fn header_email_keeps_a_readable_address_prefix() {
        let email = "robin@demo.test";
        for stub in ["…", "ro…", "robin…"] {
            assert!(!useful_header_email(email, stub));
        }
        assert!(useful_header_email(email, "robin@…"));
        assert!(useful_header_email(email, email));
        assert!(useful_header_email("r@x.test", "r@x.test"));
        assert!(!useful_header_email("r@demo.test", "r@…"));

        let long = "abcdefghijklmnop@demo.test";
        assert!(!useful_header_email(long, "abcdefghijk…"));
        assert!(useful_header_email(long, "abcdefghijkl…"));

        let unicode = "ééééééééééééé@demo.test";
        assert!(!useful_header_email(unicode, "éééééé…"));
        assert!(useful_header_email("rōbin@demo.test", "rōbin@…"));
    }

    #[test]
    fn reader_address_keeps_whole_domain_and_discards_stubs() {
        let fit = |address, width, min_local| {
            super::fit_reader_address(address, min_local, |text| {
                (text.graphemes(true).count() <= width).then(|| text.to_owned())
            })
        };
        let address = "alexandria.winterbourne-fair@demo.test";
        assert_eq!(
            fit(address, 26, 1).as_deref(),
            Some("alexandria.wint…@demo.test")
        );
        assert_eq!(
            fit(address, 22, 1).as_deref(),
            Some("alexandria…@demo.test")
        );
        assert_eq!(
            fit("name_-long@demo.test", 17, 1).as_deref(),
            Some("name…@demo.test")
        );
        assert_eq!(fit(address, 11, 1), None);
        assert_eq!(fit("a@demo.test", 11, 1).as_deref(), Some("a@demo.test"));
        assert_eq!(fit("alexandria@x.t", 8, 1), None);
        assert_eq!(fit("robin@demo.test", 12, 3), None);
        assert_eq!(
            fit("robin@demo.test", 14, 3).as_deref(),
            Some("rob…@demo.test")
        );
        assert_eq!(
            fit("e\u{301}clair@demo.test", 12, 1).as_deref(),
            Some("e\u{301}…@demo.test")
        );
    }

    #[test]
    fn archive_undo_selects_each_restored_row_and_the_first_of_a_batch() {
        use super::{BatchLayers, ListChange, ListShift, Motion, ROW_PX, restored_folder_key};
        use crate::fixtures::{fixture_account, seed_if_empty};
        use crate::keymap::{KeyId, Keymap};
        use crate::model::{Session, SyncKind};
        use crate::present::{draft_row_id, thread_rows};
        use fell_core::{FolderSpan, ListKey, Store};

        let store = Store::open_in_memory().unwrap();
        let account = fixture_account();
        store.upsert_account(&account).unwrap();
        seed_if_empty(&store, &account).unwrap();
        let folder = "INBOX";
        let list = || {
            store
                .folder_page(&account.id, folder, &FolderSpan::Top { rows: 100 })
                .unwrap()
                .threads
        };
        let original = list();
        let mut session = Session::new(
            "Demo",
            &account.email,
            SyncKind::FixtureOffline,
            Keymap::default(),
        );
        session.set_threads(thread_rows(&original, &account.email));
        let keys: Vec<_> = original.iter().skip(2).take(3).map(ListKey::of).collect();
        session.select_if_present(keys[0].thread_id.as_str());
        for key in &keys {
            assert_eq!(session.cursor_id.as_deref(), Some(key.thread_id.as_str()));
            store
                .archive_thread(&account.id, &key.thread_id, folder)
                .unwrap();
            session.remove_thread(key.thread_id.as_str());
        }

        let restore = |session: &mut Session, expected: &ListKey| {
            let before = session
                .threads
                .iter()
                .enumerate()
                .map(|(index, row)| (row.id.clone(), index as f32 * ROW_PX))
                .collect();
            assert!(session.on_key(KeyId::Char('u'), 10).undo);
            let (_, restored) = store.undo_with_threads(&account.id).unwrap();
            let selected = restored_folder_key(&store, &account.id, folder, &restored);
            assert_eq!(selected.as_ref(), Some(expected));
            let page = list();
            session.set_threads(thread_rows(&page, &account.email));
            assert!(session.select_if_present(selected.unwrap().thread_id.as_str()));
            assert_eq!(
                session.cursor_id.as_deref(),
                Some(expected.thread_id.as_str())
            );
            let cursor = session.cursor_index();
            let cursor_id = session.cursor_id.as_deref().unwrap();
            assert!(session.highlighted().contains(cursor_id));
            let top = cursor as f32 * ROW_PX;
            let first = std::time::Instant::now();
            let mut shift = ListShift::start(
                &Motion::new(true),
                before,
                vec![],
                vec![],
                640.0,
                ListChange::Shift,
                first,
            )
            .unwrap()
            .with_waiting_arrivals(restored.iter().map(|id| id.0.clone()).collect());
            shift.begin_frame(first);
            let midpoint = first + motion::SLIDE / 2;
            let settled = first + motion::SLIDE;
            let mut previous_opacity = 0.0;
            for now in [first, midpoint, settled, settled + motion::QUICK] {
                let mut layers = BatchLayers::for_frame(
                    &session.threads,
                    0..session.threads.len(),
                    &shift,
                    (0.0, 640.0),
                    now,
                    (1.0, crate::view::TEST_ROWS),
                );
                let row = layers.row(&mut shift, cursor_id, (top, top), now);
                assert_eq!(row.dy, 0.0, "the restored fill and ink share one slot");
                assert_eq!(row.reveal, None);
                assert!(row.opacity >= previous_opacity);
                previous_opacity = row.opacity;
            }
            assert_eq!(previous_opacity, 1.0);
            restored
        };
        for key in keys.iter().rev() {
            assert_eq!(
                restore(&mut session, key),
                std::slice::from_ref(&key.thread_id)
            );
        }
        let mut draft = session.threads[0].clone();
        draft.id = draft_row_id("unsent");
        draft.draft = Some("unsent".into());
        let selected = vec![
            draft.id.clone(),
            keys[2].thread_id.0.clone(),
            keys[1].thread_id.0.clone(),
            keys[0].thread_id.0.clone(),
        ];
        session.threads.insert(0, draft);
        let (batch, skipped) = session.split_removal_targets(selected);
        assert_eq!(skipped, ["unsent"]);
        let batch: Vec<_> = batch.into_iter().map(fell_core::ThreadId).collect();
        store.archive_threads(&account.id, &batch, folder).unwrap();
        session.set_threads(thread_rows(&list(), &account.email));
        let restored = restore(&mut session, &keys[0]);
        assert_eq!(restored.len(), batch.len());
        assert!(batch.iter().all(|id| restored.contains(id)));
        assert!(matches!(
            store.undo_with_threads(&account.id),
            Err(fell_core::Error::Action(message)) if message == "nothing to undo"
        ));
        assert_eq!(
            list().iter().map(ListKey::of).collect::<Vec<_>>(),
            original.iter().map(ListKey::of).collect::<Vec<_>>()
        );
    }

    #[test]
    fn first_preview_releases_pending_bodies_when_sync_stops() {
        use crate::model::SyncFailure;
        use fell_core::SyncFailureKind;

        let active = SyncKind::Syncing {
            new_messages: None,
            progress: None,
        };
        for terminal in [
            SyncKind::LocalOffline,
            SyncKind::StoreError,
            SyncKind::Synced {
                at: 0,
                changed: false,
                new_messages: None,
            },
            SyncKind::Failed(SyncFailure {
                kind: SyncFailureKind::Unreachable,
                bridge: false,
                detail: "fixture stopped".into(),
                recovery: None,
            }),
        ] {
            let mut preview = FirstPreview::Handoff;
            assert!(!preview.sync_changed(&SyncKind::Connecting));
            assert!(!preview.sync_changed(&active));
            assert!(preview.sync_changed(&terminal));
            assert!(!preview.waits_for_body());
            assert!(
                preview.take(),
                "the fallback still gets the automatic landing"
            );
            assert!(!preview.take());
        }
    }

    #[test]
    fn first_preview_times_out_after_the_setup_exit_finishes() {
        let mut preview = FirstPreview::Handoff;
        let exit = Instant::now() + Duration::from_secs(3);
        assert!(!preview.expire(exit));
        assert!(preview.finish_handoff(exit));
        assert!(!preview.finish_handoff(exit));
        assert!(!preview.expire(exit + Duration::from_millis(1499)));
        assert!(preview.waits_for_body());
        assert!(preview.expire(exit + FIRST_PREVIEW_WAIT));
        assert!(!preview.waits_for_body());
        assert!(preview.take());
    }

    pub(super) fn with_pending_inbox(
        test: impl FnOnce(&mut super::Inbox, &mut gpui::Context<super::Inbox>),
    ) {
        let (mut app, inbox) = pending_inbox();
        inbox
            .update(&mut app, |inbox, _, cx| {
                test(inbox, cx);
                assert!(!inbox.pending_bodies.downloading(&inbox.session.sync));
            })
            .unwrap();
    }

    pub(super) fn pending_inbox() -> (gpui::TestAppContext, gpui::WindowHandle<super::Inbox>) {
        pending_inbox_with_store(None)
    }

    fn pending_inbox_with_store(
        shared_store: Option<super::StoreClient>,
    ) -> (gpui::TestAppContext, gpui::WindowHandle<super::Inbox>) {
        use gpui::TestAppContext;

        let store = fell_core::Store::open_in_memory().unwrap();
        let account = crate::fixtures::fixture_account();
        store.upsert_account(&account).unwrap();
        crate::fixtures::seed_if_empty(&store, &account).unwrap();
        let page = store
            .folder_page(
                &account.id,
                "INBOX",
                &fell_core::FolderSpan::Top { rows: 1 },
            )
            .unwrap();
        let mut rows = crate::present::thread_rows(&page.threads, &account.email);
        let row = rows.remove(0);
        let mut messages = super::read_conversation(
            &store,
            &account.id,
            &fell_core::ThreadId(row.id.clone()),
            (
                &account.email,
                &fell_core::FolderRoles::default(),
                &[],
                "INBOX",
            ),
        )
        .unwrap();
        messages[0].body_state = fell_core::BodyState::Pending;

        let mut app = TestAppContext::single();
        let inbox = app.add_window(|window, cx| {
            super::Inbox::with_store(
                crate::mailbox::Startup {
                    keymap: Default::default(),
                    split: 0.4,
                    read_dwell_ms: 0,
                    error: None,
                    account_missing: true,
                    config: None,
                    path: Err("in-memory test".into()),
                },
                false,
                Some(window),
                shared_store,
                cx,
            )
        });
        inbox
            .update(&mut app, |inbox, _, _| {
                inbox.motion = super::InboxMotion::new(motion::Motion::new(true));
                inbox.session.set_messages(messages);
                inbox.session.cursor_id = Some(row.id.clone());
                inbox.mark_open(row.id.clone(), None);
                inbox.session.set_threads(vec![row]);
                inbox.pending_bodies.wait_for_read(0);
                inbox.conv_gen.store(1, std::sync::atomic::Ordering::SeqCst);
            })
            .unwrap();
        (app, inbox)
    }

    #[test]
    fn reduced_motion_reader_keys_restart_column_settle() {
        reader_offsets_restart_column_settle(|app, reader| {
            reader
                .update(app, |inbox, window, cx| {
                    inbox.motion.motion = motion::Motion::new(false);
                    inbox.on_key_down(
                        &gpui::KeyDownEvent {
                            keystroke: gpui::Keystroke::parse("down").unwrap(),
                            is_held: false,
                        },
                        window,
                        cx,
                    );
                    assert!(inbox.motion.conv_glide.is_none());
                })
                .unwrap();
        });
    }

    #[test]
    fn reader_wheel_offsets_restart_column_settle() {
        reader_offsets_restart_column_settle(|app, reader| {
            let position = reader
                .update(app, |inbox, _, _| {
                    let bounds = inbox.conv_scroll.bounds();
                    gpui::point(bounds.left() + gpui::px(30.), bounds.top() + gpui::px(30.))
                })
                .unwrap();
            gpui::VisualTestContext::from_window(*reader, app).simulate_event(
                gpui::ScrollWheelEvent {
                    position,
                    delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-24.))),
                    modifiers: gpui::Modifiers::default(),
                    touch_phase: gpui::TouchPhase::Moved,
                },
            );
        });
    }

    #[test]
    fn scrollbar_drag_offsets_restart_reader_column_settle() {
        reader_offsets_restart_column_settle(|app, reader| {
            reader
                .update(app, |inbox, _, cx| {
                    // A thumb drag writes successive offsets directly to the
                    // scroll handle without going through reader input actions.
                    let mut offset = inbox.conv_scroll.offset();
                    offset.y -= gpui::px(24.);
                    inbox.conv_scroll.set_offset(offset);
                    cx.notify();
                })
                .unwrap();
        });
    }

    fn reader_offsets_restart_column_settle(
        move_scroll: impl Fn(&mut gpui::TestAppContext, gpui::WindowHandle<super::Inbox>),
    ) {
        // The conversation below is the fixture. An async mailbox-open
        // reply would replace it while the test advances the executor clock.
        let (store, _) = super::StoreClient::spawn(
            || (fell_core::Store::open_in_memory().unwrap(), ()),
            futures::channel::mpsc::unbounded().0,
        );
        store.stop().unwrap().join().unwrap();
        let (mut app, reader) = pending_inbox_with_store(Some(store));
        app.run_until_parked();
        reader
            .update(&mut app, |inbox, window, cx| {
                inbox.motion = super::InboxMotion::new(motion::Motion::new(false));
                inbox.session.loading = false;
                inbox.session.pane = super::Pane::Conversation;
                inbox.reveal = super::Reveal::Reading { selected: false };
                let mut messages = inbox.session.messages.clone();
                let message = messages.last_mut().unwrap();
                message.expanded = true;
                message.body_state = fell_core::BodyState::Stored;
                message.reader_parts = fell_core::ReaderParts::Ready;
                let text = "<p>Reader marker</p>".repeat(48);
                let html = format!(
                    "<table><tr><td><img src='https://example.test/map'></td><td>{text}</td></tr></table>"
                );
                message.rich = super::Rich::Html(std::sync::Arc::new(
                    crate::mail_body::prepare_html(&html, &[]),
                ));
                inbox.session.set_messages(messages);
                inbox.settle_pending_bodies();
                window.focus(&inbox.focus);
                cx.notify();
            })
            .unwrap();
        let handle: gpui::AnyWindowHandle = reader.into();
        let draw = |app: &mut gpui::TestAppContext| {
            handle
                .update(app, |_, window, cx| window.draw(cx).clear())
                .unwrap();
            app.run_until_parked();
        };
        let advance = |app: &mut gpui::TestAppContext, duration| {
            app.executor().advance_clock(duration);
            app.run_until_parked();
        };
        let state = |app: &mut gpui::TestAppContext| {
            reader
                .update(app, |inbox, _, cx| {
                    let offset = inbox.conv_scroll.offset().y;
                    let now = cx.background_executor().now();
                    (offset, inbox.reader_column_settle.settled_at(offset, now))
                })
                .unwrap()
        };
        draw(&mut app);
        advance(&mut app, motion::QUICK);
        let (initial, settled) = state(&mut app);
        assert!(settled);
        move_scroll(&mut app, reader);
        draw(&mut app);
        let (first, settled) = state(&mut app);
        assert_eq!((first, settled), (initial - gpui::px(24.), false));
        advance(&mut app, motion::QUICK / 2);
        move_scroll(&mut app, reader);
        draw(&mut app);
        advance(&mut app, motion::QUICK / 2);
        let (second, settled) = state(&mut app);
        assert_eq!((second, settled), (first - gpui::px(24.), false));
        advance(&mut app, motion::QUICK / 2);
        assert_eq!(state(&mut app), (second, true));
    }

    #[test]
    fn the_senders_address_copies_from_the_message_being_read() {
        let (mut app, inbox) = pending_inbox();
        let email = inbox
            .update(&mut app, |inbox, window, cx| {
                inbox.session.pane = super::Pane::Conversation;
                inbox.session.message_cursor = inbox.session.messages.len() - 1;
                let email = inbox.session.messages.last().unwrap().email.clone();
                window.focus(&inbox.focus);
                cx.notify();
                email
            })
            .unwrap();
        assert!(!email.is_empty());
        draw_header_reader(&mut app, inbox);
        dispatch_reader_keys(&mut app, inbox, "space y a");
        assert_reader_copy(&mut app, inbox, Some(&email), &format!("Copied {email}"));
    }

    #[test]
    fn the_senders_address_waits_for_the_selected_thread_to_open() {
        let (mut app, inbox) = pending_inbox();
        inbox
            .update(&mut app, |inbox, _, cx| {
                inbox.session.pane = super::Pane::Conversation;
                inbox.session.message_cursor = inbox.session.messages.len() - 1;
                // Another row is selected; its thread has not opened yet.
                inbox.session.cursor_id = Some("another thread".into());
                inbox.copy_sender_address(cx);
            })
            .unwrap();
        assert!(app.read_from_clipboard().is_none());
    }

    pub(super) fn dispatch_reader_keys(
        app: &mut gpui::TestAppContext,
        inbox: gpui::WindowHandle<super::Inbox>,
        keys: &str,
    ) {
        for key in keys.split_whitespace() {
            // GPUI's simulated IME turns "enter" into a newline. The
            // equivalent "return" keeps the named key for dispatch.
            let key = if key == "enter" { "return" } else { key };
            app.dispatch_keystroke(inbox.into(), Keystroke::parse(key).unwrap());
        }
    }

    fn assert_reader_copy(
        app: &mut gpui::TestAppContext,
        inbox: gpui::WindowHandle<super::Inbox>,
        text: Option<&str>,
        notice: &str,
    ) {
        assert_eq!(
            app.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            text
        );
        inbox
            .update(app, |inbox, _, _| {
                assert_eq!(
                    inbox
                        .session
                        .status_notice()
                        .map(|toast| toast.text.as_str()),
                    Some(notice)
                );
            })
            .unwrap();
    }

    #[test]
    fn the_copy_selection_chord_yanks_and_says_so_on_the_key_frame() {
        let (mut app, inbox, _) = visual_reader(&["The tide is rising."]);
        type_reader_keys(&mut app, inbox, "vll");
        dispatch_reader_keys(&mut app, inbox, "space y y");
        assert_reader_copy(&mut app, inbox, Some("The"), "Copied");
    }

    #[test]
    fn the_copy_link_chord_uses_the_visual_head_or_shows_the_focus_binding() {
        use crate::keymap::{Action, KeyId};

        let target = "https://example.test/tide";
        let (mut app, inbox, _) = visual_reader(&[target]);
        type_reader_keys(&mut app, inbox, "v");
        dispatch_reader_keys(&mut app, inbox, "space y l");
        assert_reader_copy(&mut app, inbox, Some(target), "Copied link");

        inbox
            .update(&mut app, |inbox, _, _| {
                inbox.reader_selection.clear();
                let binding = inbox
                    .session
                    .keymap
                    .bindings
                    .iter_mut()
                    .find(|binding| binding.action == Action::FocusLinks)
                    .unwrap();
                binding.keys = vec![KeyId::Alt('t')];
            })
            .unwrap();
        dispatch_reader_keys(&mut app, inbox, "space y l");
        assert_reader_copy(&mut app, inbox, Some(target), "No link focused · alt-t");
    }

    #[test]
    fn the_recipients_and_subject_copy_from_the_loaded_reader_on_the_key_frame() {
        let (mut app, inbox, _) = visual_reader(&["Body"]);
        inbox
            .update(&mut app, |inbox, window, cx| {
                let mut newer = inbox.session.messages.pop().unwrap();
                newer.recipients = None;
                let mut focused = newer.clone();
                focused.id = "older@example.test".into();
                focused.recipients = Some(crate::present::RecipientLine {
                    short: String::new(),
                    hidden: 0,
                    bcc: None,
                    names: Vec::new(),
                    budget: 0,
                    groups: [
                        ("to", Some("Lovelace, Ada"), "ada@example.test"),
                        ("cc", Some("Grace \"Amazing\" Hopper"), "grace@example.test"),
                        ("bcc", None, "archive@example.test"),
                    ]
                    .into_iter()
                    .map(|(label, name, email)| crate::present::RecipientGroup {
                        label,
                        addresses: vec![fell_core::Address {
                            name: name.map(str::to_owned),
                            email: email.into(),
                        }],
                        people: Vec::new(),
                        only_you: label == "bcc",
                    })
                    .collect(),
                });
                inbox.session.set_messages(vec![focused, newer]);
                inbox.session.message_cursor = 0;
                inbox.session.threads[0].subject = "Tide report".into();
                window.focus(&inbox.focus);
                cx.notify();
            })
            .unwrap();
        // Nothing selected: say so, with the key that selects.
        dispatch_reader_keys(&mut app, inbox, "space y y");
        assert_reader_copy(&mut app, inbox, None, "No text selected · v");
        dispatch_reader_keys(&mut app, inbox, "space y r");
        assert_reader_copy(
            &mut app,
            inbox,
            Some(
                r#""Lovelace, Ada" <ada@example.test>, "Grace \"Amazing\" Hopper" <grace@example.test>"#,
            ),
            "Copied 2 addresses · bcc left out",
        );
        inbox
            .update(&mut app, |inbox, _, _| {
                inbox.session.messages[0]
                    .recipients
                    .as_mut()
                    .unwrap()
                    .groups
                    .truncate(1);
            })
            .unwrap();
        dispatch_reader_keys(&mut app, inbox, "space y r");
        assert_reader_copy(
            &mut app,
            inbox,
            Some(r#""Lovelace, Ada" <ada@example.test>"#),
            "Copied 1 address",
        );
        dispatch_reader_keys(&mut app, inbox, "space y s");
        assert_reader_copy(&mut app, inbox, Some("Tide report"), "Copied subject");
        // A draft's header copies as any message's does, and the subject
        // keeps every character the button would copy.
        inbox
            .update(&mut app, |inbox, _, _| {
                inbox.session.threads[0].draft = Some("draft-1".into());
                inbox.session.threads[0].subject = "Pair \u{1f469}\u{200d}\u{1f4bb} review".into();
            })
            .unwrap();
        dispatch_reader_keys(&mut app, inbox, "space y r");
        assert_reader_copy(
            &mut app,
            inbox,
            Some(r#""Lovelace, Ada" <ada@example.test>"#),
            "Copied 1 address",
        );
        dispatch_reader_keys(&mut app, inbox, "space y s");
        assert_reader_copy(
            &mut app,
            inbox,
            Some("Pair \u{1f469}\u{200d}\u{1f4bb} review"),
            "Copied subject",
        );
        inbox
            .update(&mut app, |inbox, _, _| {
                inbox.session.threads[0].draft = None;
                inbox.session.threads[0].subject = "Tide report".into();
                inbox.session.cursor_id = Some("still loading".into());
            })
            .unwrap();
        let last = "Pair \u{1f469}\u{200d}\u{1f4bb} review";
        dispatch_reader_keys(&mut app, inbox, "space y s");
        assert_reader_copy(&mut app, inbox, Some(last), "No subject to copy");
        dispatch_reader_keys(&mut app, inbox, "space y r");
        assert_reader_copy(&mut app, inbox, Some(last), "No recipients to copy");
    }

    #[test]
    fn the_address_picker_copies_the_highlighted_address_on_enter() {
        let (mut app, inbox, _) = visual_reader(&["Body"]);
        inbox
            .update(&mut app, |inbox, window, _| {
                let mut first = inbox.session.messages.last().unwrap().clone();
                first.id = "first@example.test".into();
                first.email = "ada@example.test".into();
                first.recipients = None;
                let mut last = first.clone();
                last.id = "last@example.test".into();
                last.email = "grace@example.test".into();
                inbox.session.set_messages(vec![first, last]);
                window.focus(&inbox.focus);
            })
            .unwrap();
        dispatch_reader_keys(&mut app, inbox, "space y p down enter");
        assert_reader_copy(
            &mut app,
            inbox,
            Some("grace@example.test"),
            "Copied grace@example.test",
        );
        inbox
            .update(&mut app, |inbox, _, _| {
                assert_eq!(inbox.session.overlay, super::Overlay::None);
                inbox.open_thread = None;
            })
            .unwrap();
        dispatch_reader_keys(&mut app, inbox, "space y p");
        assert_reader_copy(
            &mut app,
            inbox,
            Some("grace@example.test"),
            "No conversation open",
        );
    }

    /// The inbox with its latest message open in the reader, showing
    /// `blocks` as plain text, and the reader holding the keys.
    fn visual_reader(
        blocks: &[&str],
    ) -> (
        gpui::TestAppContext,
        gpui::WindowHandle<super::Inbox>,
        String,
    ) {
        use super::{BodyBlock, Pane, Rich};

        let (mut app, inbox) = pending_inbox();
        let id = inbox
            .update(&mut app, |inbox, _, cx| {
                let message = inbox.session.messages.last_mut().unwrap();
                message.expanded = true;
                message.body_state = fell_core::BodyState::Stored;
                message.reader_parts = fell_core::ReaderParts::Ready;
                message.rich = Rich::Plain;
                message.body.blocks = blocks
                    .iter()
                    .map(|text| BodyBlock::Text((*text).into()))
                    .collect();
                let id = message.id.clone();
                inbox.session.pane = Pane::Conversation;
                inbox.session.message_cursor = inbox.session.messages.len() - 1;
                cx.notify();
                id
            })
            .unwrap();
        let handle: gpui::AnyWindowHandle = inbox.into();
        handle
            .update(&mut app, |_, window, cx| window.draw(cx).clear())
            .unwrap();
        (app, inbox, id)
    }

    const HEADER_SUBJECT: &str = "Tide report";
    const HEADER_BODY: &str = "The tide is rising.";
    const RECIPIENT_ADDRESS: &str = " <beatrice@example.test>";

    fn header_reader() -> (
        gpui::TestAppContext,
        gpui::WindowHandle<super::Inbox>,
        String,
    ) {
        let (store, _) = super::StoreClient::spawn(
            || (fell_core::Store::open_in_memory().unwrap(), ()),
            futures::channel::mpsc::unbounded().0,
        );
        // Keep mailbox updates from replacing the reader fixture.
        store.stop().unwrap().join().unwrap();
        let (mut app, inbox) = pending_inbox_with_store(Some(store));
        app.run_until_parked();
        let id = inbox
            .update(&mut app, |inbox, _, cx| {
                inbox.motion = super::InboxMotion::new(motion::Motion::new(false));
                let mut message = inbox.session.messages.pop().unwrap();
                message.expanded = true;
                message.body_state = fell_core::BodyState::Stored;
                message.reader_parts = fell_core::ReaderParts::Ready;
                message.rich = super::Rich::Plain;
                message.body.blocks = vec![super::BodyBlock::Text(HEADER_BODY.into())];
                inbox.session.loading = false;
                inbox.session.pane = super::Pane::Conversation;
                inbox.session.message_cursor = 0;
                inbox.session.threads[0].subject = HEADER_SUBJECT.into();
                message.sender = "Ada Lovelace".into();
                message.sender_name = Some("Ada Lovelace".into());
                message.email = "ada@example.test".into();
                message.recipients = Some(crate::present::RecipientLine {
                    short: "to me".into(),
                    hidden: 0,
                    bcc: None,
                    names: vec![("to", vec!["me".into()])],
                    budget: 1,
                    groups: vec![crate::present::RecipientGroup {
                        label: "to",
                        people: vec![format!("me{RECIPIENT_ADDRESS}")],
                        addresses: vec![fell_core::Address {
                            name: Some("Beatrice Webb".into()),
                            email: "beatrice@example.test".into(),
                        }],
                        only_you: false,
                    }],
                });
                let id = message.id.clone();
                inbox.session.set_messages(vec![message]);
                inbox.settle_pending_bodies();
                cx.notify();
                id
            })
            .unwrap();
        draw_header_reader(&mut app, inbox);
        (app, inbox, id)
    }

    fn draw_header_reader(app: &mut gpui::TestAppContext, inbox: gpui::WindowHandle<super::Inbox>) {
        let handle: gpui::AnyWindowHandle = inbox.into();
        handle
            .update(app, |_, window, cx| window.draw(cx).clear())
            .unwrap();
    }

    fn header_point(
        app: &mut gpui::TestAppContext,
        inbox: gpui::WindowHandle<super::Inbox>,
        text: &str,
        offset: usize,
    ) -> gpui::Point<gpui::Pixels> {
        inbox
            .update(app, |inbox, window, _| {
                inbox
                    .reader_selection
                    .point_in_text(text, offset, window)
                    .unwrap_or_else(|| {
                        panic!(
                            "missing {text:?} from {:?}",
                            inbox.reader_selection.leaf_texts()
                        )
                    })
            })
            .unwrap()
    }

    fn click_header(
        visual: &mut gpui::VisualTestContext,
        position: gpui::Point<gpui::Pixels>,
        click_count: usize,
    ) {
        let button = gpui::MouseButton::Left;
        visual.simulate_event(gpui::MouseDownEvent {
            position,
            button,
            click_count,
            ..Default::default()
        });
        visual.simulate_event(gpui::MouseUpEvent {
            position,
            button,
            click_count,
            ..Default::default()
        });
    }

    /// Hover `text`, and return the copy button that shows for it.
    fn hover_copy_button(
        app: &mut gpui::TestAppContext,
        inbox: gpui::WindowHandle<super::Inbox>,
        visual: &mut gpui::VisualTestContext,
        text: &str,
    ) -> (crate::render::CopyTarget, gpui::Point<gpui::Pixels>) {
        let over = header_point(app, inbox, text, 1);
        visual.simulate_mouse_move(over, None, Modifiers::default());
        draw_header_reader(app, inbox);
        let (target, rect) = inbox
            .update(app, |inbox, _, _| inbox.reader_selection.copy_button())
            .unwrap()
            .unwrap_or_else(|| panic!("no copy button over {text:?}"));
        (target, rect.center())
    }

    /// Click at `position`, and read the clipboard and the status notice
    /// before anything draws. The copy runs inside the release itself;
    /// GPUI's test input settles pending work after each event.
    fn click_and_read_now(
        app: &mut gpui::TestAppContext,
        inbox: gpui::WindowHandle<super::Inbox>,
        position: gpui::Point<gpui::Pixels>,
    ) -> (Option<String>, String) {
        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), app);
        visual.simulate_click(position, Modifiers::default());
        let clipboard = app
            .read_from_clipboard()
            .and_then(|clipboard| clipboard.text());
        (clipboard, notice(app, inbox))
    }

    fn notice(app: &mut gpui::TestAppContext, inbox: gpui::WindowHandle<super::Inbox>) -> String {
        inbox
            .update(app, |inbox, _, _| {
                inbox.session.toast.as_ref().map(|toast| toast.text.clone())
            })
            .unwrap()
            .unwrap_or_default()
    }

    #[test]
    fn copy_buttons_copy_the_sender_a_recipient_and_the_subject_on_the_click() {
        let (mut app, inbox, id) = header_reader();
        inbox
            .update(&mut app, |inbox, _, cx| {
                inbox.session.toggle_recipients(0);
                cx.notify();
            })
            .unwrap();
        draw_header_reader(&mut app, inbox);
        let open = |app: &mut gpui::TestAppContext| {
            inbox
                .update(app, |inbox, _, _| inbox.session.recipients_are_open(&id))
                .unwrap()
        };
        assert!(open(&mut app));
        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), &app);
        // Nothing shows at rest.
        assert!(
            inbox
                .update(&mut app, |inbox, _, _| inbox.reader_selection.copy_button())
                .unwrap()
                .is_none()
        );

        for (text, copied, said) in [
            (
                "Ada Lovelace",
                "ada@example.test",
                "Copied ada@example.test",
            ),
            (
                "ada@example.test",
                "ada@example.test",
                "Copied ada@example.test",
            ),
            (
                "me",
                "beatrice@example.test",
                "Copied beatrice@example.test",
            ),
            (HEADER_SUBJECT, HEADER_SUBJECT, "Copied subject"),
        ] {
            let (_, button) = hover_copy_button(&mut app, inbox, &mut visual, text);
            app.write_to_clipboard(gpui::ClipboardItem::new_string(String::new()));
            // Copied, and said so, within the click itself: nothing runs
            // between the release and these reads.
            let (clipboard, shown) = click_and_read_now(&mut app, inbox, button);
            assert_eq!(clipboard.as_deref(), Some(copied), "{text}");
            assert_eq!(shown, said, "{text}");
            // The button takes the click: no selection starts beneath it,
            // and the recipient row stays as it was.
            app.executor().run_until_parked();
            draw_header_reader(&mut app, inbox);
            assert!(open(&mut app), "{text}");
            assert!(
                !inbox
                    .update(&mut app, |inbox, _, _| inbox.reader_selection.is_active())
                    .unwrap(),
                "{text}"
            );
        }

        // Away from the header, the button goes.
        let body = header_point(&mut app, inbox, HEADER_BODY, 4);
        visual.simulate_mouse_move(body, None, Modifiers::default());
        draw_header_reader(&mut app, inbox);
        assert!(
            inbox
                .update(&mut app, |inbox, _, _| inbox.reader_selection.copy_button())
                .unwrap()
                .is_none()
        );
    }

    fn read_primary(app: &gpui::TestAppContext) -> Option<String> {
        app.update(|cx| cx.read_from_primary())
            .and_then(|item| item.text())
    }

    fn forget_copies(app: &mut gpui::TestAppContext) {
        app.update(|cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(String::new()));
            cx.write_to_primary(gpui::ClipboardItem::new_string(String::new()));
        });
    }

    fn type_leader_chord(
        app: &mut gpui::TestAppContext,
        inbox: gpui::WindowHandle<super::Inbox>,
        keys: &str,
    ) {
        inbox
            .update(app, |inbox, window, cx| {
                inbox.on_key_down(
                    &gpui::KeyDownEvent {
                        keystroke: stroke("space", " ", false),
                        is_held: false,
                    },
                    window,
                    cx,
                );
            })
            .unwrap();
        type_reader_keys(app, inbox, keys);
    }

    /// #404: every copy also sets the primary selection, for middle-click.
    #[test]
    fn every_copy_path_sets_the_clipboard_and_the_primary_selection() {
        let (mut app, inbox, _) = header_reader();
        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), &app);
        let check = |app: &mut gpui::TestAppContext, expected: &str, path: &str| {
            assert_eq!(clipboard_text(app).as_deref(), Some(expected), "{path}");
            assert_eq!(read_primary(app).as_deref(), Some(expected), "{path}");
        };

        let word = header_point(&mut app, inbox, HEADER_BODY, 5);
        click_header(&mut visual, word, 2);
        forget_copies(&mut app);
        type_reader_keys(&mut app, inbox, "^c");
        check(&mut app, "tide", "ctrl-c");

        forget_copies(&mut app);
        inbox
            .update(&mut app, |inbox, _, cx| {
                inbox.menu_item(&super::reader_selection::MenuItem::Copy, cx)
            })
            .unwrap();
        check(&mut app, "tide", "right-click Copy");

        forget_copies(&mut app);
        inbox
            .update(&mut app, |inbox, _, cx| {
                inbox.menu_item(
                    &super::reader_selection::MenuItem::CopyText(
                        "Ada Lovelace <ada@example.test>".into(),
                        "Copied".into(),
                    ),
                    cx,
                )
            })
            .unwrap();
        check(
            &mut app,
            "Ada Lovelace <ada@example.test>",
            "right-click Copy name and address",
        );

        let (_, button) = hover_copy_button(&mut app, inbox, &mut visual, "Ada Lovelace");
        forget_copies(&mut app);
        visual.simulate_click(button, Modifiers::default());
        check(&mut app, "ada@example.test", "copy button");

        forget_copies(&mut app);
        type_leader_chord(&mut app, inbox, "ya");
        check(&mut app, "ada@example.test", "space y a");
        forget_copies(&mut app);
        type_leader_chord(&mut app, inbox, "ys");
        check(&mut app, HEADER_SUBJECT, "space y s");
    }

    /// An address that is nothing but controls offers no copy button, so a
    /// click can never write an empty clipboard.
    #[test]
    fn an_address_with_nothing_safe_to_copy_shows_no_button() {
        let (mut app, inbox, _) = header_reader();
        inbox
            .update(&mut app, |inbox, _, cx| {
                inbox.session.messages[0].email = "\u{202e}".into();
                cx.notify();
            })
            .unwrap();
        draw_header_reader(&mut app, inbox);
        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), &app);
        let over = header_point(&mut app, inbox, "Ada Lovelace", 1);
        visual.simulate_mouse_move(over, None, Modifiers::default());
        draw_header_reader(&mut app, inbox);
        assert!(
            inbox
                .update(&mut app, |inbox, _, _| inbox.reader_selection.copy_button())
                .unwrap()
                .is_none()
        );
        // The subject still offers one.
        let (_, _) = hover_copy_button(&mut app, inbox, &mut visual, HEADER_SUBJECT);
    }

    /// An address with a direction override copies, and is named in the
    /// notice, the same way from every path: without the override.
    #[test]
    fn every_address_copy_path_drops_direction_overrides() {
        let (mut app, inbox, _) = header_reader();
        inbox
            .update(&mut app, |inbox, window, cx| {
                let message = &mut inbox.session.messages[0];
                message.email = "ada\u{202e}@example.test".into();
                let group = &mut message.recipients.as_mut().unwrap().groups[0];
                group.addresses[0].email = "bea\u{202e}trice@example.test".into();
                inbox.session.toggle_recipients(0);
                window.focus(&inbox.focus);
                cx.notify();
            })
            .unwrap();
        draw_header_reader(&mut app, inbox);
        let check = |app: &mut gpui::TestAppContext, expected: &str, path: &str| {
            assert_eq!(clipboard_text(app).as_deref(), Some(expected), "{path}");
            assert_eq!(read_primary(app).as_deref(), Some(expected), "{path}");
            assert_eq!(notice(app, inbox), format!("Copied {expected}"), "{path}");
        };

        type_leader_chord(&mut app, inbox, "ya");
        check(&mut app, "ada@example.test", "space y a");

        type_leader_chord(&mut app, inbox, "yr");
        assert_eq!(
            clipboard_text(&app).as_deref(),
            Some("Beatrice Webb <beatrice@example.test>"),
            "space y r"
        );

        type_leader_chord(&mut app, inbox, "yp");
        let shown = inbox
            .update(&mut app, |inbox, _, _| {
                inbox
                    .session
                    .picker_choices()
                    .into_iter()
                    .map(|choice| choice.name)
                    .collect::<Vec<_>>()
            })
            .unwrap();
        assert_eq!(shown, ["ada@example.test", "beatrice@example.test"]);
        dispatch_reader_keys(&mut app, inbox, "enter");
        check(&mut app, "ada@example.test", "picker");

        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), &app);
        for (text, expected) in [
            ("Ada Lovelace", "ada@example.test"),
            ("me", "beatrice@example.test"),
        ] {
            let (target, button) = hover_copy_button(&mut app, inbox, &mut visual, text);
            visual.simulate_click(button, Modifiers::default());
            check(&mut app, expected, "copy button");
            let super::reader_selection::MenuItem::CopyText(menu, said) =
                super::reader_selection::copy_rows(&target).swap_remove(0).1
            else {
                panic!("no Copy address row");
            };
            assert_eq!(
                (menu.as_str(), said),
                (expected, format!("Copied {expected}"))
            );
        }
    }

    /// #404: a reply quotes only the selected text. A copy button beside
    /// the header takes its click without letting go of that selection.
    #[test]
    fn a_copy_button_keeps_the_selection_a_reply_quotes() {
        let (mut app, inbox, id) = header_reader();
        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), &app);
        let word = header_point(&mut app, inbox, HEADER_BODY, 5);
        click_header(&mut visual, word, 2);
        let (_, button) = hover_copy_button(&mut app, inbox, &mut visual, "Ada Lovelace");
        visual.simulate_click(button, Modifiers::default());
        draw_header_reader(&mut app, inbox);
        let (selected, excerpt) = inbox
            .update(&mut app, |inbox, _, _| {
                (inbox.reader_selection.text(), inbox.reply_excerpt(&id))
            })
            .unwrap();
        assert_eq!(selected.as_deref(), Some("tide"));
        let (lines, _) = excerpt.expect("the reply quotes the selection");
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            ["tide"]
        );
    }

    /// The same person in two messages: the button goes beside the row
    /// the pointer is on.
    #[test]
    fn a_repeated_sender_gets_the_button_on_the_row_under_the_pointer() {
        let (mut app, inbox, _) = header_reader();
        inbox
            .update(&mut app, |inbox, _, cx| {
                let first = inbox.session.messages[0].clone();
                let second = crate::present::ConvMessage {
                    id: format!("{}-again", first.id),
                    ..first.clone()
                };
                inbox.session.set_messages(vec![first, second]);
                inbox.session.message_cursor = 1;
                cx.notify();
            })
            .unwrap();
        draw_header_reader(&mut app, inbox);
        draw_header_reader(&mut app, inbox);
        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), &app);
        for nth in [1, 0] {
            let over = inbox
                .update(&mut app, |inbox, window, _| {
                    inbox
                        .reader_selection
                        .nth_point_in_text("Ada Lovelace", nth, 1, window)
                })
                .unwrap()
                .unwrap_or_else(|| panic!("no sender {nth}"));
            visual.simulate_mouse_move(over, None, Modifiers::default());
            draw_header_reader(&mut app, inbox);
            let (_, rect) = inbox
                .update(&mut app, |inbox, _, _| inbox.reader_selection.copy_button())
                .unwrap()
                .unwrap_or_else(|| panic!("no button on sender {nth}"));
            assert!(
                (rect.center().y - over.y).abs() < gpui::px(4.),
                "sender {nth}: button at {:?}, pointer at {:?}",
                rect.center(),
                over
            );
        }
    }

    fn dispatch_now<E: gpui::InputEvent>(
        app: &mut gpui::TestAppContext,
        inbox: gpui::WindowHandle<super::Inbox>,
        event: E,
    ) {
        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), app);
        visual.simulate_event(event);
        draw_header_reader(app, inbox);
    }

    #[test]
    fn the_copy_button_answers_a_right_click_and_closes_an_open_menu() {
        let (mut app, inbox, _) = header_reader();
        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), &app);
        let (target, button) = hover_copy_button(&mut app, inbox, &mut visual, "Ada Lovelace");
        let menu = |app: &mut gpui::TestAppContext| {
            inbox
                .update(app, |inbox, _, _| {
                    inbox
                        .reader_selection
                        .menu_open()
                        .then(|| inbox.reader_selection.menu_copy_target())
                        .flatten()
                })
                .unwrap()
        };
        // A right-click on the button is one on its person.
        dispatch_now(
            &mut app,
            inbox,
            gpui::MouseDownEvent {
                position: button,
                button: gpui::MouseButton::Right,
                click_count: 1,
                ..Default::default()
            },
        );
        assert_eq!(menu(&mut app), Some(target));
        // A click on the button copies and lets go of the menu.
        let (clipboard, _) = click_and_read_now(&mut app, inbox, button);
        assert_eq!(clipboard.as_deref(), Some("ada@example.test"));
        draw_header_reader(&mut app, inbox);
        assert_eq!(menu(&mut app), None);
    }

    #[test]
    fn leaving_the_window_lets_the_copy_button_go() {
        let (mut app, inbox, _) = header_reader();
        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), &app);
        let (_, button) = hover_copy_button(&mut app, inbox, &mut visual, "Ada Lovelace");
        dispatch_now(
            &mut app,
            inbox,
            gpui::MouseExitEvent {
                position: button,
                pressed_button: None,
                modifiers: Modifiers::default(),
            },
        );
        draw_header_reader(&mut app, inbox);
        assert!(
            inbox
                .update(&mut app, |inbox, _, _| inbox.reader_selection.copy_button())
                .unwrap()
                .is_none()
        );
    }

    /// A row that comes to name someone else while its button shows copies
    /// who it names now.
    #[test]
    fn a_shown_copy_button_follows_its_row_when_the_person_changes() {
        let (mut app, inbox, _) = header_reader();
        inbox
            .update(&mut app, |inbox, _, cx| {
                inbox.session.toggle_recipients(0);
                cx.notify();
            })
            .unwrap();
        draw_header_reader(&mut app, inbox);
        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), &app);
        let (_, button) = hover_copy_button(&mut app, inbox, &mut visual, "me");
        inbox
            .update(&mut app, |inbox, _, cx| {
                let group = &mut inbox.session.messages[0]
                    .recipients
                    .as_mut()
                    .unwrap()
                    .groups[0];
                group.addresses[0].email = "bea@example.test".into();
                cx.notify();
            })
            .unwrap();
        draw_header_reader(&mut app, inbox);
        let (clipboard, _) = click_and_read_now(&mut app, inbox, button);
        assert_eq!(clipboard.as_deref(), Some("bea@example.test"));
    }

    #[test]
    fn a_drag_across_the_header_shows_no_copy_button() {
        let (mut app, inbox, _) = header_reader();
        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), &app);
        let body = header_point(&mut app, inbox, HEADER_BODY, 4);
        let sender = header_point(&mut app, inbox, "Ada Lovelace", 2);
        let button = gpui::MouseButton::Left;
        visual.simulate_mouse_down(body, button, Modifiers::default());
        visual.simulate_mouse_move(sender, button, Modifiers::default());
        draw_header_reader(&mut app, inbox);
        assert!(
            inbox
                .update(&mut app, |inbox, _, _| inbox.reader_selection.copy_button())
                .unwrap()
                .is_none()
        );
        visual.simulate_mouse_up(sender, button, Modifiers::default());
    }

    #[test]
    fn right_click_on_a_person_offers_them_whole_beside_the_word() {
        let (mut app, inbox, _) = header_reader();
        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), &app);
        let sender = header_point(&mut app, inbox, "Ada Lovelace", 2);
        visual.simulate_mouse_move(sender, None, Modifiers::default());
        draw_header_reader(&mut app, inbox);
        visual.simulate_event(gpui::MouseDownEvent {
            position: sender,
            button: gpui::MouseButton::Right,
            click_count: 1,
            ..Default::default()
        });
        visual.simulate_event(gpui::MouseUpEvent {
            position: sender,
            button: gpui::MouseButton::Right,
            click_count: 1,
            ..Default::default()
        });
        draw_header_reader(&mut app, inbox);
        let (target, text) = inbox
            .update(&mut app, |inbox, _, _| {
                (
                    inbox.reader_selection.menu_copy_target(),
                    inbox.reader_selection.text(),
                )
            })
            .unwrap();
        assert_eq!(
            target,
            Some(crate::render::CopyTarget::person(
                Some("Ada Lovelace"),
                "ada@example.test"
            ))
        );
        // The word under the pointer is selected too, as on any text.
        assert_eq!(text.as_deref(), Some("Ada"));
        assert!(
            inbox
                .update(&mut app, |inbox, _, _| inbox.reader_selection.menu_open())
                .unwrap()
        );
    }

    #[test]
    fn selecting_the_subject_keeps_the_focused_reply_target() {
        let (mut app, inbox, current) = header_reader();
        inbox
            .update(&mut app, |inbox, _, cx| {
                let mut earlier = inbox.session.messages[0].clone();
                earlier.id = "earlier-message".into();
                earlier.sender = "Earlier sender".into();
                earlier.body.blocks = vec![super::BodyBlock::Text("Earlier message body.".into())];
                inbox.session.messages.insert(0, earlier);
                inbox.session.message_cursor = 1;
                cx.notify();
            })
            .unwrap();
        draw_header_reader(&mut app, inbox);

        let subject = header_point(&mut app, inbox, HEADER_SUBJECT, 2);
        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), &app);
        click_header(&mut visual, subject, 3);
        inbox
            .update(&mut app, |inbox, _, _| {
                assert_eq!(inbox.session.reply_target().unwrap().id, current);
                assert_eq!(
                    inbox
                        .reader_selection
                        .group()
                        .as_ref()
                        .map(|id| id.as_str()),
                    Some(current.as_str())
                );
            })
            .unwrap();
        let from = header_point(&mut app, inbox, HEADER_SUBJECT, 0)
            + gpui::point(gpui::px(0.5), gpui::px(0.));
        let to = header_point(&mut app, inbox, HEADER_BODY, HEADER_BODY.len());
        let button = gpui::MouseButton::Left;
        visual.simulate_mouse_down(from, button, Modifiers::default());
        visual.simulate_mouse_move(to, button, Modifiers::default());
        visual.simulate_mouse_up(to, button, Modifiers::default());
        type_reader_keys(&mut app, inbox, "^c");
        assert_eq!(
            clipboard_text(&app).as_deref(),
            Some(
                "Tide report\nFrom: Ada Lovelace <ada@example.test>\nTo: me\n\nThe tide is rising."
            )
        );
    }

    #[test]
    fn copying_a_whole_clipped_sender_field_keeps_the_full_address() {
        let (mut app, inbox, _) = header_reader();
        let email = format!("{}@example.test", "m".repeat(64));
        inbox
            .update(&mut app, |inbox, _, cx| {
                let message = &mut inbox.session.messages[0];
                message.sender = "Ada".into();
                message.email.clone_from(&email);
                cx.notify();
            })
            .unwrap();
        draw_header_reader(&mut app, inbox);
        inbox
            .update(&mut app, |inbox, _, _| {
                assert!(
                    inbox
                        .reader_selection
                        .leaf_texts()
                        .iter()
                        .any(|text| { text.contains('…') && text.ends_with("@example.test") })
                );
            })
            .unwrap();

        let sender = header_point(&mut app, inbox, "Ada", 1);
        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), &app);
        click_header(&mut visual, sender, 3);
        type_reader_keys(&mut app, inbox, "^c");
        assert_eq!(clipboard_text(&app), Some(format!("From: Ada <{email}>")));
    }

    #[test]
    fn message_header_drag_copies_through_the_body_and_sets_primary_selection() {
        let (mut app, inbox, _) = header_reader();
        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), &app);
        let summary = header_point(&mut app, inbox, "to me", 4);
        visual.simulate_click(summary, Modifiers::default());
        draw_header_reader(&mut app, inbox);
        let from = header_point(&mut app, inbox, HEADER_SUBJECT, 0)
            + gpui::point(gpui::px(0.5), gpui::px(0.));
        let to = header_point(&mut app, inbox, HEADER_BODY, HEADER_BODY.len());
        let button = gpui::MouseButton::Left;
        visual.simulate_mouse_down(from, button, Modifiers::default());
        visual.simulate_mouse_move(to, button, Modifiers::default());
        visual.simulate_mouse_up(to, button, Modifiers::default());
        let expected = "Tide report\nFrom: Ada Lovelace <ada@example.test>\nTo: me <beatrice@example.test>\n\nThe tide is rising.";
        assert_eq!(
            visual
                .update(|_, cx| cx.read_from_primary())
                .and_then(|item| item.text())
                .as_deref(),
            Some(expected)
        );
        type_reader_keys(&mut app, inbox, "^c");
        assert_eq!(clipboard_text(&app).as_deref(), Some(expected));

        // The existing selection also drives the reader's Copy menu.
        visual.simulate_mouse_down(from, gpui::MouseButton::Right, Modifiers::default());
        draw_header_reader(&mut app, inbox);
        assert!(
            inbox
                .update(&mut app, |inbox, _, _| inbox.reader_selection.menu_open())
                .unwrap()
        );
    }

    #[test]
    fn a_clipped_recipient_summary_keeps_bcc_names_separate_from_the_disclosure_hint() {
        let account = crate::fixtures::fixture_account();
        let store = fell_core::Store::open_in_memory().unwrap();
        store.upsert_account(&account).unwrap();
        crate::fixtures::seed_if_empty(&store, &account).unwrap();
        let thread = &store.list_threads(&account.id).unwrap()[0].thread_id;
        let mut message = store
            .thread_messages(&account.id, thread)
            .unwrap()
            .remove(0);
        let address = |name: &str, email: &str| fell_core::Address {
            name: Some(name.into()),
            email: email.into(),
        };
        message.headers.from.email.clone_from(&account.email);
        message.to = vec![
            address(&"Long Recipient ".repeat(12), "first@example.test"),
            address("Second", "second@example.test"),
        ];
        message.cc.clear();
        message.bcc = vec![
            address("Riya", "riya@example.test"),
            address("Ada", "ada@example.test"),
            address("Maya", "maya@example.test"),
        ];
        let recipients = crate::present::recipient_line(&message, &account.email).unwrap();
        let (_, tail, hidden) = crate::present::fit_recipients(&recipients, |_, _| false);
        assert_eq!(hidden, 1);
        assert_eq!(tail, " +1 more · bcc Riya +2 · q");

        let (mut app, inbox, _) = header_reader();
        app.simulate_window_resize(inbox.into(), gpui::size(gpui::px(440.), gpui::px(720.)));
        inbox
            .update(&mut app, |inbox, _, cx| {
                inbox.session.messages[0].recipients = Some(recipients);
                cx.notify();
            })
            .unwrap();
        draw_header_reader(&mut app, inbox);

        let leaves = inbox
            .update(&mut app, |inbox, _, _| inbox.reader_selection.leaf_texts())
            .unwrap();
        assert!(
            leaves
                .iter()
                .any(|text| text.starts_with("to Long Recipient") && text.ends_with('…')),
            "expected a clipped To label in {leaves:?}"
        );
        // A failed suffix match would leave the count and key hint in this
        // selectable leaf, then paint them again after it.
        assert_eq!(
            leaves
                .iter()
                .filter(|text| text.starts_with("bcc "))
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["bcc Riya"]
        );
    }

    #[test]
    fn each_recipient_click_toggles_the_row_on_release() {
        let (mut app, inbox, id) = header_reader();
        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), &app);
        let summary = header_point(&mut app, inbox, "to me", 4);
        let button = gpui::MouseButton::Left;

        visual.simulate_mouse_down(summary, button, Modifiers::default());
        inbox
            .update(&mut app, |inbox, _, _| {
                assert!(!inbox.session.recipients_are_open(&id));
            })
            .unwrap();
        visual.simulate_mouse_up(summary, button, Modifiers::default());
        inbox
            .update(&mut app, |inbox, _, _| {
                assert!(inbox.session.recipients_are_open(&id));
                assert_eq!(inbox.reader_selection.text(), None);
            })
            .unwrap();

        // The same pointer position is still on the To row after it opens.
        // The second click folds it, and the third opens it again.
        for (count, open) in [(2, false), (3, true)] {
            draw_header_reader(&mut app, inbox);
            click_header(&mut visual, summary, count);
            inbox
                .update(&mut app, |inbox, _, _| {
                    assert_eq!(inbox.session.recipients_are_open(&id), open);
                    assert_eq!(inbox.reader_selection.text(), None);
                })
                .unwrap();
        }

        draw_header_reader(&mut app, inbox);
        let address = header_point(&mut app, inbox, RECIPIENT_ADDRESS, 5);
        visual.simulate_click(address, Modifiers::default());
        inbox
            .update(&mut app, |inbox, _, _| {
                assert!(!inbox.session.recipients_are_open(&id));
            })
            .unwrap();
    }

    #[test]
    fn a_second_click_on_a_folded_away_recipient_reopens_the_row() {
        let (mut app, inbox, id) = header_reader();
        let cc_address = "Clara <clara@example.test>";
        inbox
            .update(&mut app, |inbox, _, cx| {
                inbox.session.messages[0]
                    .recipients
                    .as_mut()
                    .unwrap()
                    .groups
                    .push(crate::present::RecipientGroup {
                        label: "cc",
                        people: vec![cc_address.into()],
                        addresses: vec![fell_core::Address {
                            name: Some("Clara".into()),
                            email: "clara@example.test".into(),
                        }],
                        only_you: false,
                    });
                inbox.session.toggle_recipients(0);
                cx.notify();
            })
            .unwrap();
        draw_header_reader(&mut app, inbox);

        let cc = header_point(&mut app, inbox, "Clara", 2);
        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), &app);
        click_header(&mut visual, cc, 1);
        inbox
            .update(&mut app, |inbox, _, _| {
                assert!(!inbox.session.recipients_are_open(&id));
            })
            .unwrap();
        draw_header_reader(&mut app, inbox);

        click_header(&mut visual, cc, 2);
        inbox
            .update(&mut app, |inbox, _, _| {
                assert!(inbox.session.recipients_are_open(&id));
                assert_eq!(inbox.reader_selection.text(), None);
            })
            .unwrap();
    }

    #[test]
    fn dragging_recipient_text_selects_it_without_expanding_the_row() {
        let (mut app, inbox, id) = header_reader();
        let summary = header_point(&mut app, inbox, "to me", 4);
        let start =
            header_point(&mut app, inbox, "to me", 0) + gpui::point(gpui::px(0.5), gpui::px(0.));
        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), &app);
        let button = gpui::MouseButton::Left;
        visual.simulate_mouse_down(summary, button, Modifiers::default());
        visual.simulate_mouse_move(start, button, Modifiers::default());
        visual.simulate_mouse_up(start, button, Modifiers::default());
        inbox
            .update(&mut app, |inbox, _, _| {
                assert!(!inbox.session.recipients_are_open(&id));
                assert_eq!(inbox.reader_selection.text().as_deref(), Some("to m"));
            })
            .unwrap();
    }

    #[test]
    fn recipient_text_supports_right_click_copy_and_shift_click_extension() {
        let (mut app, inbox, id) = header_reader();
        let summary = header_point(&mut app, inbox, "to me", 4);
        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), &app);
        visual.simulate_click(summary, Modifiers::default());
        draw_header_reader(&mut app, inbox);

        let address = header_point(&mut app, inbox, RECIPIENT_ADDRESS, 5);
        let right = gpui::MouseButton::Right;
        visual.simulate_mouse_down(address, right, Modifiers::default());
        visual.simulate_mouse_up(address, right, Modifiers::default());
        inbox
            .update(&mut app, |inbox, _, _| {
                assert!(inbox.reader_selection.menu_open());
                assert_eq!(inbox.reader_selection.text().as_deref(), Some("beatrice"));
                assert!(inbox.session.recipients_are_open(&id));
            })
            .unwrap();

        type_reader_keys(&mut app, inbox, "^[");
        let body = header_point(&mut app, inbox, HEADER_BODY, 5);
        click_header(&mut visual, body, 3);
        visual.simulate_click(
            address,
            Modifiers {
                shift: true,
                ..Modifiers::default()
            },
        );
        inbox
            .update(&mut app, |inbox, _, _| {
                assert!(inbox.session.recipients_are_open(&id));
                let text = inbox.reader_selection.text().unwrap();
                assert!(text.contains("@example.test>"), "{text:?}");
                assert!(text.ends_with(HEADER_BODY), "{text:?}");
            })
            .unwrap();
    }

    #[test]
    fn line_visual_can_move_from_the_body_up_into_the_header() {
        let (mut app, inbox, _) = header_reader();
        let body = header_point(&mut app, inbox, HEADER_BODY, 5);
        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), &app);
        visual.simulate_click(body, Modifiers::default());
        type_reader_keys(&mut app, inbox, "V3ky");
        assert_eq!(
            clipboard_text(&app).as_deref(),
            Some(
                "Tide report\nFrom: Ada Lovelace <ada@example.test>\nTo: me\n\nThe tide is rising."
            )
        );
    }

    #[test]
    fn moving_to_the_pinned_subject_keeps_scroll_and_gg_reveals_the_card() {
        let (mut app, inbox, _) = header_reader();
        inbox
            .update(&mut app, |inbox, _, cx| {
                let mut earlier = inbox.session.messages[0].clone();
                earlier.id = "earlier-message".into();
                earlier.sender = "Earlier sender".into();
                earlier.body.blocks = vec![super::BodyBlock::Text(
                    "Earlier line.\n".repeat(90).as_str().into(),
                )];
                inbox.session.messages[0].body.blocks = vec![super::BodyBlock::Text(
                    "Later line.\n".repeat(150).as_str().into(),
                )];
                inbox.session.messages.insert(0, earlier);
                inbox.session.message_cursor = 1;
                cx.notify();
            })
            .unwrap();
        draw_header_reader(&mut app, inbox);

        let sender = header_point(&mut app, inbox, "Ada Lovelace", 0);
        inbox
            .update(&mut app, |inbox, _, cx| {
                let scroll = &inbox.conv_scroll;
                let delta = scroll.bounds().top() + gpui::px(96.) - sender.y;
                scroll.set_offset(scroll.offset() + gpui::point(gpui::px(0.), delta));
                cx.notify();
            })
            .unwrap();
        draw_header_reader(&mut app, inbox);

        let sender = header_point(&mut app, inbox, "Ada Lovelace", 0);
        let mut visual = gpui::VisualTestContext::from_window(inbox.into(), &app);
        visual.simulate_click(
            sender + gpui::point(gpui::px(0.5), gpui::px(0.)),
            Modifiers::default(),
        );
        type_reader_keys(&mut app, inbox, "V");
        let before = inbox
            .update(&mut app, |inbox, _, _| inbox.conv_scroll.offset())
            .unwrap();
        assert!(before.y < gpui::px(-500.));
        type_reader_keys(&mut app, inbox, "k");
        inbox
            .update(&mut app, |inbox, _, _| {
                assert!(inbox.reader_selection.head_is_pinned());
                assert_eq!(inbox.conv_scroll.offset(), before);
            })
            .unwrap();
        type_reader_keys(&mut app, inbox, "gg");
        inbox
            .update(&mut app, |inbox, _, cx| {
                assert!(inbox.reader_selection.head_is_pinned());
                assert_eq!(inbox.conv_scroll.offset(), before);
                let scroll = &inbox.conv_scroll;
                scroll.set_offset(before - gpui::point(gpui::px(0.), gpui::px(800.)));
                cx.notify();
            })
            .unwrap();
        draw_header_reader(&mut app, inbox);

        type_reader_keys(&mut app, inbox, "gg");
        inbox
            .update(&mut app, |inbox, _, _| {
                assert!(inbox.reader_selection.head_is_pinned());
                let scroll = &inbox.conv_scroll;
                let top = scroll.bounds_for_item(1).unwrap().top() + scroll.offset().y;
                assert!((top - scroll.bounds().top()).abs() <= gpui::px(1.));
            })
            .unwrap();
    }

    /// Type `keys`, one keystroke per character, drawing after each as the
    /// app does. `^[`, `^f` and `^v` are Control keys.
    fn type_reader_keys(
        app: &mut gpui::TestAppContext,
        inbox: gpui::WindowHandle<super::Inbox>,
        keys: &str,
    ) {
        let mut chars = keys.chars().peekable();
        while let Some(ch) = chars.next() {
            let control = (ch == '^')
                .then(|| chars.next_if(|next| *next == '[' || next.is_ascii_lowercase()))
                .flatten();
            let keystroke = if let Some(key) = control {
                Keystroke {
                    modifiers: Modifiers {
                        control: true,
                        ..Modifiers::default()
                    },
                    key: key.to_string(),
                    key_char: None,
                }
            } else if ch.is_ascii_alphabetic() {
                stroke(
                    &ch.to_ascii_lowercase().to_string(),
                    &ch.to_string(),
                    ch.is_ascii_uppercase(),
                )
            } else {
                stroke(&ch.to_string(), &ch.to_string(), false)
            };
            inbox
                .update(app, |inbox, window, cx| {
                    inbox.on_key_down(
                        &gpui::KeyDownEvent {
                            keystroke,
                            is_held: false,
                        },
                        window,
                        cx,
                    );
                })
                .unwrap();
            let handle: gpui::AnyWindowHandle = inbox.into();
            handle
                .update(app, |_, window, cx| window.draw(cx).clear())
                .unwrap();
        }
    }

    /// Forget where the last selection ended, so `v` starts on the first
    /// line in view again.
    fn forget_reader_cursor(
        app: &mut gpui::TestAppContext,
        inbox: gpui::WindowHandle<super::Inbox>,
    ) {
        inbox
            .update(app, |inbox, _, _| inbox.reader_selection.reset())
            .unwrap();
        let handle: gpui::AnyWindowHandle = inbox.into();
        handle
            .update(app, |_, window, cx| window.draw(cx).clear())
            .unwrap();
    }

    fn clipboard_text(app: &gpui::TestAppContext) -> Option<String> {
        app.read_from_clipboard()
            .and_then(|clipboard| clipboard.text())
    }

    #[test]
    fn reader_visual_block_keys_yank_switch_and_reselect() {
        use crate::render::VisualKind;

        let (mut app, inbox, _) = visual_reader(&["aaaaa\naaaaa\naaaaa"]);
        let kind = |app: &mut gpui::TestAppContext| {
            inbox
                .update(app, |inbox, _, _| inbox.reader_selection.visual())
                .unwrap()
        };
        type_reader_keys(&mut app, inbox, "^vjjll^c");
        assert_eq!(clipboard_text(&app).as_deref(), Some("aaa\naaa\naaa"));
        assert_eq!(kind(&mut app), Some(VisualKind::Block));
        type_reader_keys(&mut app, inbox, "^v");
        assert_eq!(kind(&mut app), None);
        type_reader_keys(&mut app, inbox, "gvOy");
        assert_eq!(clipboard_text(&app).as_deref(), Some("aaa\naaa\naaa"));
        assert_eq!(kind(&mut app), None);

        forget_reader_cursor(&mut app, inbox);
        type_reader_keys(&mut app, inbox, "^vjjlly");
        assert_eq!(clipboard_text(&app).as_deref(), Some("aaa\naaa\naaa"));
        type_reader_keys(&mut app, inbox, "gvv");
        assert_eq!(kind(&mut app), Some(VisualKind::Char));
        type_reader_keys(&mut app, inbox, "^vV");
        assert_eq!(kind(&mut app), Some(VisualKind::Line));
        // In a block, `Y` copies the block, as Vim 9.1's does.
        type_reader_keys(&mut app, inbox, "^vY");
        assert_eq!(clipboard_text(&app).as_deref(), Some("aaa\naaa\naaa"));
        type_reader_keys(&mut app, inbox, "gv");
        assert_eq!(kind(&mut app), Some(VisualKind::Block));
        type_reader_keys(&mut app, inbox, "iw");
        assert_eq!(kind(&mut app), Some(VisualKind::Char));
    }

    #[test]
    fn reader_visual_keys_select_by_word_and_by_source_line() {
        let (mut app, inbox, _) =
            visual_reader(&["First line here\nSecond line", "Third paragraph."]);
        type_reader_keys(&mut app, inbox, "vey");
        assert_eq!(clipboard_text(&app).as_deref(), Some("First"));
        // `V` in the reader selects whole source lines; `j` adds the next.
        type_reader_keys(&mut app, inbox, "Vjy");
        assert_eq!(
            clipboard_text(&app).as_deref(),
            Some("First line here\nSecond line")
        );
        // `Y` copies the selection's whole lines; `$` keeps to line ends.
        forget_reader_cursor(&mut app, inbox);
        type_reader_keys(&mut app, inbox, "vwY");
        assert_eq!(clipboard_text(&app).as_deref(), Some("First line here"));
        // `gv` brings back the characters `Y` copied whole lines of.
        type_reader_keys(&mut app, inbox, "gvy");
        assert_eq!(clipboard_text(&app).as_deref(), Some("First l"));
        forget_reader_cursor(&mut app, inbox);
        type_reader_keys(&mut app, inbox, "v$jy");
        assert_eq!(
            clipboard_text(&app).as_deref(),
            Some("First line here\nSecond line")
        );
        inbox
            .update(&mut app, |inbox, _, _| {
                assert_eq!(inbox.reader_selection.visual(), None);
            })
            .unwrap();
    }

    #[test]
    fn reader_visual_prefixes_counts_and_gv_go_through_the_keymap() {
        use crate::render::VisualKind;

        let (mut app, inbox, _) = visual_reader(&["One\nTwo\nThree\nFour"]);
        // This fixture tests line numbers within a body with no header.
        inbox
            .update(&mut app, |inbox, _, cx| {
                inbox.session.threads[0].subject.clear();
                let message = inbox.session.messages.last_mut().unwrap();
                message.sender.clear();
                message.email.clear();
                message.recipients = None;
                cx.notify();
            })
            .unwrap();
        draw_header_reader(&mut app, inbox);
        type_reader_keys(&mut app, inbox, "v3g");
        inbox
            .update(&mut app, |inbox, _, _| {
                assert_eq!(inbox.visual_count, 3);
                assert_eq!(
                    inbox.visual_pending,
                    super::reader_selection::VisualPending::G
                );
                assert_eq!(inbox.visual_pending.label(), "g");
            })
            .unwrap();
        // `3gg`: line 3. `^[` leaves, and `gv` in the reader brings it back.
        type_reader_keys(&mut app, inbox, "g$");
        let selected = "One\nTwo\nThree";
        inbox
            .update(&mut app, |inbox, _, _| {
                assert_eq!(inbox.visual_pending, Default::default());
                assert_eq!(inbox.reader_selection.text().as_deref(), Some(selected));
            })
            .unwrap();
        type_reader_keys(&mut app, inbox, "^[");
        inbox
            .update(&mut app, |inbox, _, _| {
                assert_eq!(inbox.reader_selection.visual(), None);
            })
            .unwrap();
        type_reader_keys(&mut app, inbox, "gv");
        inbox
            .update(&mut app, |inbox, _, _| {
                assert_eq!(inbox.reader_selection.visual(), Some(VisualKind::Char));
                assert_eq!(inbox.reader_selection.text().as_deref(), Some(selected));
            })
            .unwrap();
        // `2G`, then `y`.
        type_reader_keys(&mut app, inbox, "2Gy");
        assert_eq!(clipboard_text(&app).as_deref(), Some("One\nT"));
    }

    #[test]
    fn g_then_escape_leaves_visual_mode_and_v_in_the_reader_ends_a_list_range() {
        let (mut app, inbox, _) = visual_reader(&["One\nTwo"]);
        type_reader_keys(&mut app, inbox, "vg^[");
        inbox
            .update(&mut app, |inbox, _, _| {
                assert_eq!(inbox.reader_selection.visual(), None);
                assert_eq!(inbox.visual_pending, Default::default());
                // A range of conversations armed in the list, then `V` in
                // the reader: one visual mode at a time.
                inbox.session.visual = true;
            })
            .unwrap();
        type_reader_keys(&mut app, inbox, "V");
        inbox
            .update(&mut app, |inbox, _, _| {
                assert!(!inbox.session.visual);
                assert!(inbox.reader_selection.visual().is_some());
            })
            .unwrap();
    }

    #[test]
    fn keys_typed_while_v_waits_for_the_reader_act_in_visual_mode() {
        let (mut app, inbox, _) = visual_reader(&["One\nTwo three"]);
        let open = inbox
            .update(&mut app, |inbox, _, _| {
                // The reader has not shown the thread yet: `v` waits.
                inbox.open_thread.take()
            })
            .unwrap();
        let handle: gpui::AnyWindowHandle = inbox.into();
        // Draws only: the held keys replay in each draw's deferred work,
        // and parking would let the fixture's store load replace the
        // thread under the test.
        let draw = |app: &mut gpui::TestAppContext| {
            handle
                .update(app, |_, window, cx| window.draw(cx).clear())
                .unwrap();
        };
        let reopen = |app: &mut gpui::TestAppContext| {
            inbox
                .update(app, |inbox, _, _| inbox.open_thread.clone_from(&open))
                .unwrap();
            for _ in 0..8 {
                draw(app);
            }
        };
        // `vjiwy`, typed before the text lands: `j`, `iw` and `y` wait for
        // visual mode instead of moving the list or loading images.
        type_reader_keys(&mut app, inbox, "vjiwy");
        inbox
            .update(&mut app, |inbox, _, _| {
                assert!(inbox.pending_visual.is_some(), "the start waits");
                assert_eq!(inbox.held_visual_keys.len(), 4);
                assert_eq!(inbox.reader_selection.visual(), None);
            })
            .unwrap();
        // The start lands, and the held keys are typed one a frame after
        // it, each with the layout the one before left.
        reopen(&mut app);
        assert_eq!(clipboard_text(&app).as_deref(), Some("One\nTwo"));
        inbox
            .update(&mut app, |inbox, _, _| {
                assert!(inbox.held_visual_keys.is_empty());
                assert_eq!(inbox.reader_selection.visual(), None, "y left visual mode");
            })
            .unwrap();
        // `Esc` while it waits cancels the start and drops what was typed.
        forget_reader_cursor(&mut app, inbox);
        inbox
            .update(&mut app, |inbox, _, _| inbox.open_thread = None)
            .unwrap();
        type_reader_keys(&mut app, inbox, "vj^[");
        inbox
            .update(&mut app, |inbox, _, _| {
                assert!(inbox.pending_visual.is_none());
                assert!(inbox.held_visual_keys.is_empty());
            })
            .unwrap();
        reopen(&mut app);
        inbox
            .update(&mut app, |inbox, _, _| {
                assert_eq!(inbox.reader_selection.visual(), None);
            })
            .unwrap();
        // The wait shows as visual mode at once, and a pane move leaves it
        // and moves.
        inbox
            .update(&mut app, |inbox, _, _| inbox.open_thread = None)
            .unwrap();
        type_reader_keys(&mut app, inbox, "V");
        inbox
            .update(&mut app, |inbox, window, cx| {
                assert_eq!(
                    inbox.visual_start_waiting(),
                    Some(crate::render::VisualStart::Line)
                );
                inbox.on_key_down(
                    &gpui::KeyDownEvent {
                        keystroke: Keystroke {
                            modifiers: Modifiers {
                                alt: true,
                                ..Modifiers::default()
                            },
                            key: "h".into(),
                            key_char: None,
                        },
                        is_held: false,
                    },
                    window,
                    cx,
                );
                assert_eq!(inbox.session.pane, super::Pane::List);
                assert!(inbox.pending_visual.is_none());
                assert!(inbox.held_visual_keys.is_empty());
            })
            .unwrap();
        // So does Vim's `Ctrl-w h`: the chord finishes as usual.
        inbox
            .update(&mut app, |inbox, _, _| {
                inbox.session.pane = super::Pane::Conversation;
            })
            .unwrap();
        type_reader_keys(&mut app, inbox, "v^wh");
        inbox
            .update(&mut app, |inbox, _, _| {
                assert_eq!(inbox.session.pane, super::Pane::List);
                assert!(inbox.pending_visual.is_none());
                assert!(inbox.held_visual_keys.is_empty());
            })
            .unwrap();
        // A held `:` opens the palette, and the keys after it are its
        // query.
        inbox
            .update(&mut app, |inbox, _, _| {
                inbox.session.pane = super::Pane::Conversation;
            })
            .unwrap();
        type_reader_keys(&mut app, inbox, "v:ar");
        reopen(&mut app);
        inbox
            .update(&mut app, |inbox, _, _| {
                assert_eq!(inbox.session.overlay, super::Overlay::Palette);
                assert_eq!(inbox.session.palette_query, "ar");
            })
            .unwrap();
    }

    #[test]
    fn held_keys_act_in_the_landing_frame_and_none_after_release() {
        let lines: Vec<String> = (1..=80).map(|n| format!("line {n}")).collect();
        let (mut app, inbox, _) = visual_reader(&[lines.join("\n").as_str()]);
        let handle: gpui::AnyWindowHandle = inbox.into();
        let open = inbox
            .update(&mut app, |inbox, _, _| inbox.open_thread.take())
            .unwrap();
        type_reader_keys(&mut app, inbox, "v");
        // `j` held down while the reader opens: it repeats, and the queue
        // stops taking repeats at its cap.
        inbox
            .update(&mut app, |inbox, window, cx| {
                for _ in 0..50 {
                    inbox.on_key_down(
                        &gpui::KeyDownEvent {
                            keystroke: stroke("j", "j", false),
                            is_held: true,
                        },
                        window,
                        cx,
                    );
                }
                assert_eq!(
                    inbox.held_visual_keys.len(),
                    super::reader_selection::QUEUED_VISUAL_KEYS
                );
                inbox.open_thread.clone_from(&open);
            })
            .unwrap();
        // The frame that lands the start types every held key.
        handle
            .update(&mut app, |_, window, cx| window.draw(cx).clear())
            .unwrap();
        let landed = inbox
            .update(&mut app, |inbox, _, _| {
                assert!(inbox.held_visual_keys.is_empty());
                assert!(inbox.reader_selection.visual().is_some());
                inbox.reader_selection.text()
            })
            .unwrap();
        assert_eq!(
            landed.as_deref().map(|text| text.lines().count()),
            Some(super::reader_selection::QUEUED_VISUAL_KEYS + 1)
        );
        // Released: later frames move nothing.
        for _ in 0..4 {
            handle
                .update(&mut app, |_, window, cx| window.draw(cx).clear())
                .unwrap();
        }
        inbox
            .update(&mut app, |inbox, _, _| {
                assert_eq!(inbox.reader_selection.text(), landed);
            })
            .unwrap();
    }

    #[test]
    fn a_start_waiting_for_its_message_is_dropped_when_the_thread_changes() {
        let (mut app, inbox, _) = visual_reader(&["One\nTwo"]);
        let handle: gpui::AnyWindowHandle = inbox.into();
        inbox
            .update(&mut app, |inbox, _, _| {
                // The second wait: the thread is open, but the message is
                // not drawn yet.
                inbox.visual_start_thread = inbox.session.cursor_id.clone();
                assert!(inbox.reader_selection.start_visual_as(
                    "a-message-not-drawn-yet",
                    inbox.conv_scroll.bounds(),
                    crate::render::VisualStart::Char,
                ));
                assert!(inbox.visual_start_waiting().is_some());
                // Another thread comes under the cursor.
                inbox.session.cursor_id = Some("another-thread".into());
            })
            .unwrap();
        handle
            .update(&mut app, |_, window, cx| window.draw(cx).clear())
            .unwrap();
        inbox
            .update(&mut app, |inbox, _, _| {
                assert_eq!(inbox.reader_selection.visual_requested(), None);
                assert_eq!(inbox.visual_start_waiting(), None);
                assert_eq!(inbox.reader_selection.visual(), None);
            })
            .unwrap();
    }

    #[test]
    fn a_text_selection_waiting_for_its_thread_ends_a_list_range_at_once() {
        let (mut app, inbox, _) = visual_reader(&["Ships on Monday."]);
        inbox
            .update(&mut app, |inbox, _, _| {
                // A range armed, and the thread not open yet: `V` waits.
                inbox.session.visual = true;
                inbox.session.anchor_id = inbox.session.cursor_id.clone();
                inbox.open_thread = None;
            })
            .unwrap();
        type_reader_keys(&mut app, inbox, "V");
        inbox
            .update(&mut app, |inbox, _, _| {
                assert!(inbox.pending_visual.is_some(), "the start waits");
                assert!(!inbox.session.visual, "the range ends at once");
                // `e` now would act on the conversation, not a range.
                assert_eq!(
                    inbox.session.action_targets(),
                    inbox
                        .session
                        .cursor_id
                        .clone()
                        .into_iter()
                        .collect::<Vec<_>>()
                );
            })
            .unwrap();
    }

    #[test]
    fn reader_visual_finds_words_sentences_and_brackets_through_the_keymap() {
        let (mut app, inbox, _) =
            visual_reader(&["Ships (on Monday) from the harbour. Then lunch, maybe."]);
        // `f` waits for its character, and the status shows it.
        type_reader_keys(&mut app, inbox, "v2f");
        inbox
            .update(&mut app, |inbox, _, _| {
                assert_eq!(inbox.visual_pending.label(), "f");
                assert_eq!(inbox.visual_count, 2);
            })
            .unwrap();
        // `2fo`: the second "o".
        type_reader_keys(&mut app, inbox, "oy");
        assert_eq!(clipboard_text(&app).as_deref(), Some("Ships (on Mo"));
        forget_reader_cursor(&mut app, inbox);
        type_reader_keys(&mut app, inbox, "vt(;y");
        assert_eq!(clipboard_text(&app).as_deref(), Some("Ships "));
        forget_reader_cursor(&mut app, inbox);
        type_reader_keys(&mut app, inbox, "v%y");
        assert_eq!(clipboard_text(&app).as_deref(), Some("Ships (on Monday)"));
        forget_reader_cursor(&mut app, inbox);
        type_reader_keys(&mut app, inbox, "v)y");
        assert_eq!(
            clipboard_text(&app).as_deref(),
            Some("Ships (on Monday) from the harbour. T")
        );
        forget_reader_cursor(&mut app, inbox);
        type_reader_keys(&mut app, inbox, "v3Wgey");
        assert_eq!(clipboard_text(&app).as_deref(), Some("Ships (on Monday)"));
        // A find takes Space before the leader does.
        forget_reader_cursor(&mut app, inbox);
        type_reader_keys(&mut app, inbox, "vf y");
        assert_eq!(clipboard_text(&app).as_deref(), Some("Ships "));
        // In visual mode `f` finds; it does not forward the message.
        inbox
            .update(&mut app, |inbox, _, _| {
                assert_eq!(inbox.session.overlay, super::Overlay::None);
            })
            .unwrap();
    }

    #[test]
    fn ctrl_f_takes_the_head_to_the_top_of_the_next_page_as_vim_does() {
        let lines: Vec<String> = (1..=200).map(|n| format!("line {n}")).collect();
        let text = lines.join("\n");
        let (mut app, inbox, _) = visual_reader(&[text.as_str()]);
        type_reader_keys(&mut app, inbox, "v^fy");
        let copied = clipboard_text(&app).unwrap();
        let last = copied.lines().last().unwrap().to_owned();
        // The head left its row for the first line of the next page, on its
        // first character, as Vim's `startofline` puts it.
        assert!(copied.lines().count() > 5, "{copied:?}");
        assert_eq!(last, "l");
    }

    /// An inbox reading an HTML message with a 4 × 2400 inline image, taller
    /// than the page, between paragraphs.
    fn tall_image_reader() -> (gpui::TestAppContext, gpui::WindowHandle<super::Inbox>) {
        use super::{Pane, Rich};

        let (mut app, inbox) = pending_inbox();
        inbox
            .update(&mut app, |inbox, _, cx| {
                inbox.motion.motion = motion::Motion::new(false);
                let message = inbox.session.messages.last_mut().unwrap();
                message.expanded = true;
                message.body_state = fell_core::BodyState::Stored;
                message.reader_parts = fell_core::ReaderParts::Ready;
                // A 4 × 2400 PNG: an image taller than the page.
                let html = concat!(
                    "<p>Before the map.</p><img alt='' src='data:image/png;base64,",
                    "iVBORw0KGgoAAAANSUhEUgAAAAQAAAlgCAAAAACKZ8k9AAAAK0lEQVR42u3EMQEAAAwCIKMb3bXYAwfpiSRJkiRJkiRJkiRJkiRJkiRJvw3wI8EPM6QSDwAAAABJRU5ErkJggg==",
                    "'><p>After the map.</p><p>Last line.</p>"
                );
                message.rich = Rich::Html(std::sync::Arc::new(crate::mail_body::prepare_html(
                    html,
                    &[],
                )));
                inbox.session.pane = Pane::Conversation;
                inbox.session.message_cursor = inbox.session.messages.len() - 1;
                cx.notify();
            })
            .unwrap();
        let handle: gpui::AnyWindowHandle = inbox.into();
        handle
            .update(&mut app, |_, window, cx| window.draw(cx).clear())
            .unwrap();
        (app, inbox)
    }

    fn reader_offset(
        app: &mut gpui::TestAppContext,
        inbox: gpui::WindowHandle<super::Inbox>,
    ) -> f32 {
        inbox
            .update(app, |inbox, _, _| f32::from(inbox.conv_scroll.offset().y))
            .unwrap()
    }

    #[test]
    fn ctrl_f_pages_past_an_image_taller_than_the_page() {
        let (mut app, inbox) = tall_image_reader();
        type_reader_keys(&mut app, inbox, "v");
        let start = reader_offset(&mut app, inbox);
        // The next page is all image: it scrolls anyway.
        type_reader_keys(&mut app, inbox, "^f");
        let paged = reader_offset(&mut app, inbox);
        assert!(
            paged < start,
            "the page scrolls over the image: {start} to {paged}"
        );
        type_reader_keys(&mut app, inbox, "^f");
        let typed = reader_offset(&mut app, inbox);
        // Paging on reaches the text after the image, and the head with it.
        for _ in 0..12 {
            type_reader_keys(&mut app, inbox, "^f");
        }
        type_reader_keys(&mut app, inbox, "y");
        // On the first character of the line after the image, as Vim's
        // `startofline` puts it.
        assert_eq!(
            clipboard_text(&app).as_deref(),
            Some("Before the map.\n\nA")
        );

        assert!(typed < paged, "a second page scrolls on");
    }

    #[test]
    fn ctrl_f_stops_where_the_head_keeps_its_message_in_view() {
        use super::{BodyBlock, Pane, Rich};

        let (mut app, inbox) = pending_inbox();
        let long: Vec<String> = (1..=300).map(|n| format!("later {n}")).collect();
        let first = inbox
            .update(&mut app, |inbox, _, cx| {
                inbox.motion.motion = motion::Motion::new(false);
                // A second message after the fixture's one.
                let mut second = inbox.session.messages.last().unwrap().clone();
                second.id = "second-message@fell.test".into();
                inbox.session.messages.push(second);
                let count = inbox.session.messages.len();
                for (index, message) in inbox.session.messages.iter_mut().enumerate() {
                    message.expanded = true;
                    message.body_state = fell_core::BodyState::Stored;
                    message.reader_parts = fell_core::ReaderParts::Ready;
                    message.rich = Rich::Plain;
                    let text = if index + 1 == count {
                        long.join("\n")
                    } else {
                        "Short first message.".to_owned()
                    };
                    message.body.blocks = vec![BodyBlock::Text(text.as_str().into())];
                }
                inbox.session.pane = Pane::Conversation;
                inbox.session.message_cursor = count - 2;
                cx.notify();
                inbox.session.messages[count - 2].id.clone()
            })
            .unwrap();
        let handle: gpui::AnyWindowHandle = inbox.into();
        handle
            .update(&mut app, |_, window, cx| window.draw(cx).clear())
            .unwrap();
        let offset = |app: &mut gpui::TestAppContext| {
            inbox
                .update(app, |inbox, _, _| f32::from(inbox.conv_scroll.offset().y))
                .unwrap()
        };
        type_reader_keys(&mut app, inbox, "v");
        let start = offset(&mut app);
        type_reader_keys(&mut app, inbox, "^f");
        let paged = offset(&mut app);
        assert!(paged < start, "the first page scrolls: {start} to {paged}");
        // The short message's last line is at the top: no further.
        type_reader_keys(&mut app, inbox, "^f");
        assert_eq!(offset(&mut app), paged);
        inbox
            .update(&mut app, |inbox, _, _| {
                assert_eq!(
                    inbox
                        .reader_selection
                        .group()
                        .map(|group| group.to_string()),
                    Some(first.clone())
                );
                let head = inbox.reader_selection.head_line().unwrap();
                let view = inbox.conv_scroll.bounds();
                assert!(
                    head.top() >= view.top() && head.bottom() <= view.bottom(),
                    "{head:?} in {view:?}"
                );
            })
            .unwrap();
    }

    #[test]
    fn ctrl_b_stops_at_the_first_line_of_the_heads_message() {
        use super::{BodyBlock, Pane, Rich};

        let (mut app, inbox) = pending_inbox();
        let long: Vec<String> = (1..=300).map(|n| format!("later {n}")).collect();
        inbox
            .update(&mut app, |inbox, _, cx| {
                inbox.motion.motion = motion::Motion::new(false);
                let mut second = inbox.session.messages.last().unwrap().clone();
                second.id = "second-message@fell.test".into();
                inbox.session.messages.push(second);
                let count = inbox.session.messages.len();
                for (index, message) in inbox.session.messages.iter_mut().enumerate() {
                    message.expanded = true;
                    message.body_state = fell_core::BodyState::Stored;
                    message.reader_parts = fell_core::ReaderParts::Ready;
                    message.rich = Rich::Plain;
                    let text = if index + 1 == count {
                        long.join("\n")
                    } else {
                        "Short first message.".to_owned()
                    };
                    message.body.blocks = vec![BodyBlock::Text(text.as_str().into())];
                }
                inbox.session.pane = Pane::Conversation;
                inbox.session.message_cursor = count - 1;
                cx.notify();
            })
            .unwrap();
        let handle: gpui::AnyWindowHandle = inbox.into();
        handle
            .update(&mut app, |_, window, cx| window.draw(cx).clear())
            .unwrap();
        let offset = |app: &mut gpui::TestAppContext| {
            inbox
                .update(app, |inbox, _, _| f32::from(inbox.conv_scroll.offset().y))
                .unwrap()
        };
        // The head on the long message's first line: `Ctrl-b` would show
        // the message above it, which the head cannot reach, so it stays.
        type_reader_keys(&mut app, inbox, "v");
        let start = offset(&mut app);
        type_reader_keys(&mut app, inbox, "^b");
        assert_eq!(offset(&mut app), start);
        // After a page down, `Ctrl-b` comes back no further than the top
        // of the message.
        type_reader_keys(&mut app, inbox, "^f^b^b");
        let first_top = inbox
            .update(&mut app, |inbox, _, _| {
                let view = inbox.conv_scroll.bounds();
                let (first_top, _) = inbox.reader_selection.message_extent().unwrap();
                first_top - view.top()
            })
            .unwrap();
        assert!(first_top >= gpui::px(-1.), "{first_top:?}");
    }

    #[test]
    fn reader_visual_text_objects_through_the_keymap() {
        let (mut app, inbox, _) = visual_reader(&[
            "(on Monday) said \"bring lanterns\" now. Then lunch.",
            "Second paragraph here.",
        ]);
        type_reader_keys(&mut app, inbox, "va");
        inbox
            .update(&mut app, |inbox, _, _| {
                assert_eq!(inbox.visual_pending.label(), "a");
            })
            .unwrap();
        type_reader_keys(&mut app, inbox, "(y");
        assert_eq!(clipboard_text(&app).as_deref(), Some("(on Monday)"));
        type_reader_keys(&mut app, inbox, "vi(y");
        assert_eq!(clipboard_text(&app).as_deref(), Some("on Monday"));
        type_reader_keys(&mut app, inbox, "vi\"y");
        assert_eq!(clipboard_text(&app).as_deref(), Some("bring lanterns"));
        type_reader_keys(&mut app, inbox, "va\"y");
        assert_eq!(clipboard_text(&app).as_deref(), Some("\"bring lanterns\" "));
        // `v` starts where `y` left the cursor, at the selection's start
        // as in Vim: on the opening quote.
        type_reader_keys(&mut app, inbox, "v2iwy");
        assert_eq!(clipboard_text(&app).as_deref(), Some("\"bring"));
        type_reader_keys(&mut app, inbox, "visy");
        assert_eq!(
            clipboard_text(&app).as_deref(),
            Some("(on Monday) said \"bring lanterns\" now.")
        );
        // `ip` selects whole lines; `y` copies the paragraph.
        type_reader_keys(&mut app, inbox, "vipy");
        assert_eq!(
            clipboard_text(&app).as_deref(),
            Some("(on Monday) said \"bring lanterns\" now. Then lunch.")
        );
    }

    #[test]
    fn capital_v_in_the_list_still_selects_a_range_of_conversations() {
        let (mut app, inbox, _) = visual_reader(&["Ships on Monday."]);
        inbox
            .update(&mut app, |inbox, _, _| {
                inbox.session.pane = super::Pane::List;
            })
            .unwrap();
        type_reader_keys(&mut app, inbox, "V");
        inbox
            .update(&mut app, |inbox, _, _| {
                assert!(inbox.session.visual);
                assert_eq!(inbox.reader_selection.visual(), None);
            })
            .unwrap();
    }

    #[test]
    fn alt_j_in_the_search_field_types_nothing_and_stays() {
        let (mut app, inbox) = pending_inbox();
        let press = |app: &mut gpui::TestAppContext, keystroke: Keystroke| {
            inbox
                .update(app, |inbox, window, cx| {
                    inbox.on_key_down(
                        &gpui::KeyDownEvent {
                            keystroke,
                            is_held: false,
                        },
                        window,
                        cx,
                    );
                })
                .unwrap();
        };
        press(&mut app, stroke("/", "/", false));
        for ch in "rope".chars() {
            press(&mut app, stroke(&ch.to_string(), &ch.to_string(), false));
        }
        // Linux can report the letter as typed text with Alt held.
        press(
            &mut app,
            Keystroke {
                modifiers: Modifiers {
                    alt: true,
                    ..Modifiers::default()
                },
                key: "j".into(),
                key_char: Some("j".into()),
            },
        );
        inbox
            .update(&mut app, |inbox, _, _| {
                assert!(inbox.session.search_editing());
                assert_eq!(
                    inbox
                        .session
                        .search
                        .as_ref()
                        .map(|search| search.query.as_str()),
                    Some("rope")
                );
            })
            .unwrap();
    }

    #[test]
    fn alt_h_from_visual_mode_focuses_the_list_and_keeps_the_selection() {
        use super::{BodyBlock, Pane, Rich};

        let (mut app, inbox) = pending_inbox();
        let handle: gpui::AnyWindowHandle = inbox.into();
        let draw = |app: &mut gpui::TestAppContext| {
            handle
                .update(app, |_, window, cx| window.draw(cx).clear())
                .unwrap();
        };
        let id = inbox
            .update(&mut app, |inbox, _, cx| {
                let message = inbox.session.messages.last_mut().unwrap();
                message.expanded = true;
                message.body_state = fell_core::BodyState::Stored;
                message.reader_parts = fell_core::ReaderParts::Ready;
                message.rich = Rich::Plain;
                message.body.blocks =
                    vec![BodyBlock::Text("Ships on Monday from the harbour.".into())];
                let id = message.id.clone();
                inbox.session.pane = Pane::Conversation;
                inbox.session.message_cursor = inbox.session.messages.len() - 1;
                cx.notify();
                id
            })
            .unwrap();
        draw(&mut app);
        inbox
            .update(&mut app, |inbox, window, _| {
                let everywhere = gpui::Bounds {
                    origin: gpui::point(gpui::px(0.), gpui::px(0.)),
                    size: gpui::size(gpui::px(10_000.), gpui::px(10_000.)),
                };
                assert!(inbox.reader_selection.start_visual(&id, everywhere));
                inbox.reader_selection.visual_move(
                    crate::render::SelectionMove::WordEnd,
                    1,
                    window,
                );
            })
            .unwrap();
        draw(&mut app);
        inbox
            .update(&mut app, |inbox, window, cx| {
                inbox.on_key_down(
                    &gpui::KeyDownEvent {
                        keystroke: Keystroke {
                            modifiers: Modifiers {
                                alt: true,
                                ..Modifiers::default()
                            },
                            key: "h".into(),
                            key_char: None,
                        },
                        is_held: false,
                    },
                    window,
                    cx,
                );
            })
            .unwrap();
        draw(&mut app);
        inbox
            .update(&mut app, |inbox, _, _| {
                assert_eq!(inbox.session.pane, Pane::List);
                assert_eq!(inbox.reader_selection.visual(), None);
                assert_eq!(inbox.reader_selection.text().as_deref(), Some("Ships"));
            })
            .unwrap();
    }

    #[test]
    fn ctrl_w_from_visual_mode_moves_panes_and_drops_on_other_keys() {
        use super::{BodyBlock, Pane, Rich};

        let (mut app, inbox) = pending_inbox();
        let handle: gpui::AnyWindowHandle = inbox.into();
        let draw = |app: &mut gpui::TestAppContext| {
            handle
                .update(app, |_, window, cx| window.draw(cx).clear())
                .unwrap();
        };
        let press = |app: &mut gpui::TestAppContext, key: &str, control: bool| {
            inbox
                .update(app, |inbox, window, cx| {
                    let typed = (!control && key.chars().count() == 1).then(|| key.to_owned());
                    inbox.on_key_down(
                        &gpui::KeyDownEvent {
                            keystroke: Keystroke {
                                modifiers: Modifiers {
                                    control,
                                    ..Modifiers::default()
                                },
                                key: key.into(),
                                key_char: typed,
                            },
                            is_held: false,
                        },
                        window,
                        cx,
                    );
                })
                .unwrap();
            draw(app);
        };
        let id = inbox
            .update(&mut app, |inbox, _, cx| {
                let message = inbox.session.messages.last_mut().unwrap();
                message.expanded = true;
                message.body_state = fell_core::BodyState::Stored;
                message.reader_parts = fell_core::ReaderParts::Ready;
                message.rich = Rich::Plain;
                message.body.blocks =
                    vec![BodyBlock::Text("Ships on Monday from the harbour.".into())];
                let id = message.id.clone();
                inbox.session.pane = Pane::Conversation;
                inbox.session.message_cursor = inbox.session.messages.len() - 1;
                cx.notify();
                id
            })
            .unwrap();
        draw(&mut app);
        inbox
            .update(&mut app, |inbox, window, _| {
                let everywhere = gpui::Bounds {
                    origin: gpui::point(gpui::px(0.), gpui::px(0.)),
                    size: gpui::size(gpui::px(10_000.), gpui::px(10_000.)),
                };
                assert!(inbox.reader_selection.start_visual(&id, everywhere));
                inbox.reader_selection.visual_move(
                    crate::render::SelectionMove::WordEnd,
                    1,
                    window,
                );
            })
            .unwrap();
        draw(&mut app);
        let state = |app: &mut gpui::TestAppContext| {
            inbox
                .update(app, |inbox, _, _| {
                    (
                        inbox.session.pane,
                        inbox.visual_pending.label(),
                        inbox.reader_selection.visual().is_some(),
                        inbox.reader_selection.text().map(|text| text.to_string()),
                    )
                })
                .unwrap()
        };
        let ships = Some("Ships".to_owned());
        // `Ctrl-w` waits and shows; `Esc` drops just the prefix.
        press(&mut app, "w", true);
        assert_eq!(
            state(&mut app),
            (Pane::Conversation, "^W", true, ships.clone())
        );
        press(&mut app, "escape", false);
        assert_eq!(state(&mut app), (Pane::Conversation, "", true, ships));
        // A key that isn't a pane move drops it and acts as usual: `e`
        // moves the head, it isn't swallowed. A count before `Ctrl-w`
        // doesn't carry over to it.
        press(&mut app, "2", false);
        press(&mut app, "w", true);
        press(&mut app, "e", false);
        let ships_on = Some("Ships on".to_owned());
        assert_eq!(
            state(&mut app),
            (Pane::Conversation, "", true, ships_on.clone())
        );
        // `Ctrl-w h` moves to the list; visual mode ends, the selection
        // stays, and so does no range: the list's flag, as `V` can leave
        // it latched, goes too.
        inbox
            .update(&mut app, |inbox, _, _| inbox.session.visual = true)
            .unwrap();
        press(&mut app, "w", true);
        press(&mut app, "h", false);
        assert_eq!(state(&mut app), (Pane::List, "", false, ships_on.clone()));
        // List keys act on the list: no range was left armed.
        press(&mut app, "j", false);
        inbox
            .update(&mut app, |inbox, _, _| {
                assert!(!inbox.session.visual);
                assert!(inbox.session.picked.is_empty());
            })
            .unwrap();
        // `Alt-l` back: the selection is still there.
        inbox
            .update(&mut app, |inbox, window, cx| {
                inbox.on_key_down(
                    &gpui::KeyDownEvent {
                        keystroke: Keystroke {
                            modifiers: Modifiers {
                                alt: true,
                                ..Modifiers::default()
                            },
                            key: "l".into(),
                            key_char: None,
                        },
                        is_held: false,
                    },
                    window,
                    cx,
                );
            })
            .unwrap();
        draw(&mut app);
        assert_eq!(state(&mut app), (Pane::Conversation, "", false, ships_on));
        // Control held for the second key: `Ctrl-w Ctrl-h`, as Vim takes it.
        inbox
            .update(&mut app, |inbox, _, _| {
                let everywhere = gpui::Bounds {
                    origin: gpui::point(gpui::px(0.), gpui::px(0.)),
                    size: gpui::size(gpui::px(10_000.), gpui::px(10_000.)),
                };
                assert!(inbox.reader_selection.start_visual(&id, everywhere));
            })
            .unwrap();
        draw(&mut app);
        press(&mut app, "w", true);
        press(&mut app, "h", true);
        let (pane, prefix, visual, _) = state(&mut app);
        assert_eq!((pane, prefix, visual), (Pane::List, "", false));
    }

    #[test]
    fn a_reply_quotes_selected_text_only_from_its_own_message() {
        use super::{BodyBlock, Pane, Rich};

        let (mut app, inbox) = pending_inbox();
        let handle: gpui::AnyWindowHandle = inbox.into();
        let draw = |app: &mut gpui::TestAppContext| {
            handle
                .update(app, |_, window, cx| window.draw(cx).clear())
                .unwrap();
        };
        let id = inbox
            .update(&mut app, |inbox, _, cx| {
                let message = inbox.session.messages.last_mut().unwrap();
                message.expanded = true;
                message.body_state = fell_core::BodyState::Stored;
                message.reader_parts = fell_core::ReaderParts::Ready;
                message.rich = Rich::Plain;
                message.body.blocks =
                    vec![BodyBlock::Text("Ships on Monday from the harbour.".into())];
                let id = message.id.clone();
                inbox.session.pane = Pane::Conversation;
                inbox.session.message_cursor = inbox.session.messages.len() - 1;
                cx.notify();
                id
            })
            .unwrap();
        draw(&mut app);
        inbox
            .update(&mut app, |inbox, window, _| {
                let everywhere = gpui::Bounds {
                    origin: gpui::point(gpui::px(0.), gpui::px(0.)),
                    size: gpui::size(gpui::px(10_000.), gpui::px(10_000.)),
                };
                assert!(inbox.reader_selection.start_visual(&id, everywhere));
                inbox.reader_selection.visual_move(
                    crate::render::SelectionMove::WordEnd,
                    1,
                    window,
                );
            })
            .unwrap();
        draw(&mut app);
        inbox
            .update(&mut app, |inbox, _, _| {
                let (excerpt, blocks) = inbox.reply_excerpt(&id).unwrap();
                assert!(blocks.is_empty());
                assert_eq!(
                    excerpt,
                    [fell_core::compose::QuoteLine {
                        depth: 0,
                        text: "Ships".into()
                    }]
                );
                // A reply to another message quotes all of it.
                assert!(inbox.reply_excerpt("another message").is_none());
            })
            .unwrap();
    }

    #[test]
    fn reader_warmup_shapes_one_card_and_bounds_plain_body_work() {
        use super::{BodyBlock, Rich, warm_card};

        let (mut app, inbox) = pending_inbox();
        let mut message = inbox
            .update(&mut app, |inbox, _, _| inbox.session.messages[0].clone())
            .unwrap();
        message.rich = Rich::Plain;
        message.body.blocks = vec![BodyBlock::Text("Short stored text.".into())];
        assert_eq!(warm_card(4, &message).warm_card, Some((4, true)));
        let long = "A".repeat(400);
        message.body.blocks = vec![BodyBlock::Text(long.as_str().into()); 2];
        assert_eq!(warm_card(4, &message).warm_card, Some((4, false)));
        message.body.blocks = vec![BodyBlock::Text("A\nB\nC\nD\nE".into()); 2];
        assert_eq!(warm_card(4, &message).warm_card, Some((4, false)));
        message.rich = Rich::PendingWeb;
        assert_eq!(warm_card(4, &message).warm_card, Some((4, false)));
    }

    #[test]
    fn undo_keeps_the_held_thread_at_its_painted_opacity() {
        use super::{Rc, ReaderLayout};

        let (mut app, inbox) = pending_inbox();
        inbox
            .update(&mut app, |inbox, _, _| {
                let id = inbox.open_thread.clone().unwrap();
                inbox.conv_layout_current = true;
                inbox.conv_scroll = gpui::ScrollHandle::new();
                inbox.painted_reader = Some(ReaderLayout {
                    columns: ReaderColumns::split(590.0, inbox.theme.ui_px),
                    left: 410.0,
                    focus: 0.0,
                    message_cursor: inbox.session.messages.len() - 1,
                });
                let mut incoming = inbox.session.messages.clone();
                inbox.picker_reader = inbox.take_painted_reader().map(Rc::new);
                assert_eq!(
                    inbox.picker_reader_fade(&id, &incoming, motion::QUICK),
                    Duration::ZERO
                );
                assert_eq!(
                    inbox.picker_reader_fade("different", &incoming, motion::QUICK),
                    motion::QUICK
                );
                Rc::get_mut(inbox.picker_reader.as_mut().unwrap())
                    .unwrap()
                    .quotes
                    .insert("quote".into());
                assert_eq!(
                    inbox.picker_reader_fade(&id, &incoming, motion::QUICK),
                    motion::QUICK
                );

                let reader = Rc::get_mut(inbox.picker_reader.as_mut().unwrap()).unwrap();
                reader.quotes.clear();
                reader.at_default_landing = false;
                assert_eq!(
                    inbox.picker_reader_fade(&id, &incoming, motion::QUICK),
                    motion::QUICK
                );

                Rc::get_mut(inbox.picker_reader.as_mut().unwrap())
                    .unwrap()
                    .at_default_landing = true;
                incoming[0].expanded = !incoming[0].expanded;
                assert_eq!(
                    inbox.picker_reader_fade(&id, &incoming, motion::QUICK),
                    motion::QUICK
                );
            })
            .unwrap();
    }

    #[test]
    fn a_cold_open_paints_the_selected_subject_before_laying_out_its_body() {
        use std::sync::atomic::Ordering;

        use crate::model::search::{Hit, SearchReply};

        const TITLE: &str = "A different newsletter";
        for (reply_is_ready, refreshing_search, reopen, ready_while_closed) in [
            (false, false, false, false),
            (true, false, false, false),
            (true, true, false, false),
            (true, false, true, false),
            (true, true, true, false),
            (true, true, true, true),
        ] {
            let (mut app, window) = pending_inbox();
            if reopen {
                app.simulate_window_resize(
                    window.into(),
                    gpui::size(gpui::px(490.), gpui::px(720.)),
                );
            }
            window
                .update(&mut app, |inbox, window, cx| {
                    inbox.first_preview = FirstPreview::Off;
                    inbox.session.loading = false;
                    inbox.session.pane = Pane::List;
                    let mut rows = inbox.session.threads.clone();
                    let mut row = rows[0].clone();
                    row.id = "cold-newsletter".into();
                    row.subject = TITLE.into();
                    row.snippet = "Stored newsletter preview".into();
                    row.unread = refreshing_search;
                    if refreshing_search {
                        inbox.session.on_key(KeyId::Char('/'), 10);
                        inbox.session.type_search("newsletter");
                        let mut reply = SearchReply {
                            rows: vec![row.clone()],
                            hits: [(
                                row.id.clone(),
                                Hit {
                                    message: fell_core::MessageId("cold-newsletter-body".into()),
                                    related: false,
                                    preview: None,
                                    folder: Some("INBOX".into()),
                                },
                            )]
                            .into(),
                            correction: None,
                            error: None,
                        };
                        assert!(
                            inbox
                                .session
                                .apply_search_reply(inbox.session.search_generation, &mut reply)
                        );
                        inbox.session.search.as_mut().unwrap().editing = false;
                    } else {
                        rows.push(row.clone());
                        inbox.session.set_threads(rows);
                    }
                    inbox.session.cursor_id = Some(row.id.clone());
                    window.focus(&inbox.focus);
                    cx.notify();
                })
                .unwrap();
            let receive = |inbox: &mut super::Inbox,
                           mut ready: Vec<super::ConvMessage>,
                           generation: u64,
                           cx: &mut gpui::Context<super::Inbox>| {
                ready.retain(|message| message.expanded);
                for message in &mut ready {
                    message.id = "cold-newsletter-body".into();
                }
                inbox.receive_conversation(
                    "cold-newsletter".into(),
                    generation,
                    std::time::Instant::now(),
                    Ok(Some(super::ConversationRead {
                        notes: None,
                        latest_note: None,
                        note_generation: inbox.note_generation,
                        view: ready,
                        reads: Default::default(),
                        matches: None,
                    })),
                    cx,
                );
            };
            let mut reopen_reply = None;
            if reopen && refreshing_search {
                reopen_reply = Some(
                    window
                        .update(&mut app, |inbox, _, cx| {
                            let messages = inbox.session.messages.clone();
                            let before = inbox.before_step();
                            let step = inbox.session.on_key(KeyId::Enter, 10);
                            inbox.apply_step(step, before, cx);
                            assert!(!inbox.session.search_results_current());
                            (messages, inbox.conv_gen.load(Ordering::SeqCst))
                        })
                        .unwrap(),
                );
                window
                    .update(&mut app, |inbox, _, cx| {
                        let opening = inbox.active_opening_reader().unwrap();
                        assert!(
                            !opening.first_frame,
                            "the first reader frame already painted"
                        );
                        let before = inbox.before_step();
                        let step = inbox.session.on_key(KeyId::Char('h'), 10);
                        inbox.apply_step(step, before, cx);
                        assert_eq!(inbox.session.pane, Pane::List);
                        assert!(!inbox.session.search_results_current());
                    })
                    .unwrap();
                if ready_while_closed {
                    let (ready, generation) = reopen_reply.take().unwrap();
                    window
                        .update(&mut app, |inbox, _, cx| {
                            receive(inbox, ready, generation, cx);
                            assert_eq!(inbox.open_thread.as_deref(), Some("cold-newsletter"));
                        })
                        .unwrap();
                }
            } else if reopen {
                window
                    .update(&mut app, |inbox, _, cx| {
                        let messages = inbox.session.messages.clone();
                        for key in [KeyId::Enter, KeyId::Escape] {
                            let before = inbox.before_step();
                            let step = inbox.session.on_key(key, 10);
                            inbox.apply_step(step, before, cx);
                        }
                        assert_eq!(inbox.session.pane, Pane::List);
                        let generation = inbox.conv_gen.load(Ordering::SeqCst);
                        receive(inbox, messages, generation, cx);
                    })
                    .unwrap();
            }
            READER_TITLES.with_borrow_mut(Vec::clear);
            window
                .update(&mut app, |inbox, _, cx| {
                    let before = inbox.before_step();
                    let step = inbox.session.on_key(KeyId::Enter, 10);
                    if reopen && !refreshing_search {
                        assert!(inbox.active_opening_reader().unwrap().reply.is_some());
                    }
                    let ready = inbox.session.messages.clone();
                    inbox.apply_step(step, before, cx);
                    assert_eq!(inbox.session.pane, Pane::Conversation);
                    if refreshing_search {
                        assert!(!inbox.session.search_results_current());
                    }
                    if ready_while_closed {
                        assert!(!inbox.session.messages.is_empty());
                        return;
                    }
                    if reply_is_ready && (!reopen || refreshing_search) {
                        let (ready, generation) = reopen_reply
                            .unwrap_or_else(|| (ready, inbox.conv_gen.load(Ordering::SeqCst)));
                        receive(inbox, ready, generation, cx);
                        assert!(
                            inbox.session.messages.is_empty(),
                            "layout ran on the open frame"
                        );
                        assert!(inbox.active_opening_reader().unwrap().reply.is_some());
                    }
                    assert!(inbox.session.messages.is_empty());
                })
                .unwrap();
            READER_TITLES.with_borrow(|drawn| {
                assert_eq!(drawn.first().map(String::as_str), Some(TITLE));
                assert!(drawn.iter().all(|title| title == TITLE));
            });
            window
                .update(&mut app, |inbox, _, cx| {
                    if !ready_while_closed {
                        let opening = inbox.active_opening_reader().expect("pending conversation");
                        assert!(!opening.first_frame);
                        assert!(
                            opening.reply.is_none(),
                            "the next frame owns the ready reply"
                        );
                    }
                    if reopen && refreshing_search {
                        let before = inbox.before_step();
                        let step = inbox.session.on_key(KeyId::Escape, 10);
                        inbox.apply_step(step, before, cx);
                        assert!(inbox.session.search.is_none(), "Escape still ends search");
                    }
                })
                .unwrap();
        }
    }

    #[test]
    fn a_cold_open_lands_the_selected_message_after_the_body_reply() {
        use std::sync::atomic::Ordering;

        use crate::model::search::{Hit, SearchReply};
        use fell_core::{MessageId, SearchMatch};

        const COUNT: usize = 60;
        const SEARCH_HIT: usize = 32;
        const THREAD: &str = "cold-long-thread";

        for searching in [false, true] {
            let (mut app, window) = pending_inbox();
            let target = if searching { SEARCH_HIT } else { COUNT - 1 };
            let (view, generation, search_generation) = window
                .update(&mut app, |inbox, window, cx| {
                    inbox.first_preview = FirstPreview::Off;
                    inbox.session.loading = false;
                    inbox.session.pane = Pane::List;
                    inbox.session.read_dwell_ms = 800;
                    let mut row = inbox.session.threads[0].clone();
                    row.id = THREAD.into();
                    row.subject = "Long cold conversation".into();
                    row.message_count = COUNT;
                    row.unread = !searching;

                    let mut sample = inbox.session.messages[0].clone();
                    sample.rich = super::Rich::Plain;
                    sample.body_state = fell_core::BodyState::Stored;
                    let view: Vec<_> = (0..COUNT)
                        .map(|index| {
                            let mut message = sample.clone();
                            message.id = format!("message-{index}");
                            message.expanded = index == COUNT - 1;
                            message
                        })
                        .collect();
                    let search_generation = if searching {
                        inbox.session.on_key(KeyId::Char('/'), 10);
                        inbox.session.type_search("cold conversation");
                        let generation = inbox.session.search_generation;
                        let mut results = SearchReply {
                            rows: vec![row],
                            hits: [(
                                THREAD.into(),
                                Hit {
                                    message: MessageId(view[target].id.clone()),
                                    related: false,
                                    preview: None,
                                    folder: Some("INBOX".into()),
                                },
                            )]
                            .into(),
                            correction: None,
                            error: None,
                        };
                        assert!(inbox.session.apply_search_reply(generation, &mut results));
                        inbox.session.on_key(KeyId::Enter, 10);
                        Some(generation)
                    } else {
                        inbox.session.set_threads(vec![row]);
                        None
                    };
                    inbox.session.cursor_id = Some(THREAD.into());
                    window.focus(&inbox.focus);
                    let before = inbox.before_step();
                    let step = inbox.session.on_key(KeyId::Enter, 10);
                    assert_eq!(step.read_after.is_some(), !searching);
                    inbox.apply_step(step, before, cx);
                    assert!(inbox.session.messages.is_empty());
                    assert!(inbox.active_opening_reader().unwrap().first_frame);
                    (
                        view,
                        inbox.conv_gen.load(Ordering::SeqCst),
                        search_generation,
                    )
                })
                .unwrap();

            window
                .update(&mut app, |inbox, _, cx| {
                    assert!(!inbox.active_opening_reader().unwrap().first_frame);
                    let matches = search_generation.map(|generation| {
                        (
                            generation,
                            vec![SearchMatch {
                                message: MessageId(view[target].id.clone()),
                                preview: None,
                            }],
                        )
                    });
                    inbox.receive_conversation(
                        THREAD.into(),
                        generation,
                        Instant::now(),
                        Ok(Some(super::ConversationRead {
                            notes: None,
                            latest_note: None,
                            note_generation: inbox.note_generation,
                            view,
                            reads: Default::default(),
                            matches,
                        })),
                        cx,
                    );
                    assert_eq!(inbox.session.message_cursor, target);
                })
                .unwrap();
            window
                .update(&mut app, |inbox, _, _| {
                    let scroll = &inbox.conv_scroll;
                    let viewport = scroll.bounds();
                    let card = scroll
                        .bounds_for_item(target + usize::from(inbox.conv_note_slot))
                        .expect("the target message was laid out");
                    let offset = scroll.offset().y;
                    assert!(
                        offset < gpui::px(0.),
                        "searching={searching} stayed at the top"
                    );
                    let heading = card.top() + offset;
                    assert!(
                        heading >= viewport.top() && heading < viewport.bottom(),
                        "searching={searching} heading={heading:?} viewport={viewport:?}",
                    );
                })
                .unwrap();
        }
    }

    #[test]
    fn a_cold_reader_reply_stays_parked_while_the_picker_holds_the_old_thread() {
        use std::sync::atomic::Ordering;

        let (mut app, window) = pending_inbox();
        window
            .update(&mut app, |inbox, _, cx| {
                inbox.first_preview = FirstPreview::Off;
                inbox.session.loading = false;
                inbox.session.pane = Pane::Conversation;
                inbox.conv_layout_current = true;
                inbox.painted_reader = Some(super::ReaderLayout {
                    columns: ReaderColumns::split(590., inbox.theme.ui_px),
                    left: 410.,
                    focus: 0.,
                    message_cursor: inbox.session.messages.len() - 1,
                });
                inbox.session.overlay = Overlay::Folders;
                inbox.session.folder_intent = super::FolderIntent::Move;
                let now = inbox.motion.clock.now();
                inbox.motion.observe(&inbox.session, (true, true), now);
                inbox.session.overlay = Overlay::None;
                inbox.motion.accept_move_picker(now);

                let mut row = inbox.session.threads[0].clone();
                row.id = "cold-after-picker".into();
                row.subject = "Another message after the picker".into();
                inbox.session.set_threads(vec![row.clone()]);
                inbox.session.cursor_id = Some(row.id.clone());
                inbox.start_opening_reader(cx);
                assert!(inbox.picker_reader.is_some());
                inbox.receive_conversation(
                    row.id,
                    inbox.conv_gen.load(Ordering::SeqCst),
                    Instant::now(),
                    Ok(Some(super::ConversationRead {
                        notes: None,
                        latest_note: None,
                        note_generation: inbox.note_generation,
                        view: Vec::new(),
                        reads: Default::default(),
                        matches: None,
                    })),
                    cx,
                );
            })
            .unwrap();

        READER_TITLES.with_borrow_mut(Vec::clear);
        window
            .update(&mut app, |inbox, _, cx| {
                let opening = inbox
                    .active_opening_reader()
                    .expect("cold reader still pending");
                assert!(opening.first_frame);
                assert!(opening.reply.is_some());
                inbox.motion.finish_move_picker_hold();
                cx.notify();
            })
            .unwrap();
        READER_TITLES.with_borrow(|titles| {
            assert_eq!(
                titles.first().map(String::as_str),
                Some("Another message after the picker")
            );
        });
        window
            .update(&mut app, |inbox, _, _| {
                let opening = inbox.active_opening_reader().expect("reply is deferred");
                assert!(!opening.first_frame);
                assert!(opening.reply.is_none());
            })
            .unwrap();
    }

    #[test]
    fn an_empty_reply_finishes_a_cold_open_and_refreshes_the_folder() {
        use std::sync::atomic::Ordering;

        for folder_read_in_flight in [false, true] {
            let (mut app, window) = pending_inbox();
            let (id, subject, generation) = window
                .update(&mut app, |inbox, window, cx| {
                    inbox.first_preview = FirstPreview::Off;
                    inbox.session.loading = false;
                    inbox.session.pane = Pane::List;
                    let mut row = inbox.session.threads[0].clone();
                    row.id = "vanished-thread".into();
                    row.unread = false;
                    inbox.session.set_threads(vec![row.clone()]);
                    inbox.session.cursor_id = Some(row.id.clone());

                    window.focus(&inbox.focus);
                    let before = inbox.before_step();
                    let step = inbox.session.on_key(KeyId::Enter, 10);
                    inbox.apply_step(step, before, cx);
                    assert_eq!(inbox.session.pane, Pane::Conversation);
                    assert!(inbox.active_opening_reader().is_some());
                    READER_OPENING_CARDS.with(|count| count.set(0));
                    (row.id, row.subject, inbox.conv_gen.load(Ordering::SeqCst))
                })
                .unwrap();
            READER_OPENING_CARDS.with(|count| assert!(count.get() > 0));

            READER_OPENING_CARDS.with(|count| count.set(0));
            window
                .update(&mut app, |inbox, _, cx| {
                    inbox.read_in_flight = folder_read_in_flight;
                    inbox.refresh_in_flight = false;
                    inbox.read_wanted = None;
                    let read_gen = inbox.read_gen;
                    inbox.receive_conversation(
                        id.clone(),
                        generation,
                        Instant::now(),
                        Ok(Some(super::ConversationRead {
                            notes: None,
                            latest_note: None,
                            note_generation: inbox.note_generation,
                            view: Vec::new(),
                            reads: Default::default(),
                            matches: None,
                        })),
                        cx,
                    );
                    assert!(inbox.opening_reader.is_none(), "loading never finished");
                    assert_eq!(inbox.shown_subject(), subject);
                    assert!(inbox.session.messages.is_empty());
                    if folder_read_in_flight {
                        assert!(inbox.read_wanted.is_some());
                    } else {
                        assert!(inbox.read_in_flight);
                        assert!(inbox.read_gen > read_gen);
                    }
                })
                .unwrap();
            READER_OPENING_CARDS.with(|count| assert_eq!(count.get(), 0));
        }
    }

    #[test]
    fn an_account_fade_does_not_restore_the_cold_reader_card() {
        use std::sync::atomic::Ordering;

        let (mut app, window) = pending_inbox();
        let message = window
            .update(&mut app, |inbox, window, cx| {
                inbox.first_preview = FirstPreview::Off;
                inbox.session.loading = false;
                inbox.session.pane = Pane::List;
                let mut row = inbox.session.threads[0].clone();
                row.id = "cold-thread".into();
                row.unread = false;
                inbox.session.set_threads(vec![row.clone()]);
                inbox.session.cursor_id = Some(row.id);

                let mut message = inbox.session.messages[0].clone();
                message.id = "cold-message".into();
                message.rich = super::Rich::Plain;
                message.expanded = true;
                message.body_state = fell_core::BodyState::Stored;
                window.focus(&inbox.focus);
                let before = inbox.before_step();
                let step = inbox.session.on_key(KeyId::Enter, 10);
                inbox.apply_step(step, before, cx);

                let now = inbox.motion.clock.now();
                inbox.opening_reader.as_mut().unwrap().notice = Some(now - motion::FADE);
                READER_OPENING_CARDS.with(|count| count.set(0));
                message
            })
            .unwrap();
        READER_OPENING_CARDS.with(|count| assert!(count.get() > 0));

        window
            .update(&mut app, |inbox, _, cx| {
                inbox.receive_conversation(
                    "cold-thread".into(),
                    inbox.conv_gen.load(Ordering::SeqCst),
                    std::time::Instant::now(),
                    Ok(Some(super::ConversationRead {
                        notes: None,
                        latest_note: None,
                        note_generation: inbox.note_generation,
                        view: vec![message],
                        reads: Default::default(),
                        matches: None,
                    })),
                    cx,
                );
                assert_eq!(inbox.open_thread.as_deref(), Some("cold-thread"));
                inbox.settle_motion();
                cx.notify();
            })
            .unwrap();

        READER_OPENING_CARDS.with(|count| count.set(0));
        READER_TITLES.with(|titles| titles.borrow_mut().clear());
        window
            .update(&mut app, |inbox, _, cx| {
                let now = inbox.motion.clock.now();
                assert_eq!(inbox.motion.arrival(now), 1.);
                inbox.account_reader_arrival = Some(super::AccountReaderArrival::Fading(
                    motion::Transition::new(now, motion::FADE),
                ));
                cx.notify();
            })
            .unwrap();
        READER_TITLES.with(|titles| assert!(!titles.borrow().is_empty()));
        READER_OPENING_CARDS.with(|count| assert_eq!(count.get(), 0));
        window
            .update(&mut app, |inbox, _, _| {
                assert!(inbox.account_reader_arrival.is_some());
                assert!(inbox.opening_reader.is_none());
            })
            .unwrap();
    }

    #[test]
    fn a_pending_web_body_keeps_room_for_formatting_with_only_a_short_preview() {
        use super::{ConvFrame, ConvMessage, Rich, measured_message_body};
        use gpui::{Context, ParentElement, Render, Styled, Window, px};
        use std::{cell::Cell, rc::Rc};

        struct BodyProbe {
            message: ConvMessage,
            preview_height: f32,
            measured: Rc<Cell<f32>>,
        }

        impl Render for BodyProbe {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let mut frame = ConvFrame::default();
                frame
                    .body_probes
                    .insert(self.message.id.clone(), self.measured.clone());
                div().child(measured_message_body(
                    &self.message,
                    ReaderColumns::split(500., 15.),
                    &frame,
                    div().h(px(self.preview_height)).into_any_element(),
                ))
            }
        }

        let (mut app, inbox) = pending_inbox();
        let message = inbox
            .update(&mut app, |inbox, _, _| inbox.session.messages[0].clone())
            .unwrap();
        for (rich, preview_height, expected) in [
            (Rich::PendingWeb, 22., 100.),
            (Rich::PendingWeb, 140., 140.),
            (Rich::Pending, 22., 22.),
        ] {
            let mut message = message.clone();
            message.rich = rich;
            let measured = Rc::new(Cell::new(0.));
            app.add_window(|_, _| BodyProbe {
                message,
                preview_height,
                measured: measured.clone(),
            });
            assert_eq!(measured.get(), expected);
        }
    }

    #[test]
    fn pending_bodies_settle_without_a_cursor() {
        with_pending_inbox(|inbox, cx| {
            inbox.session.cursor_id = None;
            inbox.read_selected_messages(true, cx);
            assert!(inbox.session.messages.is_empty());
            assert!(
                inbox
                    .pending_bodies
                    .fade(inbox.motion.clock.now())
                    .is_none()
            );
        });
    }

    #[test]
    fn pending_bodies_settle_when_switching_to_a_draft() {
        with_pending_inbox(|inbox, cx| {
            inbox.session.threads[0].draft = Some("local-draft".into());
            inbox.read_selected_messages(true, cx);
            assert!(inbox.session.messages.is_empty());
            assert!(
                inbox
                    .pending_bodies
                    .fade(inbox.motion.clock.now())
                    .is_none()
            );
        });
    }

    #[test]
    fn pending_bodies_fade_when_the_conversation_read_fails() {
        with_pending_inbox(|inbox, cx| {
            let id = inbox.open_thread.clone().unwrap();
            inbox.receive_conversation(
                id,
                1,
                Instant::now(),
                Err("failed to read thread".into()),
                cx,
            );
            assert!(
                inbox
                    .pending_bodies
                    .fade(inbox.motion.clock.now())
                    .is_some()
            );
        });
    }

    #[test]
    fn pending_bodies_wait_on_the_folder_read_after_the_open_thread_reads_empty() {
        with_pending_inbox(|inbox, cx| {
            let id = inbox.open_thread.clone().unwrap();
            inbox.read_in_flight = true;
            let reply = super::ConversationRead {
                notes: None,
                latest_note: None,
                note_generation: 0,
                view: Vec::new(),
                reads: Default::default(),
                matches: None,
            };
            inbox.receive_conversation(id, 1, Instant::now(), Ok(Some(reply)), cx);
            assert!(inbox.pending_bodies.downloading(&inbox.session.sync));
            assert!(
                inbox
                    .pending_bodies
                    .fade(inbox.motion.clock.now())
                    .is_none()
            );
            let id = inbox.open_thread.clone().unwrap();
            let reply = super::ConversationRead {
                notes: None,
                latest_note: None,
                note_generation: 0,
                view: inbox.session.messages.clone(),
                reads: Default::default(),
                matches: None,
            };
            inbox.receive_conversation(id, 1, Instant::now(), Ok(Some(reply)), cx);
            let now = inbox.motion.clock.now();
            inbox.apply_body_refresh(now);
        });
    }

    #[test]
    fn pending_bodies_fade_when_the_folder_read_fails() {
        with_pending_inbox(|inbox, cx| {
            inbox.show_threads(
                (inbox.session.folder.clone(), None),
                Err("failed to read folder".into()),
                super::ReadIntent::default(),
                false,
                cx,
            );
            assert!(
                inbox
                    .pending_bodies
                    .fade(inbox.motion.clock.now())
                    .is_some()
            );
        });
    }

    #[test]
    fn pending_bodies_settle_during_stale_search_and_reread_the_same_preview() {
        use crate::model::search::{Hit, SearchReply};
        use std::sync::atomic::Ordering;

        with_pending_inbox(|inbox, cx| {
            let row = inbox.session.threads[0].clone();
            let reply = || SearchReply {
                rows: vec![row.clone()],
                hits: [(
                    row.id.clone(),
                    Hit {
                        message: fell_core::MessageId("fixture-message".into()),
                        related: false,
                        preview: None,
                        folder: Some("INBOX".into()),
                    },
                )]
                .into(),
                correction: None,
                error: None,
            };
            inbox.session.on_key(KeyId::Char('/'), 10);
            inbox.session.type_search("field");
            assert!(
                inbox
                    .session
                    .apply_search_reply(inbox.session.search_generation, &mut reply())
            );
            inbox.session.type_search(" notes");
            assert!(!inbox.session.search_results_current());

            inbox.read_selected_messages(true, cx);
            assert_eq!(
                crate::present::missing_body_line(
                    fell_core::BodyState::Pending,
                    inbox.pending_bodies.downloading(&inbox.session.sync),
                )
                .as_deref(),
                Some("Downloading…")
            );
            assert!(
                inbox
                    .pending_bodies
                    .fade(inbox.motion.clock.now())
                    .is_none()
            );
            let before = inbox.conv_gen.load(Ordering::SeqCst);

            inbox.show_search_reply(inbox.session.search_generation, reply(), cx);
            assert_eq!(inbox.conv_gen.load(Ordering::SeqCst), before + 1);
            assert_eq!(inbox.open_thread.as_deref(), Some(row.id.as_str()));
            assert!(inbox.pending_bodies.downloading(&inbox.session.sync));

            let mut view = inbox.session.messages.clone();
            view[0].body_state = fell_core::BodyState::Stored;
            inbox.receive_conversation(
                row.id,
                before + 1,
                Instant::now(),
                Ok(Some(super::ConversationRead {
                    notes: None,
                    latest_note: None,
                    note_generation: 0,
                    view,
                    reads: Default::default(),
                    matches: None,
                })),
                cx,
            );
            let now = inbox.motion.clock.now();
            inbox.apply_body_refresh(now);
            assert!(
                inbox
                    .pending_bodies
                    .fade(inbox.motion.clock.now())
                    .is_none()
            );
        });
    }

    #[test]
    fn pending_bodies_settle_when_the_search_reply_fails() {
        with_pending_inbox(|inbox, cx| {
            inbox.session.on_key(KeyId::Char('/'), 10);
            inbox.session.type_search("field");
            inbox.session.cursor_id.clone_from(&inbox.open_thread);
            inbox.read_selected_messages(true, cx);
            assert!(inbox.search_view.refresh_open_after_reply);
            assert!(inbox.pending_bodies.downloading(&inbox.session.sync));

            inbox.show_search_reply(
                inbox.session.search_generation,
                crate::model::search::SearchReply {
                    rows: Vec::new(),
                    hits: Default::default(),
                    correction: None,
                    error: Some("failed to search".into()),
                },
                cx,
            );
            assert!(!inbox.search_view.refresh_open_after_reply);
            assert!(
                inbox
                    .pending_bodies
                    .fade(inbox.motion.clock.now())
                    .is_some()
            );
        });
    }

    #[test]
    fn open_search_match_holds_its_height_through_the_post_sync_reread() {
        use crate::model::search::{Hit, MatchLanding, SearchReply};
        use fell_core::{MessageId, SearchMatch, SearchPreview};

        with_pending_inbox(|inbox, cx| {
            let row = inbox.session.threads[0].clone();
            let message = MessageId(inbox.session.messages[0].id.clone());
            let reply = || SearchReply {
                rows: vec![row.clone()],
                hits: [(
                    row.id.clone(),
                    Hit {
                        message: message.clone(),
                        related: false,
                        preview: None,
                        folder: Some("INBOX".into()),
                    },
                )]
                .into(),
                correction: None,
                error: None,
            };
            let hit = |text: &str| SearchMatch {
                message: message.clone(),
                preview: Some(SearchPreview {
                    text: format!("Harbor {text}"),
                    highlights: std::iter::once(0..6).collect(),
                }),
            };
            let now = Instant::now();
            inbox.session.on_key(KeyId::Char('/'), 10);
            inbox.session.type_search("Harbor");
            let generation = inbox.session.search_generation;
            assert!(inbox.session.apply_search_reply(generation, &mut reply()));
            inbox.session.search.as_mut().unwrap().editing = false;
            inbox.session.pane = super::Pane::Conversation;
            inbox.session.set_search_matches(
                generation,
                &row.id,
                vec![hit("checkpoint")],
                MatchLanding::Best,
            );
            let line = |inbox: &mut super::Inbox, at| {
                let frame = inbox.search_match_frame(at, inbox.search_preview_current());
                (frame.reserved_height(&inbox.theme), frame.animating)
            };
            let (height, animating) = line(inbox, now);
            assert_eq!(height, inbox.theme.ui_px + 20.);
            assert!(!animating);

            let mut previous_height = height;
            for (step, (matches, target_height, changes)) in [
                (vec![hit("checkpoint")], height, false),
                (vec![hit("checkpoint revised")], height, true),
                (Vec::new(), 0., true),
                (vec![hit("checkpoint")], height, true),
            ]
            .into_iter()
            .enumerate()
            {
                let now = now + Duration::from_secs(step as u64 + 1);
                if step == 0 {
                    inbox.session.search.as_mut().unwrap().editing = true;
                    inbox.session.type_search(" checkpoint");
                    inbox.session.search.as_mut().unwrap().editing = false;
                    inbox.read_selected_messages(true, cx);
                    assert!(inbox.search_view.refresh_open_after_reply);
                } else {
                    assert!(inbox.session.refresh_search(now));
                }
                assert_eq!(line(inbox, now), (previous_height, false));
                let generation = inbox.session.search_generation;
                inbox.show_search_reply(generation, reply(), cx);
                assert!(!inbox.search_preview_current());
                assert!(inbox.quiet_search_preview());
                assert_eq!(line(inbox, now), (previous_height, false));

                let read = inbox.conv_gen.load(std::sync::atomic::Ordering::SeqCst);
                inbox.receive_conversation(
                    row.id.clone(),
                    read,
                    Instant::now(),
                    Ok(Some(super::ConversationRead {
                        notes: None,
                        latest_note: None,
                        note_generation: 0,
                        view: inbox.session.messages.clone(),
                        reads: Default::default(),
                        matches: Some((generation, matches)),
                    })),
                    cx,
                );
                inbox.apply_body_refresh(now);
                assert!(inbox.search_preview_current());
                assert_eq!(line(inbox, now), (previous_height, changes));
                let (halfway, _) = line(inbox, now + motion::FADE / 2);
                if previous_height != target_height {
                    assert!(halfway > 0. && halfway < height);
                } else {
                    assert_eq!(halfway, height);
                }
                assert_eq!(line(inbox, now + motion::FADE), (target_height, false));
                previous_height = target_height;
            }
        });
    }

    #[test]
    fn reader_status_fades_and_reduced_motion_keeps_a_readable_minimum() {
        use super::{ReaderLabel, ReaderStatus};

        let now = Instant::now();
        let motion = motion::Motion::new(true);
        let mut status = ReaderStatus::default();
        let layer = |status: &mut ReaderStatus, label, after| {
            status
                .frame(label, now + Duration::from_millis(after), motion)
                .layers
        };
        let loading = Some(ReaderLabel::Loading);
        let checking = Some(ReaderLabel::Checking);
        assert_eq!(
            layer(&mut status, loading, 0),
            [None, Some((ReaderLabel::Loading, 0.))]
        );
        assert!(layer(&mut status, loading, 16)[1].unwrap().1 > 0.);
        assert_eq!(
            layer(&mut status, checking, 120),
            [
                Some((ReaderLabel::Loading, 1.)),
                Some((ReaderLabel::Checking, 0.))
            ]
        );
        let [old, new] = layer(&mut status, checking, 180);
        assert!((0.0..1.0).contains(&old.unwrap().1));
        assert!((0.0..1.0).contains(&new.unwrap().1));
        assert_eq!(
            layer(&mut status, None, 240),
            [None, Some((ReaderLabel::Checking, 1.))]
        );
        assert_eq!(
            layer(&mut status, None, 315),
            [None, Some((ReaderLabel::Checking, 1.))]
        );
        assert_eq!(
            layer(&mut status, None, 316),
            [Some((ReaderLabel::Checking, 1.)), None]
        );
        assert_eq!(layer(&mut status, None, 436), [None, None]);

        let mut status = ReaderStatus::default();
        layer(&mut status, loading, 0);
        layer(&mut status, loading, 16);
        layer(&mut status, None, 55);
        assert!(layer(&mut status, None, 204)[1].is_some());
        assert_eq!(
            layer(&mut status, None, 205),
            [Some((ReaderLabel::Loading, 1.)), None]
        );
        assert_eq!(layer(&mut status, None, 325), [None, None]);

        let mut status = ReaderStatus::default();
        layer(&mut status, loading, 0);
        assert_eq!(layer(&mut status, None, 20), [None, None]);

        let mut status = ReaderStatus::default();
        let motion = motion::Motion::new(false);
        let layer = |status: &mut ReaderStatus, label, after| {
            status
                .frame(label, now + Duration::from_millis(after), motion)
                .layers
        };
        assert_eq!(
            layer(&mut status, loading, 0),
            [None, Some((ReaderLabel::Loading, 1.))]
        );
        assert_eq!(
            layer(&mut status, None, 299),
            [None, Some((ReaderLabel::Loading, 1.))]
        );
        assert_eq!(layer(&mut status, None, 300), [None, None]);
    }

    #[test]
    fn a_fast_fetch_leaves_the_gates_open_for_slow_html_preparation() {
        use super::{BodyRefresh, InboxMotion, ReaderBodies, ReaderLabel, Rich, Session};
        use crate::{fixtures, keymap::Keymap};
        use fell_core::{
            BodyState, Disposition, FolderRoles, MimePart, PartRole, ReaderParts, Store,
            TransferEncoding,
        };

        let store = Store::open_in_memory().unwrap();
        let account = fixtures::fixture_account();
        store.upsert_account(&account).unwrap();
        fixtures::seed_if_empty(&store, &account).unwrap();
        let thread = &store.list_threads(&account.id).unwrap()[0].thread_id;
        let mut message = super::read_conversation(
            &store,
            &account.id,
            thread,
            (&account.email, &FolderRoles::default(), &[], "INBOX"),
        )
        .unwrap()
        .remove(0);
        let id = message.id.clone();
        message.expanded = true;
        message.reader_parts = ReaderParts::Unknown;
        message.rich = Rich::Pending;
        message.body_state = BodyState::Pending;
        message.body.blocks.clear();
        message.attachments.push(MimePart {
            section: "2".into(),
            role: PartRole::Attachment,
            mime_type: "text/plain".into(),
            filename: Some("Release checklist.txt".into()),
            size: 8,
            encoded_size: 8,
            encoding: TransferEncoding::Identity,
            content_id: None,
            disposition: Disposition::Attachment,
            nested: false,
        });
        let mut session = Session::new(
            String::new(),
            account.email,
            SyncKind::LocalOffline,
            Keymap::default(),
        );
        session.set_messages(vec![message]);
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        let mut reader = ReaderBodies::default();
        reader.started.insert(id.clone(), now);
        reader.fast_completed.insert(id.clone());
        let mut motion = InboxMotion::new(motion::Motion::new(false));

        let waiting = reader.labels(&session, at(110), at(110), &mut motion);
        assert_eq!(
            waiting[&id].layers,
            [None, None],
            "no stale structure check after a fast fetch"
        );
        assert!(!waiting[&id].show_chips);

        session.messages[0].reader_parts = ReaderParts::Ready;
        session.messages[0].body_state = BodyState::Stored;
        let waiting = reader.feedback(&session, true, at(399), at(399), &mut motion);
        assert_eq!(
            waiting.part_status[&id].layers,
            [None, Some((ReaderLabel::Loading, 1.))]
        );
        assert!(!waiting.part_status[&id].show_chips);
        let leaving = reader.feedback(&session, false, at(400), at(400), &mut motion);
        assert!(std::sync::Arc::ptr_eq(&waiting, &leaving));
        assert!(!leaving.part_status[&id].show_chips);
        let mut other = session.messages[0].clone();
        other.id = "other@demo.test".into();
        other.expanded = false;
        session.messages.push(other);
        session.message_cursor = 1;
        let unfocused = reader.feedback(&session, true, at(400), at(400), &mut motion);
        assert_eq!(
            unfocused.part_status[&id].layers,
            waiting.part_status[&id].layers
        );
        assert!(!unfocused.part_status[&id].show_chips);
        session.message_cursor = 0;
        assert!(
            reader
                .feedback(&session, true, at(400), at(400), &mut motion)
                .part_status[&id]
                .show_chips
        );

        let mut reader = ReaderBodies::default();
        let mut motion = InboxMotion::new(motion::Motion::new(true));
        reader.started.insert(id.clone(), now);
        let pending = reader.labels(&session, at(180), at(180), &mut motion);
        assert!(
            !pending[&id].show_chips,
            "serve the body and attachments together in the middle band"
        );
        reader.body_probes[&id].set(60.);
        BodyRefresh {
            rich: [(id.clone(), Rich::Plain)].into(),
            ..BodyRefresh::default()
        }
        .apply(
            &mut session,
            &mut motion,
            at(200),
            |_| None,
            false,
            &mut reader,
        );
        assert!(reader.labels(&session, at(200), at(200), &mut motion)[&id].show_chips);
        assert!(motion.body_heights(at(200)).is_empty());
        assert_eq!(
            motion.body_alphas(at(250))[&id],
            motion.attachment_alphas(at(250))[&id]
        );
    }

    #[test]
    fn final_body_refresh_crossfades_only_bodies_still_missing() {
        use super::{BodyRefresh, ConvFrame, InboxMotion, PendingBodies, Session};
        use crate::{fixtures, keymap::Keymap, present};
        use fell_core::{BodyState, FolderRoles, Store};

        let store = Store::open_in_memory().unwrap();
        let account = fixtures::fixture_account();
        store.upsert_account(&account).unwrap();
        fixtures::seed_if_empty(&store, &account).unwrap();
        let id = &store.list_threads(&account.id).unwrap()[0].thread_id;
        let mut stored = super::read_conversation(
            &store,
            &account.id,
            id,
            (&account.email, &FolderRoles::default(), &[], "INBOX"),
        )
        .unwrap()
        .remove(0);
        stored.expanded = true;
        let mut missing = stored.clone();
        missing.id = "missing@demo.test".into();
        missing.body_state = BodyState::Pending;
        let mut was_pending = stored.clone();
        was_pending.body_state = BodyState::Pending;
        let mut session = Session::new(
            String::new(),
            account.email,
            SyncKind::LocalOffline,
            Keymap::default(),
        );
        session.set_messages(vec![missing.clone(), was_pending]);

        let now = Instant::now();
        let mut motion = InboxMotion::new(motion::Motion::new(true));
        let mut pending = PendingBodies::default();
        pending.wait_for_read(7);
        pending.applied(7, true, motion.motion, now);
        assert!(
            pending.downloading(&session.sync),
            "the old read cannot settle the pass"
        );
        assert_eq!(
            present::missing_body_line(missing.body_state, pending.downloading(&session.sync))
                .as_deref(),
            Some("Downloading…")
        );
        assert!(pending.fade(now).is_none());

        BodyRefresh {
            messages: Some((vec![missing, stored], 8)),
            ..BodyRefresh::default()
        }
        .apply(
            &mut session,
            &mut motion,
            now,
            |_| Some(100.),
            pending.downloading(&SyncKind::LocalOffline),
            &mut Default::default(),
        );
        pending.applied(
            8,
            present::awaiting_bodies(&session.messages),
            motion.motion,
            now,
        );
        let frames = |at| ConvFrame {
            syncing: pending.downloading(&session.sync),
            missing_fade: pending.fade(at),
            alphas: motion.body_alphas(at),
            heights: motion.body_heights(at),
            outgoing_placeholders: motion.body_placeholders(),
            ..ConvFrame::default()
        };
        let first = frames(now);
        let [missing, ready] = &session.messages[..] else {
            panic!("two messages")
        };
        assert_eq!(
            first.body_labels(missing),
            (0., Some("Downloading…".into()))
        );
        assert_eq!(first.body_labels(ready), (0., Some("Downloading…".into())));
        assert_eq!(first.heights[&ready.id], (100., 0.));
        let next = frames(now + Duration::from_millis(16));
        assert_eq!(next.body_labels(ready).0, next.heights[&ready.id].1);
        assert!(next.body_labels(ready).0 > 0.);
        assert!(next.body_labels(missing).0 > 0.);
        assert!(!next.heights.contains_key(&missing.id));
        let settled = frames(now + motion::FADE);
        assert_eq!(settled.body_labels(missing), (1., None));
        assert_eq!(
            present::missing_body_line(missing.body_state, settled.syncing).as_deref(),
            Some("Not downloaded yet")
        );
        assert_eq!(
            present::missing_body_line(ready.body_state, settled.syncing),
            None
        );
    }

    #[test]
    #[ignore = "requires an isolated nested Wayland compositor"]
    fn inbox_label_stays_put_with_late_total_and_growing_counts() {
        use crate::{keymap::Keymap, model::Session};
        use gpui::{App, Context, Render, Window, prelude::*, px};

        require_nested_wayland();

        struct Headers(Session, crate::theme::Theme);
        impl Render for Headers {
            fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let now = Instant::now();
                div().flex().flex_col().children([360., 980.].map(|width| {
                    let mut motion = super::InboxMotion::new(motion::Motion::new(true));
                    div().w(px(width)).children(
                        [
                            None,
                            Some(61),
                            Some(1061),
                            Some(7727),
                            Some(u32::MAX as usize),
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(step, unread)| {
                            let at = now + Duration::from_millis(step as u64 * 140);
                            motion.observe_header("INBOX", None, unread, at);
                            super::header(
                                &self.1,
                                &self.0,
                                ("INBOX", None),
                                &mut motion,
                                at + Duration::from_millis(60),
                                (width, window),
                                super::AccountHeaderFrame::default(),
                            )
                        }),
                    )
                }))
            }
        }

        gpui::Application::new().run(|cx: &mut App| {
            let window = cx
                .open_window(gpui::WindowOptions::default(), |_, cx| {
                    cx.new(|_| {
                        Headers(
                            Session::new(
                                "Robin Ellis",
                                "robin@demo.test",
                                SyncKind::LocalOffline,
                                Keymap::default(),
                            ),
                            crate::theme::load(),
                        )
                    })
                })
                .unwrap();
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
                cx.update(|cx| {
                    window
                        .update(cx, |_, window, cx| {
                            window.defer(cx, |window, cx| {
                                INBOX_LABEL_X.with_borrow_mut(Vec::clear);
                                window.draw(cx).clear();
                                INBOX_LABEL_X.with_borrow(|positions| {
                                    assert_eq!(positions.len(), 10);
                                    for width in positions.as_chunks::<5>().0 {
                                        assert!(width[0].0 > px(0.));
                                        assert!(
                                            width.iter().all(|(x, text)| *x == width[0].0
                                                && text.as_ref() == "Inbox"),
                                            "{width:?}"
                                        );
                                    }
                                });
                                cx.quit();
                            });
                        })
                        .unwrap();
                })
                .unwrap();
            })
            .detach();
        });
    }

    mod fit_benchmark;

    fn require_nested_wayland() {
        use std::os::unix::fs::FileTypeExt;
        use std::path::PathBuf;
        let display = PathBuf::from(std::env::var_os("WAYLAND_DISPLAY").unwrap());
        let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
        assert_eq!(
            std::env::var_os("FELL_TEST_NESTED_WAYLAND").as_deref(),
            Some(display.as_os_str())
        );
        assert!(display.is_absolute() && display.parent() == Some(runtime.as_path()));
        assert!(display.metadata().unwrap().file_type().is_socket());
        assert!(std::env::var_os("DISPLAY").is_none());
    }

    #[test]
    #[ignore = "requires an isolated nested Wayland compositor"]
    fn opening_landings_use_the_real_conversation_end_probe() {
        use super::{
            MessageProbes, ReaderLanding, ReaderTailPadding, ScrollAnchor, conversation_body,
        };
        use gpui::{App, Context, IntoElement, Render, ScrollHandle, Window, div, prelude::*, px};
        use std::cell::Cell;
        use std::rc::Rc;

        require_nested_wayland();

        struct Case {
            heights: &'static [f32],
            automatic: bool,
            pending: bool,
            expected_header: Option<usize>,
            newest_height: Rc<Cell<gpui::Pixels>>,
            scroll: ScrollHandle,
        }

        struct Landings(Vec<Case>);

        impl Render for Landings {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .flex()
                    .children(self.0.iter().enumerate().map(|(index, case)| {
                        let mut landing = ReaderLanding::default();
                        landing.hold(Some("newest"));
                        let padding = case.automatic.then(|| ReaderTailPadding {
                            viewport: px(340.),
                            held_y: None,
                            newest_height: case.newest_height.clone(),
                        });
                        let anchor = landing
                            .anchor(
                                Some("newest"),
                                ScrollAnchor {
                                    index: case.heights.len() - 1,
                                    y: px(0.),
                                    snap_headers: case.pending,
                                    body_scroll: None,
                                },
                                false,
                            )
                            .unwrap();
                        let probes = MessageProbes::new(anchor, case.heights.len(), None);
                        let cards: Vec<_> = case
                            .heights
                            .iter()
                            .enumerate()
                            .map(|(index, height)| {
                                let card = div().h(px(*height)).mb(px(8.)).into_any_element();
                                let card = match &padding {
                                    Some(padding) if index + 1 == case.heights.len() => {
                                        padding.wrap_newest(card)
                                    }
                                    _ => card,
                                };
                                probes.wrap(index, card)
                            })
                            .collect();
                        div()
                            .id(("case", index))
                            .flex()
                            .flex_col()
                            .w(px(125.))
                            .h(px(300.))
                            .child(conversation_body(
                                cards,
                                Some(case.scroll.clone()),
                                Some(probes),
                                (None, None),
                                padding.as_ref(),
                                1.,
                                None,
                            ))
                    }))
            }
        }

        let checked = Rc::new(Cell::new(false));
        let completed = checked.clone();
        gpui::Application::new().run(move |cx: &mut App| {
            let handle = cx
                .open_window(gpui::WindowOptions::default(), |_, cx| {
                    cx.new(|_| {
                        Landings(
                            [
                                (&[160., 90., 200., 80.][..], true, false, Some(3)),
                                (&[160., 90., 200., 68.][..], true, false, Some(3)),
                                (&[390., 430., 640., 230.][..], true, false, Some(3)),
                                (&[60., 80.][..], true, false, Some(1)),
                                (&[160., 400.][..], true, false, Some(1)),
                                (&[60., 280., 40.][..], false, true, None),
                            ]
                            .into_iter()
                            .map(|(heights, automatic, pending, expected_header)| Case {
                                heights,
                                automatic,
                                pending,
                                expected_header,
                                scroll: ScrollHandle::new(),
                                newest_height: Rc::default(),
                            })
                            .collect(),
                        )
                    })
                })
                .unwrap();
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
                cx.update(|cx| {
                    let entity = handle.entity(cx).unwrap();
                    handle
                        .update(cx, |_, window, cx| {
                            window.defer(cx, move |window, cx| {
                                window.draw(cx).clear();
                                for case in &entity.read(cx).0 {
                                    let view = case.scroll.bounds();
                                    let newest = case
                                        .scroll
                                        .bounds_for_item(case.heights.len() - 1)
                                        .unwrap();
                                    let offset = case.scroll.offset().y;
                                    if let Some(header) = case.expected_header {
                                        let header = case.scroll.bounds_for_item(header).unwrap();
                                        assert_eq!(header.top() + offset, view.top());
                                    } else {
                                        assert_eq!(offset, -case.scroll.max_offset().height);
                                        assert_eq!(offset, px(-124.));
                                    }
                                    let height = *case.heights.last().unwrap();
                                    if case.automatic {
                                        assert_eq!(case.newest_height.get(), px(height));
                                    }
                                    if px(height) <= view.size.height {
                                        assert!(
                                            newest.top() + offset + px(height) <= view.bottom()
                                        );
                                    }
                                    assert!(newest.top() + offset >= view.top());
                                    assert!(offset >= -case.scroll.max_offset().height);
                                }
                                completed.set(true);
                                cx.quit();
                            });
                        })
                        .unwrap();
                })
                .unwrap();
            })
            .detach();
        });
        assert!(checked.get());
    }

    #[test]
    fn collapsed_sender_budget_keeps_room_for_the_preview() {
        assert_eq!(collapsed_sender_budget(379., 11., 11., 44.), 140.);
        assert_eq!(collapsed_sender_budget(185., 18.2, 17.1, 72.), 113.);
        assert_eq!(collapsed_sender_budget(70., 18.2, 17.1, 72.), 52.);
        assert_eq!(collapsed_sender_budget(24., 18.2, 17.1, 72.), 24.);
        assert_eq!(collapsed_sender_budget(0., 18.2, 17.1, 72.), 0.);
    }

    #[test]
    fn an_unfocused_expanded_card_keeps_its_resting_fill() {
        for theme in crate::theme::every_test_theme() {
            let resting = motion::mix(theme.background, theme.surface, 0.4);
            assert_eq!(super::expanded_card_fill(&theme, 0.0), resting);
            assert_eq!(super::expanded_card_fill(&theme, 1.0), theme.surface);
            assert_eq!(
                super::expanded_card_fill(&theme, 0.5),
                motion::mix(theme.background, theme.surface, 0.7)
            );
        }
    }

    #[test]
    fn expanded_header_gives_the_sender_first_use_of_room_after_the_date() {
        let fields = [900.0, 135.0, 35.0, 30.0];
        assert_eq!(expanded_header_widths(1_200.0, fields), fields);
        assert_eq!(
            expanded_header_widths(502.0, [900.0, 135.0, 0.0, 30.0]),
            [452.0, 0.0, 0.0, 30.0]
        );
        assert_eq!(
            expanded_header_widths(219.0, [165.0, 135.0, 0.0, 30.0]),
            [165.0, 0.0, 0.0, 30.0]
        );

        let width = 150.0;
        let [sender, email, folders, date] =
            expanded_header_widths(width, [300.0, 225.0, 0.0, 55.0]);
        assert_eq!(date, 55.0);
        assert_eq!(sender, 75.0);
        assert_eq!(email, 0.0);
        assert!(sender + email + folders + date + MESSAGE_HEADER_GAP_PX * 2.0 <= width);

        let names = [360.0, 420.0, 460.0, 500.0, 560.0, 600.0]
            .map(|width| expanded_header_widths(width, [325.0, 280.0, 0.0, 55.0])[0]);
        assert!(names.windows(2).all(|pair| pair[0] <= pair[1]));
        assert_eq!(names[5], 325.0);
        assert_eq!(
            expanded_header_widths(600.0, [400.0, 300.0, 0.0, 55.0]),
            [400.0, 115.0, 0.0, 55.0]
        );

        let fields = [180.0, 205.0, 223.0, 40.0];
        let [sender, email, folders, date] = expanded_header_widths(540.0, fields);
        assert_eq!(folders, 223.0);
        assert!(sender > 0.0 && email > 0.0);
        assert_eq!(date, 40.0);
    }

    #[test]
    fn expanded_header_keeps_the_grouping_label_whole_in_its_reserved_room() {
        use gpui::{VisualTestContext, point, px, size};

        let (app, inbox) = pending_inbox();
        let mut app = VisualTestContext::from_window(*inbox, &app);
        app.draw(
            point(px(0.), px(0.)),
            size(px(600.), px(100.)),
            |window, _| {
                let style = window.text_style();
                let shape = |text: &str| {
                    super::shape_ui_line(window, &style, text, gpui::FontWeight::NORMAL, None)
                };
                let text = "joined by subject";
                let hint = " · space c s";
                let text_width = shape(text).unwrap().width;
                let short_width = f32::from(text_width).ceil();
                let full_width = f32::from(text_width + shape(hint).unwrap().width).ceil();
                for hint_alpha in [0., 0.5, 1.] {
                    let marker = super::GroupingMarker {
                        current: Some(text),
                        progress: 1.,
                        hint: Some(hint),
                        hint_alpha,
                        ..Default::default()
                    };
                    for (room, expected) in [
                        (full_width, full_width),
                        (full_width - 1., short_width),
                        (short_width, short_width),
                    ] {
                        let (_, width) = marker.render(room, shape, shape, px(20.)).unwrap();
                        assert_eq!(width, expected);
                    }
                    assert!(
                        marker
                            .render(short_width - 1., shape, shape, px(20.))
                            .is_none()
                    );
                }
                div()
            },
        );
    }

    #[test]
    fn expanded_header_keeps_the_full_address_when_a_fractional_badge_fits() {
        let fields = [32., 94., 0., 193.0099];
        let full_width = fields.iter().sum::<f32>() + super::expanded_header_gaps(fields);
        assert_eq!(expanded_header_widths(full_width, fields), fields);
    }

    #[test]
    fn folder_switch_review_snooze_releases_the_space_of_a_label_that_cannot_fit() {
        let [sender, _, snooze, _] = expanded_header_widths(310., [390., 0., 220., 32.]);
        assert_eq!(snooze, 0.);
        assert_eq!(sender, 258.);

        let fields = [26., 0., 173., 16.];
        assert_eq!(expanded_header_widths(280., fields), fields);
    }

    #[test]
    fn expanded_header_fields_fit_the_moving_card_during_reading_reflow() {
        let long = [900.0, 450.0, 250.0, 55.0];
        let long_address = [470.0, 450.0, 0.0, 55.0];
        let short = [80.0, 120.0, 60.0, 55.0];
        for (width, split) in [(760.0, 0.0), (1000.0, 387.0), (1920.0, 724.0)] {
            let columns_at = |reading, progress| {
                ReaderColumns::new(width, split, reading, progress, 2.0, 15.0, None)
            };
            let measure = |columns, fields| {
                let mut layers = Vec::new();
                expanded_header_flow(columns, fields, |width, _| {
                    layers.push(expanded_header_widths(width, fields));
                    div().into_any_element()
                });
                layers
            };
            let [split_layer, reading_layer] = [
                measure(columns_at(false, 0.0), long)[0],
                measure(columns_at(true, 1.0), long)[0],
            ];
            assert_eq!(split_layer != reading_layer, width == 1000.0);
            for reading in [false, true] {
                for step in 0..=100 {
                    let progress = if reading { step } else { 100 - step } as f32 / 100.0;
                    let columns = ReaderColumns::new(
                        width,
                        split,
                        reading,
                        progress,
                        2.0,
                        15.0,
                        Some(motion::ReadingReflow {
                            alpha: [1.0 - progress, progress],
                            measure: [progress; 2],
                            table_height: [progress; 2],
                            card: progress,
                        }),
                    );
                    for fields in [long, long_address] {
                        for widths in measure(columns, fields) {
                            assert_eq!(widths[3], fields[3]);
                            // A dropped address has no gap in the painted row.
                            let used =
                                widths.iter().sum::<f32>() + super::expanded_header_gaps(widths);
                            assert!(
                                used <= columns.card.width + 0.001,
                                "{widths:?} use {used} px in a {} px card (progress {progress})",
                                columns.card.width
                            );
                        }
                    }
                    assert_eq!(measure(columns, short), [short]);
                    let card_right = columns.card.inset + columns.card.width + 2.0 * MESSAGE_PAD_PX;
                    assert!(
                        (MESSAGE_PAD_PX + columns.card_right() - (card_right - MESSAGE_PAD_PX))
                            .abs()
                            < 0.001
                    );
                }
            }
        }
    }

    #[test]
    fn expanded_header_height_is_stable_when_the_search_preview_is_cached() {
        use gpui::{ParentElement, TextStyleRefinement, VisualTestContext, point, px, size};
        use std::{cell::Cell, rc::Rc};

        let (mut app, inbox) = pending_inbox();
        let (mut theme, message) = inbox
            .update(&mut app, |inbox, _, _| {
                (inbox.theme.clone(), inbox.session.messages[0].clone())
            })
            .unwrap();
        theme.ui_px = 15.;
        let mut app = VisualTestContext::from_window(*inbox, &app);
        let mut height = |text_style| {
            let measured = Rc::new(Cell::new(None));
            let output = measured.clone();
            app.draw(
                point(px(0.), px(0.)),
                size(px(600.), px(100.)),
                |window, _| {
                    let header = window.with_text_style(text_style, |window| {
                        super::expanded_message_header(
                            &theme,
                            (&message, false, super::Live(false)),
                            ReaderColumns::split(600., theme.ui_px),
                            None,
                            super::GroupingMarker::default(),
                            (None, theme.surface, message.recipients.is_some(), None),
                            window,
                        )
                    });
                    div()
                        .on_children_prepainted(move |bounds, _, _| {
                            output.set(Some(bounds[0].size.height));
                        })
                        .child(header)
                },
            );
            measured.get().unwrap()
        };
        let live = height(None);
        let cached = height(Some(TextStyleRefinement {
            font_size: Some(px(theme.ui_px).into()),
            ..Default::default()
        }));
        assert_eq!(live, cached);
    }

    #[test]
    fn visible_reading_measures_fit_the_card_and_pane_through_toggles_and_reversals() {
        let now = Instant::now();
        let duration = motion::READING_REFLOW;
        for (width, scale, ui_px) in [
            (490., 1., 15.),
            (760., 1., 15.),
            (880., 1., 15.),
            (882.29, 1.5, 15.),
            (1000., 1., 15.),
            (1136., 2., 15.),
            (1440., 1., 15.),
            (1920.3, 2., 15.),
            (2560., 1., 15.),
            (880., 1., 22.),
            (1000., 1., 20.),
            (1920.3, 2., 28.),
        ] {
            for ratio in [0.22, 0.4, 0.52] {
                let split = if width < crate::present::NARROW_WIDTH {
                    0.0
                } else {
                    super::list_width(width, ratio) + super::SPLITTER_PX
                };
                let limit = ReaderColumns::reading_slide_limit(width, split, scale, ui_px);
                let card_edges = [false, true].map(|reading| {
                    let progress = f32::from(reading);
                    let columns =
                        ReaderColumns::new(width, split, reading, progress, scale, ui_px, None);
                    let left = ReaderColumns::pane_left(split, progress, scale);
                    [left + columns.card.inset, left + columns.card_right()]
                });
                for reading in [false, true] {
                    let from = motion::ReadingReflow::resting(!reading);
                    let start = usize::from(!reading) as f32;
                    let frames = |from: motion::ReadingReflow, start, reading, now| {
                        let slide = from.slide(start, reading, split > 0.0, now);
                        let fade = motion::Transition::new(now, duration);
                        (0..=duration.as_millis() as u64).map(move |ms| {
                            let at = now + Duration::from_millis(ms);
                            (
                                at,
                                from.sample(reading, fade, at),
                                slide.progress(at, limit),
                            )
                        })
                    };
                    let check = |reading, frame: motion::ReadingReflow, progress: f32| {
                        if frame.alpha[1] > 0.0 {
                            assert!(progress >= limit - 0.000_001);
                        }
                        let columns = ReaderColumns::new(
                            width,
                            split,
                            reading,
                            progress,
                            scale,
                            ui_px,
                            Some(frame),
                        );
                        assert_eq!(frame.alpha.iter().filter(|&&alpha| alpha > 0.0).count(), 1);
                        assert!(
                            frame
                                .alpha
                                .into_iter()
                                .any(|alpha| alpha >= motion::ARRIVE_FROM)
                        );
                        for (layer, alpha) in frame.alpha.into_iter().enumerate() {
                            if alpha > 0.0 {
                                let layer = columns.at_measure(layer == 1);
                                assert!(
                                    layer.header.width <= columns.card.width + 0.001,
                                    "{width}px split {ratio} reading {reading} at {progress}"
                                );
                                assert!(
                                    layer.wide.width <= columns.pane_right + 0.001,
                                    "{width}px split {ratio} reading {reading} at {progress}"
                                );
                            }
                        }
                        // Both stacked-to-grid and grid-to-stacked heights,
                        // including reflowing from the reading layout.
                        for heights in [[440., 170.], [170., 440.]] {
                            let taller = usize::from(heights[1] > heights[0]);
                            let slot = motion::lerp(heights[0], heights[1], frame.measure[taller]);
                            for (height, alpha) in heights.into_iter().zip(frame.alpha) {
                                assert!(alpha == 0.0 || height <= slot);
                            }
                            let shorter = 1 - taller;
                            if frame.alpha[shorter] > 0.0 {
                                assert_eq!(frame.table_height[taller], shorter as f32);
                            }
                        }
                        let pane_left = ReaderColumns::pane_left(split, progress, scale);
                        let [left, right] = [
                            pane_left + columns.card.inset,
                            pane_left + columns.card_right(),
                        ];
                        if ratio == 0.4 && [760.0, 1000.0, 1440.0].contains(&width) {
                            for (index, edge) in [left, right].into_iter().enumerate() {
                                let expected = motion::lerp(
                                    card_edges[0][index],
                                    card_edges[1][index],
                                    frame.card,
                                );
                                // Only the pane clip can move an edge away
                                // from the curve, within one rounding step.
                                assert!((edge - expected).abs() <= 0.501 / scale);
                            }
                        }
                        [left, right]
                    };
                    let mut previous: Option<[f32; 2]> = None;
                    for (ms, (at, frame, progress)) in frames(from, start, reading, now).enumerate()
                    {
                        let edges = check(reading, frame, progress);
                        if let Some(old_edges) = previous
                            && split == 0.0
                        {
                            let target = card_edges[usize::from(reading)];
                            for ((edge, old), end) in edges.into_iter().zip(old_edges).zip(target) {
                                assert!((edge - end).abs() <= (old - end).abs() + 0.001);
                            }
                        }
                        previous = Some(edges);
                        if [30, 60, 61, 100].contains(&ms) {
                            for (_, frame, progress) in frames(frame, progress, !reading, at) {
                                check(!reading, frame, progress);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn reading_columns_share_the_header_origin_and_stay_inside_the_window() {
        for (width, split, scale) in [
            (560.0, 0.0, 2.0),
            (760.0, 0.0, 1.5),
            (761.0, 0.0, 1.0),
            (880.0, 310.0, 2.0),
            (1000.0, 387.0, 2.0),
            (1500.0, 337.0, 2.0),
            (1500.0, 487.0, 2.0),
            (1920.0, 724.0, 2.0),
            (1920.0, 429.4, 2.0),
            (2400.0, 520.0, 2.0),
        ] {
            for reading in [true, false] {
                let end_progress = if reading { 1.0 } else { 0.0 };
                let end =
                    ReaderColumns::new(width, split, reading, end_progress, scale, 15.0, None);
                let end_pane = ReaderColumns::pane_left(split, end_progress, scale);
                let mut previous: Option<[f32; 2]> = None;
                for step in 0..=100 {
                    let progress = if reading { step } else { 100 - step } as f32 / 100.0;
                    let columns =
                        ReaderColumns::new(width, split, reading, progress, scale, 15.0, None);
                    let pane_left = ReaderColumns::pane_left(split, progress, scale);
                    let dates = columns.date_column();
                    let [header, prose, card, wide] =
                        [columns.header, columns.prose, columns.card, columns.wide];
                    assert_eq!(header.inset, prose.inset);
                    assert_eq!(dates.inset, header.inset + MESSAGE_PAD_PX);
                    let card_right = card.inset + card.width + 2.0 * MESSAGE_PAD_PX;
                    assert!(
                        (dates.inset + dates.width - (card_right - MESSAGE_PAD_PX)).abs() < 0.001
                    );
                    assert!(
                        pane_left + card.inset + card.width <= message_content_width(width) + 0.01
                    );
                    for (column, destination) in
                        [(header, end.header), (prose, end.prose), (wide, end.wide)]
                    {
                        assert_eq!(column.width, destination.width);
                        if step == 100 {
                            assert!(
                                pane_left + column.inset + column.width
                                    <= message_content_width(width) + 0.51
                            );
                        }
                    }
                    let origins = [pane_left + header.inset, pane_left + wide.inset];
                    if let Some(previous) = previous {
                        for (index, end_inset) in
                            [end.header.inset, end.wide.inset].into_iter().enumerate()
                        {
                            let end = end_pane + end_inset;
                            assert!((origins[index] - end).abs() <= (previous[index] - end).abs());
                        }
                    }
                    previous = Some(origins);
                }
            }
            let reading = ReaderColumns::new(width, split, true, 1.0, scale, 15.0, None);
            assert_eq!(
                reading.prose.width,
                message_content_width(width).min(super::reading_measure(15.0))
            );
            assert_eq!(reading.card.width, reading.prose.width);
            assert!(reading.wide.width >= reading.prose.width);
            if split == 0.0 {
                assert_eq!(reading.card.inset, motion::snap(reading.card.inset, scale));
            }
        }
    }

    #[test]
    fn split_cards_and_headers_scale_with_the_ui_font() {
        for ui_px in [15.0, 18.0, 20.0] {
            let split = ReaderColumns::new(1500.0, 430.0, false, 0.0, 1.0, ui_px, None);
            assert_eq!(split.card.width, ui_px * 40.0);
            assert_eq!(split.header.width, split.card.width);
            assert_eq!(split.prose.width, split.card.width);
            assert!(split.wide.width > split.card.width);
        }
    }

    #[test]
    fn unread_bars_stay_in_the_window_while_the_list_slides_in() {
        // The list 24 px left of its place: its bars would sit at -22 px.
        let dx = unread_bar_dx(-motion::PANE_SLIDE_PX);
        assert_eq!(
            -motion::PANE_SLIDE_PX + LIST_BORDER_PX + dx,
            0.0,
            "at the edge"
        );
        // Once the list brings them into the window they ride with it.
        assert_eq!(unread_bar_dx(-2.0), 0.0);
        assert_eq!(unread_bar_dx(-1.0), 0.0);
        assert_eq!(unread_bar_dx(0.0), 0.0);
        // A pane sliding in from the right never moves them.
        assert_eq!(unread_bar_dx(motion::PANE_SLIDE_PX), 0.0);
        // Half way, they are still held at the edge.
        assert_eq!(-10.0 + LIST_BORDER_PX + unread_bar_dx(-10.0), 0.0);
    }

    #[test]
    fn settings_shortcuts_accept_named_punctuation_keys() {
        assert_eq!(
            key_from(&stroke("comma", "", false)),
            Some(KeyId::Char(','))
        );
        assert_eq!(
            key_from(&stroke("colon", "", false)),
            Some(KeyId::Char(':'))
        );
    }

    #[test]
    fn caps_lock_uses_the_physical_letter() {
        assert_eq!(key_from(&stroke("j", "J", false)), Some(KeyId::Char('j')));
        assert_eq!(key_from(&stroke("k", "K", false)), Some(KeyId::Char('k')));
        assert_eq!(key_from(&stroke("g", "G", false)), Some(KeyId::Char('g')));
        assert_eq!(key_from(&stroke("g", "G", true)), Some(KeyId::Char('G')));
        assert_eq!(
            key_from(&stroke("slash", "?", true)),
            Some(KeyId::Char('?'))
        );
        assert_eq!(key_from(&stroke("3", "#", true)), Some(KeyId::Char('#')));
        assert_eq!(key_from(&stroke("1", "!", true)), Some(KeyId::Char('!')));
    }

    fn controlled(key: &str) -> Keystroke {
        Keystroke {
            modifiers: Modifiers {
                control: true,
                ..Modifiers::default()
            },
            key: key.into(),
            key_char: None,
        }
    }

    #[test]
    fn alt_with_a_letter_key_is_a_chord_on_any_layout() {
        let alt = |key: &str, typed: Option<&str>| Keystroke {
            modifiers: Modifiers {
                alt: true,
                ..Modifiers::default()
            },
            key: key.into(),
            key_char: typed.map(str::to_string),
        };
        assert_eq!(key_from(&alt("h", None)), Some(KeyId::Alt('h')));
        assert_eq!(key_from(&alt("l", Some("l"))), Some(KeyId::Alt('l')));
        // On a non-Latin layout the letter key still makes the chord.
        assert_eq!(key_from(&alt("h", Some("р"))), Some(KeyId::Alt('h')));
        assert_eq!(key_from(&alt("down", None)), None);
    }

    #[test]
    fn ctrl_letter_is_only_a_single_character_name() {
        assert_eq!(ctrl_letter("d"), Some('d'));
        assert_eq!(ctrl_letter("U"), Some('u'));
        assert_eq!(ctrl_letter("down"), None);
        assert_eq!(ctrl_letter("up"), None);
        assert_eq!(ctrl_letter("delete"), None);
        assert_eq!(key_from(&controlled("d")), Some(KeyId::Ctrl('d')));
        assert_eq!(key_from(&controlled("u")), Some(KeyId::Ctrl('u')));
        assert_eq!(key_from(&controlled("down")), None);
        assert_eq!(key_from(&controlled("up")), None);
        assert_eq!(key_from(&controlled("delete")), None);
    }

    #[test]
    fn visible_message_follow_skips_overlays() {
        assert!(should_follow_visible(
            &Overlay::None,
            true,
            Pane::List,
            KeyId::Char('j')
        ));
        assert!(should_follow_visible(
            &Overlay::None,
            true,
            Pane::Conversation,
            KeyId::Char('q')
        ));
        assert!(should_follow_visible(
            &Overlay::None,
            true,
            Pane::Conversation,
            KeyId::Enter
        ));
        assert!(should_follow_visible(
            &Overlay::None,
            true,
            Pane::Conversation,
            KeyId::Char('o')
        ));
        assert!(!should_follow_visible(
            &Overlay::None,
            true,
            Pane::List,
            KeyId::Enter
        ));
        assert!(!should_follow_visible(
            &Overlay::None,
            true,
            Pane::List,
            KeyId::Char('o')
        ));
        for overlay in [&Overlay::Palette, &Overlay::Folders, &Overlay::Help] {
            assert!(!should_follow_visible(
                overlay,
                true,
                Pane::Conversation,
                KeyId::Char('j')
            ));
            assert!(!should_follow_visible(
                overlay,
                true,
                Pane::Conversation,
                KeyId::Enter
            ));
        }
        assert!(!should_follow_visible(
            &Overlay::None,
            false,
            Pane::Conversation,
            KeyId::Char('k')
        ));
        // r, R, and f answer the message on screen in the conversation, and
        // the latest one from the list.
        for key in ['r', 'R', 'f'] {
            assert!(should_follow_visible(
                &Overlay::None,
                true,
                Pane::Conversation,
                KeyId::Char(key)
            ));
            assert!(!should_follow_visible(
                &Overlay::None,
                true,
                Pane::List,
                KeyId::Char(key)
            ));
        }
    }

    #[test]
    fn unconfirmed_label_notice_names_the_label() {
        use crate::keymap::Keymap;
        use crate::model::{Session, SyncKind};
        use fell_core::{DropReason, DroppedWrite, OutboxKind};

        let session = Session::new("Caleb", "me@x", SyncKind::FixtureOffline, Keymap::default());
        let mut write = DroppedWrite {
            kind: OutboxKind::BridgeLabel,
            reason: DropReason::NotFound,
            source_folder: String::new(),
            target_folder: "Labels/Field notes".into(),
        };
        assert_eq!(
            write_back_notice(&session, std::slice::from_ref(&write), false),
            "Couldn’t confirm the server label change for “Field notes”"
        );
        write.reason = DropReason::Refused;
        assert_eq!(
            write_back_notice(&session, &[write], false),
            "Label changes failed to sync"
        );
    }

    #[test]
    fn moves_the_server_will_not_get_say_so_in_one_line() {
        use crate::keymap::Keymap;
        use crate::model::{Session, SyncKind};
        use fell_core::{DropReason, DroppedWrite, OutboxKind};

        let session = Session::new("Caleb", "me@x", SyncKind::FixtureOffline, Keymap::default());
        let notice = |reason, count| {
            let write = DroppedWrite {
                reason,
                kind: OutboxKind::Move,
                source_folder: "INBOX".into(),
                target_folder: "Archive".into(),
            };
            write_back_notice(&session, &vec![write; count], false)
        };
        assert_eq!(
            notice(DropReason::FolderReset, 1),
            "Inbox was reset on the server; 1 message moved only in Fell"
        );
        assert_eq!(
            notice(DropReason::Refused, 3),
            "The server refused to move 3 messages"
        );
        assert_eq!(
            notice(DropReason::NotFound, 1),
            "1 message not found in Inbox on the server"
        );
        assert_eq!(
            notice(DropReason::NoMove, 1),
            "This server can't move mail; archive stays in Fell"
        );
        assert_eq!(
            notice(DropReason::Abandoned, 1),
            "1 message left half moved in Inbox on the server"
        );
        assert_eq!(
            notice(DropReason::UnconfirmedMove, 1),
            "Couldn't confirm 1 move from Inbox to Archive, may still be in Inbox on the server"
        );
        assert_eq!(
            notice(DropReason::MoveRestored, 2),
            "Couldn't confirm 2 moves from Inbox to Archive, back in Inbox"
        );
        assert_eq!(
            notice(DropReason::MoveSourceGone, 1),
            "Couldn't confirm 1 move from Inbox to Archive, mail gone from Inbox"
        );
        let reverse = DroppedWrite {
            kind: OutboxKind::Move,
            source_folder: "Archive".into(),
            target_folder: "INBOX".into(),
            reason: DropReason::UnconfirmedReverse,
        };
        assert_eq!(
            write_back_notice(&session, &[reverse.clone(), reverse], false),
            "Server undo unconfirmed · 2 moves Archive to Inbox"
        );
        for reason in [
            DropReason::UnconfirmedMove,
            DropReason::MoveRestored,
            DropReason::MoveSourceGone,
        ] {
            let fitted =
                crate::present::fit_notice(&notice(reason, 2), 47.0, |s| s.chars().count() as f32);
            assert!(
                fitted.starts_with("Couldn't confirm 2 moves from Inbox to Archive"),
                "{fitted}"
            );
        }
        for reason in [
            DropReason::FolderReset,
            DropReason::Refused,
            DropReason::NotFound,
            DropReason::NoMove,
            DropReason::Abandoned,
        ] {
            let text = notice(reason, 2);
            assert!(!text.contains('\n') && text.chars().count() <= 64, "{text}");
        }
    }

    #[test]
    fn a_mixed_write_back_snapshot_keeps_new_failures_and_retries() {
        use crate::keymap::Keymap;
        use crate::model::{Session, SyncKind};
        use fell_core::{DropReason, DroppedWrite, OutboxKind, WriteBackStatus};
        use std::collections::HashSet;

        let newest = DroppedWrite {
            kind: OutboxKind::BridgeLabel,
            source_folder: String::new(),
            target_folder: "Labels/Field notes".into(),
            reason: DropReason::NotFound,
        };
        let mut status = WriteBackStatus {
            retrying: 2,
            // The newly recorded outcome can have a lower ID.
            notices: vec![(2, newest.clone()), (1, newest.clone())],
        };
        let mut dismissed = HashSet::from([2]);
        super::omit_dismissed_write_back_notices(&mut status, &mut dismissed);
        assert_eq!(status.notices, [(1, newest)]);
        assert_eq!(status.retrying, 2);
        assert_eq!(dismissed, HashSet::from([2]));
        let session = Session::new("Caleb", "me@x", SyncKind::FixtureOffline, Keymap::default());
        assert_eq!(
            super::persistent_write_back_notice(&session, &status)
                .unwrap()
                .text,
            "2 server changes retrying · Couldn’t confirm the server label change for “Field notes”"
        );

        super::omit_dismissed_write_back_notices(&mut status, &mut dismissed);
        assert!(dismissed.is_empty());
    }

    #[test]
    fn retained_trash_outcomes_use_the_trash_notice() {
        use crate::keymap::Keymap;
        use crate::model::{Session, SyncKind};
        use fell_core::{DropReason, DroppedWrite, OutboxKind, WriteBackStatus};

        let session = Session::new("Caleb", "me@x", SyncKind::FixtureOffline, Keymap::default());
        for (reason, expected) in [
            (
                DropReason::ServerCopyKept,
                "Deletion stayed in Fell. The server kept the copy",
            ),
            (
                DropReason::TrashCopyUnconfirmed,
                "Deletion stayed in Fell. The server may have kept a copy in Trash",
            ),
            (
                DropReason::TrashMarkNotCleared,
                "Fell couldn't clear its delete mark on the server",
            ),
            (
                DropReason::FolderReset,
                "Trash was reset on the server. Deletion stayed in Fell",
            ),
        ] {
            let status = WriteBackStatus {
                notices: vec![(
                    1,
                    DroppedWrite {
                        kind: OutboxKind::Expunge,
                        source_folder: "Trash".into(),
                        target_folder: String::new(),
                        reason,
                    },
                )],
                ..Default::default()
            };
            assert_eq!(
                super::persistent_write_back_notice(&session, &status)
                    .unwrap()
                    .text,
                expected
            );
        }
    }

    #[test]
    fn the_status_notice_covers_both_move_and_flag_failures() {
        use crate::keymap::Keymap;
        use crate::model::{Session, SyncKind};
        use fell_core::{DropReason, DroppedWrite, OutboxKind};

        let session = Session::new(
            "Reader",
            "me@example.test",
            SyncKind::FixtureOffline,
            Keymap::default(),
        );
        let move_failure = DroppedWrite {
            reason: DropReason::NoMove,
            kind: OutboxKind::Move,
            source_folder: "INBOX".into(),
            target_folder: "Archive".into(),
        };
        let flag_failure = DroppedWrite {
            reason: DropReason::FolderReset,
            kind: OutboxKind::Seen,
            source_folder: "INBOX".into(),
            target_folder: String::new(),
        };
        let mut dropped = [move_failure, flag_failure];
        assert_eq!(
            write_back_notice(&session, &dropped, false),
            "Server can't move mail. Read/star sync failed"
        );
        dropped.reverse();
        assert_eq!(
            write_back_notice(&session, &dropped, false),
            "Server can't move mail. Read/star sync failed"
        );
        assert_eq!(
            write_back_notice(&session, &[], true),
            "Read/star sync delayed. Retrying"
        );
        let expunge = DroppedWrite {
            reason: DropReason::NoUidPlus,
            kind: OutboxKind::Expunge,
            source_folder: "Trash".into(),
            target_folder: String::new(),
        };
        assert_eq!(
            write_back_notice(&session, &[expunge.clone(), expunge], false),
            "This server can't delete from Trash. Deletion stays in Fell"
        );
        let kept = DroppedWrite {
            reason: DropReason::ServerCopyKept,
            kind: OutboxKind::Expunge,
            source_folder: "Trash".into(),
            target_folder: String::new(),
        };
        assert_eq!(
            write_back_notice(&session, std::slice::from_ref(&kept), false),
            "Deletion stayed in Fell. The server kept the copy"
        );
        for (reason, notice) in [
            (
                DropReason::TrashCopyUnconfirmed,
                "Deletion stayed in Fell. The server may have kept a copy in Trash",
            ),
            (
                DropReason::TrashMarkNotCleared,
                "Fell couldn't clear its delete mark on the server",
            ),
        ] {
            let dropped = DroppedWrite {
                reason,
                ..kept.clone()
            };
            assert_eq!(write_back_notice(&session, &[dropped], false), notice);
        }
    }

    #[test]
    fn move_toast_shows_undo_and_counts_a_batch() {
        assert_eq!(super::moved_notice(1, "Archive"), "Moved to Archive · u");
        assert_eq!(super::moved_notice(4, "Archive"), "Moved 4 to Archive · u");
    }

    #[test]
    fn delete_trashes_exactly_the_marks_across_pages() {
        use super::{Removal, Session, SyncKind};
        use crate::keymap::Keymap;
        use crate::present::thread_rows;

        for mark_on_second_page in [false, true] {
            let store = fell_core::Store::open_in_memory().unwrap();
            let account = crate::fixtures::fixture_account();
            crate::fixtures::seed_if_empty(&store, &account).unwrap();
            let inbox = store.folder_threads(&account.id, "INBOX").unwrap();
            let [first, second, cursor, ..] = inbox.as_slice() else {
                panic!("three fixture rows");
            };
            let ids = |rows: &[fell_core::store::FolderThread]| thread_rows(rows, &account.email);
            let mut session = Session::new(
                "Demo",
                &account.email,
                SyncKind::FixtureOffline,
                Keymap::default(),
            );
            session.set_page(ids(&inbox[..1]), false, true, 0);
            session.on_key(KeyId::Char('x'), 10);
            session.set_page(ids(&inbox[1..3]), true, false, 0);
            if mark_on_second_page {
                session.on_key(KeyId::Char('x'), 10);
            }
            session.on_key(KeyId::Char('j'), 10);
            assert_eq!(
                session.cursor_id.as_deref(),
                Some(cursor.thread_id.as_str())
            );
            assert!(session.on_key(KeyId::Char('#'), 10).delete);
            let (ids, drafts) = session.split_removal_targets(session.action_targets());
            assert!(drafts.is_empty());
            let selected = if mark_on_second_page {
                vec![second.thread_id.0.clone(), first.thread_id.0.clone()]
            } else {
                vec![first.thread_id.0.clone()]
            };
            assert_eq!(ids, selected);
            let mut threads: Vec<_> = ids.into_iter().map(fell_core::ThreadId).collect();
            threads.push(fell_core::ThreadId("missing".into()));
            let count = Removal::Delete
                .in_folder(&store, &account.id, threads, "INBOX".into())
                .unwrap();
            assert_eq!(count, selected.len());

            let trash = store.folder_threads(&account.id, "Trash").unwrap();
            for row in [first, second, cursor] {
                let trashed = trash.iter().any(|item| item.thread_id == row.thread_id);
                assert_eq!(trashed, selected.contains(&row.thread_id.0));
            }
            assert!(
                store
                    .folder_key_of(&account.id, "INBOX", &cursor.thread_id)
                    .unwrap()
                    .is_some()
            );
        }
    }
}
