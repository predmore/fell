//! Run attachment operations off the window thread and show their results.

use std::process::Child;
use std::time::Duration;

use fell_core::compose::{MAX_ATTACHMENT_BYTES, MAX_ATTACHMENT_FILES, ResolvedFile};
use fell_core::parts::{CachedPart, PartEvent};
use fell_core::{AccountId, MessageId, MimePart, PartRole};
use futures::StreamExt;
use gpui::{AsyncApp, Context, WeakEntity};

use super::Inbox;
use crate::attachments::{self, Download, Fetcher, Opened, Request, Target};
use crate::keymap::{self, Action};
use crate::model::Toast;
use crate::present::display_safe;
use crate::store_actor::StoreClient;

#[derive(Clone, Copy)]
pub(super) enum FailedAction {
    Open,
    Save,
}

impl Inbox {
    pub(super) fn attachment_source(&self) -> AttachmentSource {
        AttachmentSource {
            store: self.store.clone(),
            fetcher: self.attachment_fetcher.clone(),
            account: self.account_id.clone(),
        }
    }

    pub(super) fn reveal_selected_attachment(&mut self) {
        self.reader_took_over(true);
        self.motion.conv_glide = None;
        self.reveal_attachment = true;
    }

    pub(super) fn start_attachment_action(
        &mut self,
        request: Request,
        confirmed: bool,
        cx: &mut Context<Self>,
    ) {
        if self.attachment_busy || self.forwarding_attachments {
            self.session
                .show_toast("An attachment action is already in progress", false);
            return;
        }
        self.attachment_busy = true;
        self.attachment_retry = None;
        self.session.attachment_error = None;
        let notice = match &request {
            Request::Open(target) => format!("Opening “{}”…", target.name()),
            Request::Save(targets) => match targets.as_slice() {
                [target] => format!("Saving “{}”…", target.name()),
                _ => format!("Saving {} attachments…", targets.len()),
            },
        };
        self.session.show_toast(notice, false);
        let progress = self.session.toast_generation();
        let source = self.attachment_source();
        cx.spawn(async move |this, cx| {
            let outcome = match request {
                Request::Open(target) => open(&source, &this, cx, target, confirmed).await,
                Request::Save(targets) => save(&source, &this, cx, targets).await,
            };
            let _ = this.update(cx, |inbox, cx| {
                inbox.finish_attachment_action(source.account, outcome, progress, cx);
            });
        })
        .detach();
    }

    fn finish_attachment_action(
        &mut self,
        account: AccountId,
        outcome: Outcome,
        progress: u64,
        cx: &mut Context<Self>,
    ) {
        self.attachment_busy = false;
        let same_account = self.account_id == account;
        let visible = self.attachment_outcome_visible(same_account, cx);
        self.session.clear_toast_if(progress);
        match outcome {
            Outcome::Launch(target, child) => {
                if visible {
                    self.attachment_succeeded(format!("Opened “{}”", target.name()), cx);
                }
                self.watch_attachment_opener(account, target, child, cx);
            }
            Outcome::Confirm(target) if visible && same_account => {
                self.session.ask_attachment_confirmation(target);
            }
            Outcome::Confirm(target) if visible => {
                self.session.show_toast(
                    format!("Executable “{}” · open again to confirm", target.name()),
                    false,
                );
                self.expire_action_notice(cx);
            }
            Outcome::Saved(line) if visible => self.attachment_succeeded(line, cx),
            Outcome::Failed {
                line,
                detail,
                retry,
            } if visible => self.attachment_failure_outcome(same_account, line, detail, retry, cx),
            _ => {}
        }
        cx.notify();
    }

    fn attachment_outcome_visible(&self, same_account: bool, cx: &mut Context<Self>) -> bool {
        if !self.session.all_inboxes {
            return same_account;
        }
        let entity = cx.entity();
        cx.try_global::<super::InboxWindow>()
            .copied()
            .is_some_and(|window| {
                window
                    .0
                    .update(cx, |_, window, cx| {
                        super::accounts::active_inbox(window, cx).as_ref() == Some(&entity)
                    })
                    .unwrap_or(false)
            })
    }

    fn attachment_succeeded(&mut self, line: String, cx: &mut Context<Self>) {
        self.session.show_toast(line, false);
        self.dismiss_notice_after(self.session.toast_generation(), Duration::from_secs(3), cx);
    }

    fn attachment_failed(
        &mut self,
        line: String,
        detail: String,
        retry: Request,
        cx: &mut Context<Self>,
    ) {
        let action = match &retry {
            Request::Open(_) => FailedAction::Open,
            Request::Save(_) => FailedAction::Save,
        };
        let targets = request_targets(&retry);
        let focused = self.session.focused_attachment().is_some_and(|focused| {
            targets
                .iter()
                .any(|target| same_attachment(target, focused))
        });
        self.failed_attachments
            .extend(targets.iter().map(|target| (part_key(target), action)));
        self.attachment_retry = Some(retry);
        self.session.attachment_error = Some(format!("{line}\n{}", display_safe(&detail)));
        if focused {
            self.session.clear_toast();
        } else {
            self.session
                .set_toast(self.attachment_retry_notice(line, true));
            self.expire_action_notice(cx);
        }
    }

    fn attachment_failure_outcome(
        &mut self,
        same_account: bool,
        line: String,
        detail: String,
        retry: Request,
        cx: &mut Context<Self>,
    ) {
        if same_account {
            self.attachment_failed(line, detail, retry, cx);
        } else {
            self.session.show_toast(line, true);
            self.expire_action_notice(cx);
        }
    }

    fn focused_attachment_failure(&self) -> Option<(&Target, FailedAction)> {
        let target = self.session.focused_attachment()?;
        let action = self.failed_attachments.get(&part_key(target))?;
        Some((target, *action))
    }

    pub(super) fn attachment_to_retry(&self) -> Option<Request> {
        match self.focused_attachment_failure() {
            Some((target, FailedAction::Open)) => Some(Request::Open(target.clone())),
            Some((target, FailedAction::Save)) => Some(Request::Save(vec![target.clone()])),
            None => self.attachment_retry.clone(),
        }
    }

    pub(super) fn focused_attachment_retry_notice(&self) -> Option<Toast> {
        if self.attachment_busy {
            return None;
        }
        let (target, action) = self.focused_attachment_failure()?;
        let action = match action {
            FailedAction::Open => "open",
            FailedAction::Save => "save",
        };
        // A batch reports the first failure's cause in Help.
        let details = self
            .attachment_retry
            .as_ref()
            .and_then(|request| request_targets(request).first())
            .is_some_and(|failed| same_attachment(failed, target));
        Some(
            self.attachment_retry_notice(format!("Couldn't {action} “{}”", target.name()), details),
        )
    }

    fn attachment_retry_notice(&self, line: String, details: bool) -> Toast {
        let key = keymap::binding_text(&self.session.keymap, Action::RetryAttachment);
        let mut toast = Toast::with_hint(line, key, " to retry");
        toast.alert = true;
        toast.details = details;
        toast
    }

    // Some xdg-open implementations wait for the viewer to exit. Reap the
    // child without holding the download lane or blocking the window.
    fn watch_attachment_opener(
        &self,
        account: AccountId,
        target: Target,
        mut child: Child,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { child.wait() })
                .await;
            let detail = match result {
                Ok(status) if status.success() => return,
                Ok(status) => format!("xdg-open exited with {status}"),
                Err(err) => format!("xdg-open: {err}"),
            };
            let _ = this.update(cx, |inbox, cx| {
                let same_account = inbox.account_id == account;
                if !inbox.attachment_outcome_visible(same_account, cx) {
                    return;
                }
                inbox.attachment_failure_outcome(
                    same_account,
                    "Couldn't open attachment".into(),
                    detail,
                    Request::Open(target),
                    cx,
                );
                cx.notify();
            });
        })
        .detach();
    }
}

fn request_targets(request: &Request) -> &[Target] {
    match request {
        Request::Open(target) => std::slice::from_ref(target),
        Request::Save(targets) => targets,
    }
}

fn same_attachment(left: &Target, right: &Target) -> bool {
    left.message == right.message && left.part.section == right.part.section
}

fn part_key(target: &Target) -> (String, String) {
    (target.message.clone(), target.part.section.clone())
}

enum Outcome {
    Launch(Target, Child),
    Confirm(Target),
    Saved(String),
    Failed {
        line: String,
        detail: String,
        retry: Request,
    },
}

async fn open(
    source: &AttachmentSource,
    this: &WeakEntity<Inbox>,
    cx: &mut AsyncApp,
    target: Target,
    confirmed: bool,
) -> Outcome {
    let opened = match source.fetch(this, cx, &target).await {
        Ok(cached) => {
            let part = target.part.clone();
            cx.background_executor()
                .spawn(async move {
                    attachments::open_cached(cached, &part, confirmed)
                        .map_err(|err| err.to_string())
                })
                .await
        }
        Err(err) => Err(err),
    };
    match opened {
        Ok(Opened::Confirm) => Outcome::Confirm(target),
        Ok(Opened::Launched(child)) => Outcome::Launch(target, child),
        Err(detail) => Outcome::Failed {
            line: "Couldn't open attachment".into(),
            detail,
            retry: Request::Open(target),
        },
    }
}

async fn save(
    source: &AttachmentSource,
    this: &WeakEntity<Inbox>,
    cx: &mut AsyncApp,
    targets: Vec<Target>,
) -> Outcome {
    let dir = match cx
        .background_executor()
        .spawn(async { attachments::downloads_dir() })
        .await
    {
        Ok(dir) => dir,
        Err(err) => {
            return Outcome::Failed {
                line: "Couldn't save to Downloads".into(),
                detail: err.to_string(),
                retry: Request::Save(targets),
            };
        }
    };
    let mut failed = Vec::new();
    let mut first_error = None;
    let mut saved = 0;
    let mut last_name = String::new();
    for target in targets {
        let result = match source.fetch(this, cx, &target).await {
            Ok(cached) => {
                let part = target.part.clone();
                let dir = dir.clone();
                cx.background_executor()
                    .spawn(async move {
                        attachments::save_to(cached, &part, &dir).map_err(|err| err.to_string())
                    })
                    .await
            }
            Err(err) => Err(err),
        };
        match result {
            Ok(path) => {
                saved += 1;
                last_name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
            }
            Err(err) => {
                first_error.get_or_insert_with(|| format!("{}: {err}", target.name()));
                failed.push(target);
            }
        }
    }
    if let Some(detail) = first_error {
        let line = if saved == 0 {
            "Couldn't save attachments".into()
        } else {
            format!("Saved {saved}, {} failed", failed.len())
        };
        return Outcome::Failed {
            line,
            detail,
            retry: Request::Save(failed),
        };
    }
    Outcome::Saved(if saved == 1 {
        format!("Saved “{last_name}” to Downloads")
    } else {
        format!("Saved {saved} attachments to Downloads")
    })
}

pub(super) struct AttachmentSource {
    store: StoreClient,
    fetcher: Fetcher,
    account: AccountId,
}

impl AttachmentSource {
    async fn fetch(
        &self,
        this: &WeakEntity<Inbox>,
        cx: &mut AsyncApp,
        target: &Target,
    ) -> Result<CachedPart, String> {
        let account = self.account.clone();
        let id = MessageId(target.message.clone());
        let expected = target.part.clone();
        let request = self
            .store
            .call(move |store| {
                Ok::<_, fell_core::Error>(
                    store
                        .part_request(&account, &id, &expected.section)?
                        .filter(|request| {
                            let mut actual = request.part.clone();
                            if expected.size == expected.estimated_decoded_size() {
                                actual.size = expected.size;
                            }
                            actual == expected
                        }),
                )
            })
            .await
            .map_err(|_| "The mailbox reader stopped".to_string())?
            .map_err(|err| err.to_string())?
            .filter(|request| request.part.role == PartRole::Attachment)
            .ok_or_else(|| "This attachment changed or is no longer in the mailbox".to_string())?;
        let fetcher = self.fetcher.clone();
        let (mut events, _cancel) = cx
            .background_executor()
            .spawn(async move { fetcher.queue(request) })
            .await?;
        let mut download: Option<Download> = None;
        while let Some(event) = events.next().await {
            match event {
                PartEvent::Downloading { total } => {
                    download = Some(Download { fetched: 0, total });
                }
                PartEvent::Progress { fetched, total } => {
                    if let Some(progress) = &mut download {
                        let old = progress.label();
                        progress.fetched = fetched;
                        progress.total = total;
                        if progress.label() == old {
                            continue;
                        }
                    }
                }
                PartEvent::Done(result) => {
                    Self::show_download(this, cx, target, None)?;
                    if result.is_ok() {
                        let _ = this.update(cx, |inbox, cx| {
                            inbox.failed_attachments.remove(&part_key(target));
                            cx.notify();
                        });
                    }
                    return result.map_err(|err| err.to_string());
                }
            }
            Self::show_download(this, cx, target, download)?;
        }
        if download.is_some() {
            Self::show_download(this, cx, target, None)?;
        }
        Err("The attachment download stopped".into())
    }

    fn show_download(
        this: &WeakEntity<Inbox>,
        cx: &mut AsyncApp,
        target: &Target,
        download: Option<Download>,
    ) -> Result<(), String> {
        this.update(cx, |inbox, cx| {
            inbox.attachment_download = download.map(|progress| {
                (
                    target.message.clone(),
                    target.part.section.clone(),
                    progress,
                )
            });
            cx.notify();
        })
        .map_err(|_| "The conversation closed".to_string())
    }

    pub(super) async fn forward_files(
        &self,
        this: &WeakEntity<Inbox>,
        cx: &mut AsyncApp,
        message: &str,
        parts: Vec<MimePart>,
    ) -> (Vec<ResolvedFile>, Vec<String>) {
        let mut files = Vec::new();
        let mut omitted = Vec::new();
        let mut remaining = MAX_ATTACHMENT_BYTES;
        for (index, part) in parts.into_iter().enumerate() {
            let target = Target {
                message: message.to_string(),
                part,
            };
            let name = target.name();
            if files.len() < MAX_ATTACHMENT_FILES
                && target.part.size <= remaining
                && let Ok(cached) = self.fetch(this, cx, &target).await
                && let Ok(bytes) = cx
                    .background_executor()
                    .spawn(async move { attachments::read_cached(cached) })
                    .await
            {
                remaining -= bytes.len() as u64;
                files.push(ResolvedFile {
                    // Keep separate paths even for duplicate display names.
                    path: format!("attachments/{index:04}/{name}"),
                    display_name: name,
                    bytes,
                    inline: false,
                });
            } else {
                omitted.push(name);
            }
        }
        (files, omitted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fell_core::{Disposition, TransferEncoding};

    #[test]
    fn merged_attachment_outcomes_survive_rebinding_without_a_retry() {
        use super::super::accounts::tests::{all_inboxes_fixture, settle_inbox_reads};
        use super::super::all_inboxes::owner_and_thread;
        use crate::model::ALL_INBOXES;

        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let mut app = gpui::TestAppContext::single();
        let (_, window, stores) = all_inboxes_fixture(&mut app, &["mail", "work"]);
        window
            .update(&mut app, |view, window, cx| {
                view.switch(ALL_INBOXES, window, cx)
            })
            .unwrap();
        settle_inbox_reads(&mut app, &stores);
        let bind = |inbox: &mut Inbox, id, cx: &mut Context<Inbox>| {
            let row = inbox
                .session
                .threads
                .iter()
                .find(|row| owner_and_thread(&row.id).unwrap().0.as_str() == id)
                .unwrap()
                .id
                .clone();
            assert!(inbox.session.select_if_present(&row));
            assert!(inbox.bind_all_reader(cx));
            assert_eq!(inbox.account_id.as_str(), id);
        };
        let target = Target {
            message: "<missing@example.test>".into(),
            part: MimePart {
                section: "2".into(),
                role: PartRole::Attachment,
                mime_type: "text/plain".into(),
                filename: Some("route.txt".into()),
                size: 8,
                encoded_size: 8,
                encoding: TransferEncoding::Identity,
                content_id: None,
                disposition: Disposition::Attachment,
                nested: false,
            },
        };
        for (late_opener, expected) in [
            (false, "Couldn't save attachments"),
            (true, "Couldn't open attachment"),
        ] {
            window
                .update(&mut app, |view, _, cx| {
                    view.active().update(cx, |inbox, cx| {
                        bind(inbox, "mail", cx);
                        if late_opener {
                            let child = std::process::Command::new("false").spawn().unwrap();
                            inbox.watch_attachment_opener(
                                inbox.account_id.clone(),
                                target.clone(),
                                child,
                                cx,
                            );
                        } else {
                            inbox.start_attachment_action(
                                Request::Save(vec![target.clone()]),
                                false,
                                cx,
                            );
                        }
                        bind(inbox, "work", cx);
                    });
                })
                .unwrap();
            settle_inbox_reads(&mut app, &stores);
            window
                .update(&mut app, |view, _, cx| {
                    let inbox = view.active().read(cx);
                    let notice = inbox.session.status_notice().unwrap();
                    assert_eq!(notice.text, expected);
                    assert!(notice.alert && notice.hint.is_none());
                    assert!(inbox.attachment_to_retry().is_none());
                    assert!(inbox.session.attachment_error.is_none());
                    assert!(!inbox.attachment_busy);
                })
                .unwrap();
        }
        let (merged, account, progress) = window
            .update(&mut app, |view, _, cx| {
                let merged = view.active();
                let (account, progress) = merged.update(cx, |inbox, cx| {
                    bind(inbox, "mail", cx);
                    inbox.session.show_toast("Opening route.txt…", false);
                    let progress = inbox.session.toast_generation();
                    let account = inbox.account_id.clone();
                    bind(inbox, "work", cx);
                    (account, progress)
                });
                (merged, account, progress)
            })
            .unwrap();
        merged.update(&mut app, |inbox, cx| {
            inbox.finish_attachment_action(account, Outcome::Confirm(target), progress, cx);

            let notice = inbox.session.status_notice().unwrap();
            assert_eq!(
                notice.text,
                "Executable “route.txt” · open again to confirm"
            );
            assert!(!notice.alert);
            let step = inbox.session.on_key(keymap::KeyId::Char('y'), 10);
            assert!(step.confirmed_attachment.is_none());
        });
    }

    #[test]
    fn focused_failure_notice_and_retry_agree_in_both_event_orders() {
        for focus_first in [false, true] {
            let (mut app, inbox) = super::super::tests::pending_inbox();
            inbox
                .update(&mut app, |inbox, _, cx| {
                    let index = inbox.session.message_cursor;
                    let message = &mut inbox.session.messages[index];
                    let first = Target {
                        message: message.id.clone(),
                        part: MimePart {
                            section: "2".into(),
                            role: PartRole::Attachment,
                            mime_type: "text/plain".into(),
                            filename: Some("route.txt".into()),
                            size: 8,
                            encoded_size: 8,
                            encoding: TransferEncoding::Identity,
                            content_id: None,
                            disposition: Disposition::Attachment,
                            nested: false,
                        },
                    };
                    let mut second = first.clone();
                    second.part.section = "3".into();
                    second.part.filename = Some("notes.txt".into());
                    message.expanded = true;
                    message.attachments = vec![first.part.clone(), second.part.clone()];
                    if focus_first {
                        inbox.session.focus_attachment(index, first.part.clone());
                    }
                    let retry = Request::Save(vec![first.clone(), second.clone()]);
                    inbox.attachment_failed(
                        "Saved 1, 2 failed".into(),
                        "fixture error".into(),
                        retry.clone(),
                        cx,
                    );
                    if !focus_first {
                        let notice = inbox.session.status_notice().unwrap();
                        assert_eq!(notice.text, "Saved 1, 2 failed");
                        assert!(notice.details);
                        assert_eq!(inbox.attachment_to_retry(), Some(retry));
                        inbox.session.focus_attachment(index, first.part.clone());
                    }
                    inbox.session.attachment_retry_notice = inbox.focused_attachment_retry_notice();
                    let notice = inbox.session.status_notice().unwrap();
                    assert_eq!(notice.text, "Couldn't save “route.txt”");
                    assert_eq!(
                        notice.hint.as_ref().unwrap(),
                        &("space a ⇧R".into(), " to retry")
                    );
                    assert!(notice.details);
                    assert_eq!(
                        inbox.attachment_to_retry(),
                        Some(Request::Save(vec![first]))
                    );
                    inbox.session.focus_attachment(index, second.part.clone());
                    let notice = inbox.focused_attachment_retry_notice().unwrap();
                    assert_eq!(notice.text, "Couldn't save “notes.txt”");
                    assert!(!notice.details);
                })
                .unwrap();

            app.run_until_parked();
            app.executor().advance_clock(Duration::from_secs(3));
            app.run_until_parked();
            inbox
                .update(&mut app, |inbox, _, _| {
                    inbox.session.leave_attachments();
                    inbox.session.attachment_retry_notice = inbox.focused_attachment_retry_notice();
                    assert!(inbox.session.status_notice().is_none());
                    // The fixture's fallback store can finish opening on either
                    // side of this assertion. Its startup error is independent.
                    inbox.session.startup_error = None;
                    assert_eq!(
                        inbox.session.detail_text().as_deref(),
                        Some("Saved 1, 2 failed\nfixture error")
                    );
                    inbox.session.show_toast("Synced", false);
                    assert!(inbox.session.status_notice().unwrap().hint.is_none());
                })
                .unwrap();
        }
    }
}
