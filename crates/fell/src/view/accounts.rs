//! Keep each mailbox and its view open so switching only changes the shown view.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fell_core::accounts::{Accounts, FileIdentity, Registry, RemovalOutcome};
use fell_core::compose::AccountDraftRemoval;
use futures::{FutureExt as _, StreamExt as _, channel::oneshot, future::Shared};
use gpui::{App, Context, Entity, IntoElement, Render, Window, div, prelude::*, rgb};

use super::all_inboxes::{AllInboxes, TITLE, UndoEntry, row_id};
use super::{Action, QueryFault, ReadIntent, present};
use super::{
    DRAFT_MAILBOX_UNAVAILABLE, ExternalCompose, FontOpt, Inbox, InboxWindow, Onboarding, mailbox,
};
use crate::inbox_motion::{Layer, OverlayFade};
use crate::model::settings::AccountRemovalKind;
use crate::model::{
    ALL_INBOXES, FolderIntent, Overlay, PickerChoice, SyncKind, TOGGLE_ALL_INBOXES,
};
use crate::motion::{self, Transition};

pub(super) fn held_changes_label(count: usize) -> String {
    if count == 1 {
        "1 change not synced".into()
    } else {
        format!("{count} changes not synced")
    }
}

pub(super) struct AccountWindow {
    active: Entity<Inbox>,
    all_inboxes: Option<Entity<Inbox>>,
    pending_all_inboxes: Option<bool>,
    active_id: Option<String>,
    views: HashMap<String, Entity<Inbox>>,
    stopping: HashSet<String>,
    reloading: HashMap<String, Entity<Inbox>>,
    preparing_removal: HashSet<String>,
    removing: HashMap<String, (RequestedRemoval, Option<AccountDraftRemoval>)>,
    catalog: Accounts,
    pub(super) replacement: Option<Replacement>,
    picker_clock: motion::Clock,
    picker_exit: Option<PickerExit>,
    account_exit: Option<(Entity<Inbox>, Transition)>,
    temporary_account: Option<(ReturnToAll, gpui::Subscription)>,
    active_changed: (oneshot::Sender<()>, Shared<oneshot::Receiver<()>>),
    _compose_listener: Option<gpui::Task<()>>,
}

pub(super) struct Replacement {
    pub old_id: String,
    pub old_email: String,
    pub path: Option<PathBuf>,
}

struct PickerExit {
    outgoing: Entity<Inbox>,
    layer: Layer,
    height: Option<f32>,
    fade: Transition,
    settings: Option<super::settings::FrozenAccounts>,
}

enum TemporaryView {
    Settings,
    Search,
    FolderPicker(FolderIntent),
}

struct ReturnToAll {
    entry: String,
    opened: TemporaryView,
    folder: String,
    label: Option<String>,
}

enum Activation {
    Switch { confirmed_with_enter: bool },
    Temporary(Option<super::all_inboxes::ListPosition>),
    ReturnToAll,
}

#[derive(Clone)]
pub(super) struct RequestedRemoval {
    pub kind: AccountRemovalKind,
    pub path: PathBuf,
    pub expected: Option<FileIdentity>,
    pub delete: bool,
    pub name: String,
}

fn catalog(registry: &Registry) -> Accounts {
    match mailbox::store_path() {
        Ok(base) => registry.load_with_removals(&base),
        Err(_) => registry.load(),
    }
}

impl AccountWindow {
    pub fn new(
        startup: mailbox::Startup,
        demo: bool,
        setup: Option<Entity<Onboarding>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let active_id = startup.config.as_ref().map(|config| config.id.clone());
        let initial = startup.config.clone();
        let active = cx.new(|cx| {
            let mut inbox = Inbox::with_startup(startup, demo, Some(window), cx);
            if let Some(setup) = setup {
                inbox.account_setup_handoff(setup);
            }
            inbox
        });
        let views = active_id
            .iter()
            .map(|id| (id.clone(), active.clone()))
            .collect();
        let mut view = Self {
            active,
            all_inboxes: None,
            pending_all_inboxes: None,
            active_id,
            views,
            stopping: HashSet::new(),
            reloading: HashMap::new(),
            preparing_removal: HashSet::new(),
            removing: HashMap::new(),
            catalog: Accounts::default(),
            replacement: None,
            picker_clock: motion::Clock::default(),
            picker_exit: None,
            account_exit: None,
            temporary_account: None,
            active_changed: Self::active_signal(),
            _compose_listener: Self::watch_compose(window, cx),
        };
        view.focus(window, cx);
        cx.set_global(InboxWindow(window.window_handle()));
        cx.on_focus_lost(window, |view, window, cx| view.focus(window, cx))
            .detach();
        let mut viewport = (window.viewport_size(), window.scale_factor());
        cx.observe_window_bounds(window, move |_, window, cx| {
            let previous = viewport;
            viewport = (window.viewport_size(), window.scale_factor());
            if viewport != previous {
                window.defer(cx, |window, cx| window.draw(cx).clear(cx));
            }
        })
        .detach();
        cx.observe_window_activation(window, |view, window, cx| {
            if window.is_window_active() {
                view.active.update(cx, |inbox, cx| {
                    inbox.refresh_settings_identities(cx);
                    cx.notify();
                });
            }
        })
        .detach();
        if let Ok(registry) = Registry::resolve() {
            let catalog = catalog(&registry);
            if let Some(config) = initial
                && !catalog.configs().any(|current| current == &config)
            {
                let reload = catalog.configs().any(|current| current.id == config.id);
                view.retire(&config.id, &registry, None, reload, window, cx);
            }
            view.reconcile(&registry, catalog, None, window, cx);
            view.watch(registry, window, cx);
        }
        view
    }

    pub fn active(&self) -> Entity<Inbox> {
        self.active.clone()
    }

    fn active_signal() -> (oneshot::Sender<()>, Shared<oneshot::Receiver<()>>) {
        let (send, receive) = oneshot::channel();
        (send, receive.shared())
    }

    fn signal_active_changed(&mut self) {
        let (send, _) = std::mem::replace(&mut self.active_changed, Self::active_signal());
        let _ = send.send(());
    }

    fn watch(&self, registry: Registry, window: &Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let read = registry.clone();
                let accounts = cx
                    .background_executor()
                    .spawn(async move { catalog(&read) })
                    .await;
                if this
                    .update_in(cx, |view, window, cx| {
                        view.reconcile(&registry, accounts, None, window, cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn watch_compose(window: &Window, cx: &mut Context<Self>) -> Option<gpui::Task<()>> {
        cx.try_global::<ExternalCompose>()?;
        let mut requests = cx.global_mut::<ExternalCompose>().0.take()?;
        let hub = cx.global::<crate::draft_host::AgentDrafts>().0.clone();
        Some(cx.spawn_in(window, async move |this, cx| {
            while let Some(request) = requests.next().await {
                let target = loop {
                    let Ok((target, ready, changed)) = this.update_in(cx, |view, _, cx| {
                        let inbox = view.active.read(cx);
                        (
                            view.active.downgrade(),
                            (!inbox.retired).then(|| inbox.compose_ready.clone()),
                            view.active_changed.1.clone(),
                        )
                    }) else {
                        return;
                    };
                    let Some(ready) = ready else {
                        let _ = changed.await;
                        continue;
                    };
                    if matches!(
                        futures::future::select(ready, changed).await,
                        futures::future::Either::Right(_)
                    ) {
                        continue;
                    }
                    let Ok(target) = this.update_in(cx, |view, _, cx| {
                        let inbox = view.active.read(cx);
                        if view.active.downgrade() != target || inbox.retired {
                            return None;
                        }
                        Some(inbox.draft_home.clone().map(|home| {
                            (
                                home,
                                inbox.account_id.clone(),
                                fell_core::compose::configured_from(
                                    &inbox.session.account_name,
                                    &inbox.session.account_email,
                                ),
                            )
                        }))
                    }) else {
                        return;
                    };
                    if let Some(target) = target {
                        break target;
                    }
                };
                let result = match target {
                    Ok((home, account, from)) => {
                        let hub = hub.clone();
                        let (fields, body) = request.input.into_fields_and_body(from);
                        let start = fell_core::compose::ReplyStart {
                            fields,
                            parts: Default::default(),
                        };
                        cx.background_executor()
                            .spawn(async move {
                                home.new_seeded(&hub, &account, start, body, request.files)
                            })
                            .await
                    }
                    Err(err) => Err(err),
                };
                match result {
                    Ok(id) => {
                        crate::draft_host::show_draft(&hub, &id);
                    }
                    Err(err) => {
                        let _ = this.update_in(cx, |view, _, cx| {
                            view.notice(format!("Couldn't start a draft. {err}"), true, cx);
                        });
                    }
                }
            }
        }))
    }

    fn reconcile(
        &mut self,
        registry: &Registry,
        mut accounts: Accounts,
        preferred: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        accounts.retain_temporarily_unavailable(&self.catalog);
        if self.replacement.as_ref().is_some_and(|replacement| {
            replacement
                .path
                .as_ref()
                .is_none_or(|path| !accounts.entries.iter().any(|entry| &entry.path == path))
        }) {
            return;
        }
        let replacement = self.replacement.take();
        let changed = self.catalog != accounts;
        if changed {
            let old_configs: Vec<_> = self.catalog.configs().cloned().collect();
            for old in old_configs {
                let Some(view) = self.views.get(&old.id) else {
                    continue;
                };
                let current = accounts.configs().find(|config| config.id == old.id);
                let file_identity = |catalog: &Accounts| {
                    catalog
                        .entries
                        .iter()
                        .find(|entry| {
                            entry
                                .config
                                .as_ref()
                                .is_ok_and(|config| config.id == old.id)
                        })
                        .and_then(|entry| entry.file_identity)
                };
                match current {
                    Some(current)
                        if old.same_except_identities(current)
                            && (old.identities != current.identities
                                || file_identity(&self.catalog) == file_identity(&accounts)) =>
                    {
                        if old.identities != current.identities {
                            view.update(cx, |inbox, cx| inbox.set_settings_identities(current, cx));
                        }
                    }
                    _ => self.retire(&old.id, registry, None, current.is_some(), window, cx),
                }
            }
        }

        let mut added = false;
        for config in accounts.configs() {
            if self.views.contains_key(&config.id) || self.stopping.contains(&config.id) {
                continue;
            }
            let path = mailbox::store_path().and_then(|base| {
                registry
                    .store_path(&base, &config.id)
                    .map_err(|err| err.to_string())
            });
            let startup = mailbox::startup_for(Some(config.clone()), false, None, path);
            let previous = self.reloading.remove(&config.id);
            let active = self.active_id.as_deref() == Some(&config.id);
            let entity = cx.new(|cx| {
                let mut inbox = Inbox::with_startup(startup, false, Some(window), cx);
                if let Some(previous) = previous.as_ref() {
                    inbox.adopt_account_view(previous.read(cx));
                }
                if !active {
                    inbox.window_active = false;
                    if let Some(queue) = &inbox.notifications {
                        queue.set_viewing(false);
                    }
                }
                inbox
            });
            if active && !self.all_inboxes_active() {
                self.active = entity.clone();
                // The reloaded view inherited the open overlay or search.
                if let Some((return_to, _)) = self.temporary_account.take() {
                    self.watch_temporary_account(return_to, window, cx);
                }
                self.signal_active_changed();
                self.focus(window, cx);
            }
            self.views.insert(config.id.clone(), entity);
            added = true;
        }
        self.reloading.retain(|id, _| {
            self.removing.contains_key(id) || accounts.configs().any(|config| config.id == *id)
        });

        let removed = self
            .active_id
            .as_deref()
            .filter(|id| !self.views.contains_key(*id))
            .filter(|id| !self.removing.contains_key(*id))
            .filter(|id| {
                !self.stopping.contains(*id) || !accounts.configs().any(|config| config.id == *id)
            })
            .map(|id| {
                let name = self
                    .active
                    .read(cx)
                    .all_inboxes
                    .as_ref()
                    .and_then(|all| all.members.get(id))
                    .unwrap_or(&self.active)
                    .read(cx)
                    .session
                    .account_name
                    .clone();
                (id.to_owned(), name)
            });
        let mut switched = false;
        if self.active_id.is_none() || removed.is_some() || replacement.is_some() {
            let usable = |config: &fell_core::AccountConfig| {
                self.views
                    .get(&config.id)
                    .is_some_and(|view| view.read(cx).session.sync != SyncKind::StoreError)
            };
            let next = if let Some(path) = replacement
                .as_ref()
                .and_then(|replacement| replacement.path.as_deref())
            {
                accounts
                    .entries
                    .iter()
                    .find(|entry| entry.path == path)
                    .and_then(|entry| entry.config.as_ref().ok())
                    .filter(|config| usable(config))
            } else if let Some(path) = preferred {
                super::settings::selected_account_path(&accounts, path, usable)
                    .and_then(|path| accounts.entries.iter().find(|entry| entry.path == path))
                    .and_then(|entry| entry.config.as_ref().ok())
            } else {
                accounts
                    .default_config()
                    .filter(|config| usable(config))
                    .or_else(|| accounts.configs().find(|config| usable(config)))
            };
            let keep_merged = removed.is_some()
                && replacement.is_none()
                && self.all_inboxes_active()
                && accounts.configs().count() >= 2;
            let next = next.or_else(|| {
                if keep_merged {
                    accounts
                        .configs()
                        .find(|config| self.views.contains_key(&config.id))
                } else {
                    None
                }
            });
            if let Some(next) = next {
                if keep_merged {
                    self.active_id = Some(next.id.clone());
                } else {
                    self.switch(&next.id, window, cx);
                }
                switched = true;
                if let Some(replacement) = &replacement {
                    self.notice(
                        format!(
                            "Switched to {} · {}’s mail stays on this device",
                            next.email, replacement.old_email
                        ),
                        false,
                        cx,
                    );
                }
            } else if (removed.is_some() || self.active_id.is_none())
                && self.active_id.take().is_some()
            {
                let startup =
                    mailbox::startup_for(None, false, None, Err("No account configured".into()));
                self.active = cx.new(|cx| Inbox::with_startup(startup, false, Some(window), cx));
                self.temporary_account = None;
                self.signal_active_changed();
                self.focus(window, cx);
                switched = true;
            }
        }
        if let Some((id, name)) = removed
            && replacement
                .as_ref()
                .is_none_or(|replacement| replacement.old_id != id)
            && accounts.interrupted.iter().all(|pending| pending.id != id)
            && !accounts.entries.iter().any(|entry| {
                entry
                    .path
                    .file_stem()
                    .is_some_and(|stem| stem == id.as_str())
            })
        {
            let message = if self.all_inboxes_active() {
                format!("Removed {name}")
            } else if self.active_id.is_some() {
                let next = &self.active.read(cx).session.account_name;
                format!("Removed {name} · showing {next}")
            } else {
                format!("Removed {name}")
            };
            self.notice(message, false, cx);
        }
        if let Some(pending) = accounts.interrupted.iter().find(|pending| {
            self.catalog
                .interrupted
                .iter()
                .all(|old| old.id != pending.id)
        }) {
            self.notice(
                format!(
                    "Deletion interrupted for {} · Settings → Accounts",
                    pending.name
                ),
                true,
                cx,
            );
        }

        self.catalog = accounts;
        if self.catalog.configs().count() < 2 {
            self.pending_all_inboxes = None;
        }
        if self.all_inboxes_active()
            && self.catalog.configs().count() < 2
            && let Some(id) = self.active_id.clone()
        {
            self.switch(&id, window, cx);
            switched = true;
        }
        if let Some(all) = &self.all_inboxes {
            let active = all == &self.active;
            let members = self.all_inboxes_members();
            all.update(cx, |inbox, cx| {
                let all = inbox.all_inboxes.as_mut().expect("merged inbox");
                if let Some(id) = &self.active_id {
                    all.previous.clone_from(id);
                }
                if all.members != members {
                    all.members = members;
                    inbox.read_gen += 1;
                    inbox.read_in_flight = false;
                    inbox.refresh_in_flight = false;
                    if active || self.pending_all_inboxes.is_some() {
                        inbox.request_threads(
                            ReadIntent {
                                refresh_open: true,
                                ..ReadIntent::default()
                            },
                            cx,
                        );
                    }
                }
            });
        }
        self.update_choices(changed || switched || added, cx);
        if changed || switched || added {
            cx.notify();
        }
    }

    fn request_removal(
        &mut self,
        id: &str,
        registry: &Registry,
        removal: RequestedRemoval,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if removal.kind == AccountRemovalKind::Disconnected
            && !self.catalog.disconnected.iter().any(|kept| kept.id == id)
        {
            self.notice(
                "The mailbox changed. Select the account again.".into(),
                true,
                cx,
            );
            return;
        }
        if self.removing.contains_key(id) || self.preparing_removal.contains(id) {
            return;
        }
        let hub = cx
            .try_global::<crate::draft_host::AgentDrafts>()
            .map(|drafts| drafts.0.clone());
        if let Some(hub) =
            hub.filter(|_| removal.delete && removal.kind != AccountRemovalKind::BrokenFile)
        {
            self.preparing_removal.insert(id.to_owned());
            self.update_choices(false, cx);
            let account = fell_core::AccountId(id.to_owned());
            let registry = registry.clone();
            cx.spawn_in(window, async move |this, cx| {
                let id = account.0.clone();
                let drafts = cx
                    .background_executor()
                    .spawn(async move { hub.release_account_drafts(&account) })
                    .await;
                let _ = this.update_in(cx, |view, window, cx| {
                    view.preparing_removal.remove(&id);
                    match drafts {
                        Ok(drafts) => view.retire(
                            &id,
                            &registry,
                            Some((removal, Some(drafts))),
                            false,
                            window,
                            cx,
                        ),
                        Err(error) => {
                            view.update_choices(false, cx);
                            view.notice(
                                format!("Couldn't remove {} · {error}", removal.name),
                                true,
                                cx,
                            );
                        }
                    }
                });
            })
            .detach();
        } else {
            self.retire(id, registry, Some((removal, None)), false, window, cx);
        }
    }

    fn retire(
        &mut self,
        id: &str,
        registry: &Registry,
        mut remove: Option<(RequestedRemoval, Option<AccountDraftRemoval>)>,
        reload: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if remove.as_ref().is_some_and(|(request, _)| {
            request.kind == AccountRemovalKind::Disconnected && self.views.contains_key(id)
        }) {
            self.update_choices(false, cx);
            self.notice(
                "The mailbox changed. Select the account again.".into(),
                true,
                cx,
            );
            return;
        }
        let broken = remove
            .as_ref()
            .is_some_and(|(request, _)| request.kind == AccountRemovalKind::BrokenFile);
        let keep_view = reload || remove.is_some();
        if !broken {
            if let Some(request) = remove.take() {
                self.removing.entry(id.to_owned()).or_insert(request);
                self.update_choices(false, cx);
            }
            if !self.stopping.insert(id.to_owned()) {
                return;
            }
        }
        let account = fell_core::AccountId(id.to_owned());
        let hub = cx
            .try_global::<crate::draft_host::AgentDrafts>()
            .map(|drafts| drafts.0.clone());
        let mut workers = Vec::new();
        let mut parts = None;
        if !broken && let Some(view) = self.views.remove(id) {
            cx.default_global::<crate::compose_ui::RecipientStore>()
                .0
                .remove(&account);
            cx.default_global::<crate::reply_check::ReplyChecks>()
                .0
                .remove(&account);
            if let Some(hub) = &hub {
                hub.remove_server_draft_wake(&account);
            }
            if self
                .picker_exit
                .as_ref()
                .is_some_and(|exit| exit.outgoing == view)
            {
                self.picker_exit = None;
            }
            view.update(cx, |inbox, _| {
                inbox.retired = true;
                if let Some(queue) = &inbox.notifications {
                    queue.set_viewing(false);
                }
                parts = Some(inbox.attachment_fetcher.clone());
                inbox.draft_home = Err(DRAFT_MAILBOX_UNAVAILABLE.into());
                inbox.reader_bodies.active = None;
                workers.extend(
                    inbox
                        .sync
                        .take()
                        .and_then(crate::sync_worker::SyncHandle::stop),
                );
                workers.extend(
                    inbox
                        .reader_fetcher
                        .take()
                        .map(crate::reader_body_worker::Handle::stop),
                );
                workers.extend(inbox.store.stop());
            });
            if self.active_id.as_deref() == Some(id) {
                self.signal_active_changed();
            }
            if keep_view {
                self.reloading.insert(id.to_owned(), view);
            }
        } else if !broken && let Some(hub) = &hub {
            hub.remove_server_draft_wake(&account);
        }
        let registry = registry.clone();
        let id = id.to_owned();
        cx.spawn_in(window, async move |this, cx| {
            let (request, drafts, removing_active) = if broken {
                (remove.expect("broken removal has a request").0, None, false)
            } else {
                let read = registry.clone();
                let catalog = cx
                    .background_executor()
                    .spawn(async move {
                        if let Some(parts) = parts {
                            parts.stop();
                        }
                        for worker in workers {
                            let _ = worker.join();
                        }
                        catalog(&read)
                    })
                    .await;
                let Ok(Some(pending)) = this.update_in(cx, |view, window, cx| {
                    if let Some((request, drafts)) = view.removing.get_mut(&id) {
                        return Some((
                            request.clone(),
                            drafts.take(),
                            view.active_id.as_deref() == Some(&id),
                        ));
                    }
                    view.stopping.remove(&id);
                    view.reconcile(&registry, catalog, None, window, cx);
                    None
                }) else {
                    return;
                };
                pending
            };
            let read = registry.clone();
            let retired = id.clone();
            let name = request.name.clone();
            let path = request.path.clone();
            let (result, catalog) = cx
                .background_executor()
                .spawn(async move {
                    let result = {
                        let run = || {
                            if request.kind == AccountRemovalKind::BrokenFile {
                                read.remove_broken_file(
                                    &request.path,
                                    request.expected.ok_or("The account file changed.")?,
                                )?;
                                return Ok(None);
                            }
                            let base = mailbox::store_path()?;
                            match request.kind {
                                AccountRemovalKind::Disconnected => {
                                    read.remove_disconnected(&base, &retired, &request.name)
                                }
                                AccountRemovalKind::Interrupted { .. } => read.recover_removal(
                                    &base,
                                    &retired,
                                    request.delete,
                                    request.expected,
                                ),
                                _ => read.remove_if_unchanged(
                                    &base,
                                    &retired,
                                    request.delete,
                                    request.expected,
                                ),
                            }
                            .map(Some)
                        };
                        run()
                    };
                    drop(drafts);
                    (result, catalog(&read))
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                use crate::model::settings::{Page, Section};
                let active = view.active.read(cx);
                let selection = (result.is_ok()
                    && active.session.overlay == Overlay::Settings
                    && active.session.settings_nav.page == Page::Section(Section::Accounts))
                .then(|| {
                    active
                        .settings_view
                        .account_selection(&active.session.settings_nav)
                })
                .flatten();
                let preferred = (matches!(
                    result,
                    Ok(Some(RemovalOutcome::Kept | RemovalOutcome::Deleted))
                ) && view.active_id.as_deref() == Some(id.as_str()))
                .then_some(path.as_path());
                if !broken {
                    view.stopping.remove(&id);
                    view.removing.remove(&id);
                    if result.is_ok() {
                        view.reloading.remove(&id);
                    }
                }
                view.reconcile(&registry, catalog, preferred, window, cx);
                let removed_active = preferred.is_some();
                if let Some((index, mut path)) = selection {
                    if removed_active
                        && let Some(id) = &view.active_id
                        && let Ok(active_path) = registry.path(id)
                    {
                        path = active_path;
                    }
                    view.active.update(cx, |inbox, cx| {
                        inbox.session.overlay = Overlay::Settings;
                        inbox.settings_view.restore_account_selection(
                            &mut inbox.session.settings_nav,
                            (index, path),
                        );
                        cx.notify();
                    });
                }
                let message = match result {
                    Ok(Some(outcome @ (RemovalOutcome::Kept | RemovalOutcome::Deleted))) => {
                        let removed = if removing_active && view.active_id.is_some() {
                            let next = &view.active.read(cx).session.account_name;
                            format!("Removed {name} · showing {next}")
                        } else {
                            format!("Removed {name}")
                        };
                        let action = if outcome == RemovalOutcome::Kept {
                            "kept"
                        } else {
                            "deleted"
                        };
                        format!("{removed} · local mail {action}")
                    }
                    Ok(Some(RemovalOutcome::Restored { connected: true })) => {
                        format!("Restored {name} · account and local mail")
                    }
                    Ok(Some(RemovalOutcome::Restored { connected: false })) => {
                        format!("Restored local mail for {name} · account disconnected")
                    }
                    Ok(Some(RemovalOutcome::Cleared)) => {
                        format!("Cleared interrupted deletion for {name}")
                    }
                    Ok(None) => format!("Deleted {name}"),
                    Err(err) => {
                        let hint = if err.contains("Close Fell and any fell-mcp sessions") {
                            "close other Fell or fell-mcp sessions, then retry"
                        } else {
                            err.as_str()
                        };
                        view.notice(format!("Couldn't remove {name} · {hint}"), true, cx);
                        return;
                    }
                };
                view.notice(message, false, cx);
            });
        })
        .detach();
    }

    fn notice(&self, message: String, error: bool, cx: &mut App) {
        self.active.update(cx, |inbox, cx| {
            inbox.session.show_toast(message, error);
            inbox.dismiss_notice_after(
                inbox.session.toast_generation(),
                Duration::from_secs(5),
                cx,
            );
            cx.notify();
        });
    }

    fn focus(&self, window: &mut Window, cx: &mut App) {
        let focus = self.active.read(cx).focus.clone();
        window.focus(&focus, cx);
    }

    fn update_choices(&self, catalog_changed: bool, cx: &mut App) {
        let statuses: HashMap<_, _> = self
            .views
            .iter()
            .map(|(id, view)| {
                let inbox = view.read(cx);
                let session = &inbox.session;
                let status = match &session.sync {
                    SyncKind::Failed(failure) => (failure.detail.clone(), true),
                    SyncKind::StoreError => (
                        session
                            .startup_error
                            .clone()
                            .unwrap_or_else(|| "Mailbox unavailable".into()),
                        true,
                    ),
                    _ if self.active_id.as_ref() == Some(id) => ("Active".into(), false),
                    _ => (
                        session.last_sync_at.map_or_else(
                            || "Waiting for first sync".into(),
                            |at| {
                                let time = crate::present::activity_time(super::now_unix(), at);
                                format!(
                                    "Last sync {}",
                                    time.strip_prefix("Today · ").unwrap_or(&time)
                                )
                            },
                        ),
                        false,
                    ),
                };
                (id.clone(), (status.0, status.1, inbox.held_changes))
            })
            .collect();
        let error = self
            .catalog
            .error
            .as_ref()
            .map(|error| error.detail.as_str())
            .or_else(|| {
                if self.catalog.configs().next().is_some() {
                    return None;
                }
                self.catalog.entries.iter().find_map(|entry| {
                    let err = entry.config.as_ref().err()?;
                    Some(err.detail.as_str())
                })
            });
        for view in self.views.values() {
            self.set_choices(view, &statuses, error, catalog_changed, cx);
        }
        if let Some(all) = &self.all_inboxes {
            self.set_choices(all, &statuses, error, catalog_changed, cx);
        }
        if !self.all_inboxes_active()
            && self
                .active_id
                .as_ref()
                .is_none_or(|id| !self.views.contains_key(id))
        {
            self.set_choices(&self.active, &statuses, error, catalog_changed, cx);
        }
    }

    fn set_choices(
        &self,
        view: &Entity<Inbox>,
        statuses: &HashMap<String, (String, bool, usize)>,
        error: Option<&str>,
        catalog_changed: bool,
        cx: &mut App,
    ) {
        view.update(cx, |inbox, cx| {
            if catalog_changed {
                inbox.session.account_choices = self
                    .catalog
                    .configs()
                    .map(|config| {
                        let account = config.account();
                        PickerChoice {
                            name: config.id.clone(),
                            title: account.display_name,
                            detail: Some(account.email),
                            date: None,
                            mark: (!self.all_inboxes_active()
                                && self.active_id.as_ref() == Some(&config.id))
                            .then_some("✓"),
                            divider: false,
                            unavailable: false,
                        }
                    })
                    .collect();
                if inbox.session.account_choices.len() > 1 {
                    inbox.session.account_choices.push(PickerChoice {
                        name: ALL_INBOXES.into(),
                        title: TITLE.into(),
                        detail: None,
                        date: None,
                        mark: self.all_inboxes_active().then_some("✓"),
                        divider: false,
                        unavailable: false,
                    });
                }
                inbox.session.account_config_error = error.map(str::to_owned);
            }
            if inbox.settings_view.set_accounts(
                &self.catalog,
                self.active_id.as_deref(),
                statuses,
                |id| self.preparing_removal.contains(id) || self.removing.contains_key(id),
            ) || catalog_changed
            {
                inbox.refresh_settings_availability();
                cx.notify();
            }
        });
    }

    fn all_inboxes_active(&self) -> bool {
        self.all_inboxes.as_ref() == Some(&self.active)
    }

    fn all_inboxes_members(&self) -> HashMap<String, Entity<Inbox>> {
        // Keep an account's place while its workers stop before a reopen.
        let mut members = self.views.clone();
        for config in self.catalog.configs() {
            if let Some(view) = self.reloading.get(&config.id)
                && !self.removing.contains_key(&config.id)
            {
                members
                    .entry(config.id.clone())
                    .or_insert_with(|| view.clone());
            }
        }
        members
    }

    fn all_inboxes_view(
        &mut self,
        previous: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<Inbox>> {
        if self.catalog.configs().count() < 2 {
            return None;
        }
        let members = self.all_inboxes_members();
        let selected = self.all_inboxes_entry_row(cx);
        let view = self.all_inboxes.get_or_insert_with(|| {
            let source = self.active.read(cx);
            let startup = mailbox::Startup {
                keymap: source.session.keymap.clone(),
                split: source.split,
                read_dwell_ms: source.session.read_dwell_ms,
                error: None,
                account_missing: false,
                config: None,
                path: Err(DRAFT_MAILBOX_UNAVAILABLE.into()),
            };
            let store = source.store.clone();
            let view = cx.new(|cx| {
                let mut inbox = Inbox::with_store(startup, false, None, Some(store), cx);
                inbox.session.all_inboxes = true;
                inbox.all_inboxes = Some(AllInboxes::new(previous.clone(), members.clone()));
                inbox
            });
            cx.observe_in(&view, window, |root, merged, window, cx| {
                root.finish_all_inboxes_entry(merged, window, cx);
            })
            .detach();
            view
        });
        view.update(cx, |inbox, cx| {
            let all = inbox.all_inboxes.as_mut().expect("merged inbox");
            all.previous = previous;
            all.members = members;
            let first_entry = !all.entered;
            all.reset_reader();
            inbox.bind_all_reader(cx);
            let first_page =
                inbox.session.loading || inbox.session.error_fault == Some(QueryFault::Folder);
            if first_page {
                inbox.session.loading = true;
                inbox.session.clear_query_fault(QueryFault::Folder);
                if first_entry {
                    inbox.session.cursor_id = selected;
                }
            }
            inbox.request_threads(
                ReadIntent {
                    switch: first_page,
                    refresh_open: true,
                    ..ReadIntent::default()
                },
                cx,
            );
        });
        Some(view.clone())
    }

    fn all_inboxes_entry_row(&self, cx: &App) -> Option<String> {
        let source = self.active.read(cx);
        let id = source.session.cursor_id.as_ref()?;
        Some(row_id(&source.account_id, &fell_core::ThreadId(id.clone())))
    }

    fn enter_all_inboxes(
        &mut self,
        confirmed_with_enter: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.all_inboxes_active() {
            return;
        }
        let Some(previous) = self.active_id.clone() else {
            return;
        };
        if let Some(next) = self.all_inboxes_view(previous, window, cx) {
            self.pending_all_inboxes = Some(confirmed_with_enter);
            self.finish_all_inboxes_entry(next, window, cx);
        }
    }

    fn watch_temporary_account(
        &mut self,
        return_to: ReturnToAll,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let subscription = cx.observe_in(&self.active, window, |view, account, window, cx| {
            let Some((return_to, _)) = &view.temporary_account else {
                return;
            };
            let session = &account.read(cx).session;
            let still_open = match return_to.opened {
                TemporaryView::Settings => session.overlay != Overlay::None,
                TemporaryView::Search => session.search.is_some(),
                TemporaryView::FolderPicker(intent) => {
                    session.overlay == Overlay::Folders && session.folder_intent == intent
                }
            };
            if still_open {
                return;
            }
            let same_scope =
                session.folder == return_to.folder && session.label_scope == return_to.label;
            let previous = view
                .views
                .contains_key(&return_to.entry)
                .then(|| return_to.entry.clone());
            view.temporary_account = None;
            // A committed folder or label is an explicit account navigation.
            if same_scope {
                view.resume_all_inboxes(previous, window, cx);
            }
        });
        self.temporary_account = Some((return_to, subscription));
    }

    fn resume_all_inboxes(
        &mut self,
        previous: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.catalog.configs().count() < 2 {
            return;
        }
        let Some(merged) = self.all_inboxes.clone() else {
            return;
        };
        let previous = previous.or_else(|| self.active_id.clone());
        let members = self.all_inboxes_members();
        merged.update(cx, |inbox, _| {
            let all = inbox.all_inboxes.as_mut().expect("merged inbox");
            if let Some(previous) = previous {
                all.previous = previous;
            }
            all.members = members;
        });
        // Return input to the already drawn view while any new mail is read.
        self.activate(
            ALL_INBOXES,
            merged.clone(),
            Activation::ReturnToAll,
            window,
            cx,
        );
        merged.update(cx, |inbox, cx| {
            inbox.bind_all_reader(cx);
            inbox.request_threads(
                ReadIntent {
                    refresh_open: true,
                    ..ReadIntent::default()
                },
                cx,
            );
        });
    }

    fn finish_all_inboxes_entry(
        &mut self,
        merged: Entity<Inbox>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(confirmed_with_enter) = self.pending_all_inboxes else {
            return;
        };
        let inbox = merged.read(cx);
        if inbox.session.loading || inbox.read_in_flight || inbox.read_wanted.is_some() {
            return;
        }
        if inbox.session.error_fault == Some(QueryFault::Folder) {
            let error = format!(
                "Couldn't read All inboxes · {}",
                inbox.session.error.as_deref().unwrap_or_default()
            );
            self.pending_all_inboxes = None;
            self.notice(error, true, cx);
            return;
        }
        if inbox.all_inboxes.as_ref().is_some_and(|all| !all.entered) {
            let selected = self
                .all_inboxes_entry_row(cx)
                .filter(|id| inbox.session.threads.iter().any(|row| row.id == *id))
                .or_else(|| inbox.session.threads.first().map(|row| row.id.clone()));
            if let Some(id) = selected.filter(|id| inbox.session.cursor_id.as_ref() != Some(id)) {
                merged.update(cx, |inbox, cx| {
                    inbox.session.select_if_present(&id);
                    inbox.scroll_list_to_cursor();
                    inbox.request_messages(true, cx);
                    cx.notify();
                });
                return;
            }
        }
        let width = f32::from(window.viewport_size().width);
        if present::visible_panes(
            width,
            inbox.session.pane,
            inbox.session.full_width,
            inbox.session.agent_pair,
        )
        .1 && inbox.open_thread != inbox.session.cursor_id
            && inbox.session.error_fault != Some(QueryFault::Message)
        {
            return;
        }
        self.pending_all_inboxes = None;
        merged.update(cx, |inbox, cx| {
            let all = inbox.all_inboxes.as_mut().expect("merged inbox");
            all.entered = true;
            all.remember_positions(cx);
        });
        self.activate(
            ALL_INBOXES,
            merged,
            Activation::Switch {
                confirmed_with_enter,
            },
            window,
            cx,
        );
    }

    pub fn switch(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.switch_with_input(id, false, window, cx);
    }

    fn switch_with_input(
        &mut self,
        id: &str,
        confirmed_with_enter: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending_all_inboxes.take().is_some() && id == TOGGLE_ALL_INBOXES {
            return;
        }
        let previous = (id == TOGGLE_ALL_INBOXES && self.all_inboxes_active())
            .then(|| self.active_id.clone())
            .flatten();
        let id = previous.as_deref().unwrap_or(if id == TOGGLE_ALL_INBOXES {
            ALL_INBOXES
        } else {
            id
        });
        if id == ALL_INBOXES {
            self.enter_all_inboxes(confirmed_with_enter, window, cx);
            return;
        }
        let next = self.views.get(id).cloned();
        if let Some(next) = next.filter(|next| *next != self.active) {
            self.activate(
                id,
                next,
                Activation::Switch {
                    confirmed_with_enter,
                },
                window,
                cx,
            );
        }
    }

    fn activate(
        &mut self,
        id: &str,
        next: Entity<Inbox>,
        activation: Activation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.temporary_account = None;
        let restore = self
            .active
            .read(cx)
            .all_inboxes
            .as_ref()
            .and_then(|all| all.positions.get(id).cloned());
        let frames = self.active.read(cx).frames.clone();
        let account_text = &self.active.read(cx).session;
        let header_leaving = (!account_text.all_inboxes && id != ALL_INBOXES).then(|| {
            (
                account_text.account_name.clone(),
                account_text.account_email.clone(),
            )
        });
        let outgoing = self.active.clone();
        let outgoing_motion = outgoing.read(cx).motion.motion;
        let crossfade = id == ALL_INBOXES && outgoing_motion.enabled();
        let outgoing_reader = crossfade
            .then(|| {
                let inbox = outgoing.read(cx);
                inbox
                    .open_thread
                    .as_ref()
                    .map(|id| row_id(&inbox.account_id, &fell_core::ThreadId(id.clone())))
            })
            .flatten();
        let (restore, confirmed_with_enter, returning_to_all) = match activation {
            Activation::Switch {
                confirmed_with_enter,
            } => (restore, confirmed_with_enter, false),
            Activation::Temporary(position) => (position.or(restore), false, false),
            Activation::ReturnToAll => (restore, false, true),
        };
        let picker = outgoing.update(cx, |inbox, _| {
            let now = inbox.motion.clock.now();
            let layer = inbox
                .motion
                .settle_account_switch(&inbox.session, now, returning_to_all);
            let settings = layer
                .as_ref()
                .is_some_and(|(layer, _)| layer.is_settings())
                .then(|| inbox.settings_view.freeze_accounts());
            inbox.session.cancel_read_delay();
            if inbox.session.overlay != Overlay::None {
                inbox.session.dismiss_overlay();
            }
            inbox.window_active = false;
            inbox.dragging = false;
            if crossfade {
                inbox.frames = None;
            }
            if let Some(queue) = &inbox.notifications {
                queue.set_viewing(false);
            }
            layer.map(|(layer, height)| (layer, height, settings))
        });
        self.active = next;
        self.active_id = Some(
            self.active
                .read(cx)
                .all_inboxes
                .as_ref()
                .map_or_else(|| id.to_owned(), |all| all.previous.clone()),
        );
        self.signal_active_changed();
        self.active.update(cx, |inbox, cx| {
            inbox.frames = frames;
            if let Some(position) = restore {
                inbox.restore_account_position(position, cx);
            }
            inbox.notification_window_activation(window, cx);
            let now = Instant::now();
            inbox.switch_enter_guard =
                confirmed_with_enter.then(|| super::AccountSwitchEnterGuard::new(now));
            inbox.account_header_leaving = header_leaving;
            if inbox.session.all_inboxes {
                inbox.motion.list = None;
            }
            if crossfade {
                // The window blends the full views on a single clock.
                inbox.settle_motion();
                inbox.motion.end_key();
                inbox.account_arrival = None;
                inbox.account_reader_arrival = (outgoing_reader != inbox.open_thread)
                    .then(|| {
                        inbox
                            .motion
                            .motion
                            .start(motion::FADE, inbox.motion.clock.now())
                            .map(super::AccountReaderArrival::Fading)
                    })
                    .flatten();
            } else {
                inbox.start_account_arrival(now);
            }
            cx.notify();
        });
        self.focus(window, cx);
        self.update_choices(true, cx);
        self.picker_clock.idle();
        let fade = outgoing_motion.start(motion::FADE, self.picker_clock.now());
        self.account_exit = fade
            .filter(|_| crossfade)
            .map(|fade| (outgoing.clone(), fade));
        self.picker_exit = picker
            .zip(fade)
            .map(|((layer, height, settings), fade)| PickerExit {
                outgoing,
                layer,
                height,
                fade,
                settings,
            });
        cx.notify();
    }

    pub(super) fn begin_notification_edit(
        &self,
        account: &fell_core::AccountId,
        owner: &Entity<Inbox>,
        cx: &mut App,
    ) -> Option<u64> {
        (self.all_inboxes_active() && self.views.get(account.as_str()) == Some(owner)).then(|| {
            self.active.update(cx, |inbox, _| {
                inbox.picker_move_undo = None;
                inbox
                    .all_inboxes
                    .as_mut()
                    .expect("merged inbox")
                    .begin_edit()
            })
        })
    }

    pub(super) fn forget_notification_undo(
        &self,
        owner: &gpui::WeakEntity<Inbox>,
        action: i64,
        cx: &mut App,
    ) {
        if let Some(merged) = &self.all_inboxes {
            merged.update(cx, |inbox, _| {
                inbox
                    .all_inboxes
                    .as_mut()
                    .expect("merged inbox")
                    .forget_edit(owner, action);
            });
        }
    }

    pub(super) fn finish_notification_edit(
        &self,
        account: fell_core::AccountId,
        owner: &Entity<Inbox>,
        pending: Option<u64>,
        committed: Option<(i64, &str)>,
        cx: &mut App,
    ) {
        let commit = committed.filter(|_| {
            self.all_inboxes_active() && self.views.get(account.as_str()) == Some(owner)
        });
        if let Some(merged) = &self.all_inboxes
            && (pending.is_some() || commit.is_some())
        {
            merged.update(cx, |inbox, cx| {
                let all = inbox.all_inboxes.as_mut().expect("merged inbox");
                let serial = pending.unwrap_or_else(|| {
                    inbox.picker_move_undo = None;
                    all.begin_edit()
                });
                let entries = commit.map_or_else(Vec::new, |(action, title)| {
                    let undo = crate::keymap::binding_text(&inbox.session.keymap, Action::Undo);
                    inbox
                        .session
                        .set_toast(crate::model::Toast::with_hint(title, undo, ""));
                    inbox.expire_action_notice(cx);
                    vec![UndoEntry {
                        account,
                        action,
                        owner: owner.downgrade(),
                    }]
                });
                inbox.finish_all_edit(serial, entries, cx);
                cx.notify();
            });
        }
    }

    fn picker_opacity(&mut self, real: Instant) -> Option<OverlayFade> {
        let now = self.picker_clock.frame(real);
        self.picker_exit = self
            .picker_exit
            .take()
            .filter(|exit| exit.fade.running(now));
        self.picker_exit
            .as_ref()
            .map(|exit| exit.layer.exit_opacity(&exit.fade, now))
    }
}

impl Render for AccountWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let real = Instant::now();
        let picker_opacity = self.picker_opacity(real);
        let now = self.picker_clock.at(real);
        self.account_exit = self
            .account_exit
            .take()
            .filter(|(_, fade)| fade.running(now));
        if self.account_exit.is_some() || self.picker_exit.is_some() {
            let entity = cx.entity().downgrade();
            window.on_next_frame(move |_, cx| {
                let _ = entity.update(cx, |_, cx| cx.notify());
            });
        }
        let theme = &self.active.read(cx).theme;
        let (background, foreground, ui_px, ui_family) = (
            theme.background,
            theme.foreground,
            theme.ui_px,
            theme.ui_family.clone(),
        );
        let picker = self.picker_exit.as_mut().zip(picker_opacity).map(
            |(
                PickerExit {
                    outgoing,
                    layer,
                    height,
                    settings,
                    ..
                },
                opacity,
            )| {
                outgoing.update(cx, |inbox, cx| {
                    layer.swap(&mut inbox.session);
                    let height = height.map(|height| motion::snap(height, window.scale_factor()));
                    let settings = settings.as_ref().map(|settings| {
                        super::settings::card(
                            &inbox.theme,
                            &inbox.session,
                            &inbox.settings_view,
                            super::settings::CardMode::AccountSwitch(settings),
                            (
                                height.unwrap_or_else(|| {
                                    super::settings::card_height(
                                        &inbox.session.settings_nav,
                                        f32::from(window.viewport_size().height)
                                            - super::CARD_TOP_PX
                                            - 16.,
                                        f32::from(window.viewport_size().width) < 500.,
                                        inbox.theme.ui_px,
                                    )
                                }),
                                window,
                            ),
                            inbox.motion.clock.now(),
                            cx,
                        )
                    });
                    let picker = super::overlay(
                        &inbox.theme,
                        &inbox.session,
                        (opacity.surface, 0.0),
                        height,
                        false,
                        (0.0, super::CARD_TOP_PX),
                        &inbox.palette_scroll,
                        &inbox.folder_scroll,
                        super::PickerCard {
                            choices: &layer.picker_choices,
                            prompt: &layer.folder_prompt,
                            target: layer.folder_target.as_deref(),
                            mark_opacity: layer.label_marks,
                            merge_feedback: 0.0,
                            content_opacity: opacity.content,
                        },
                        None,
                        settings,
                        window,
                        cx,
                    );
                    layer.swap(&mut inbox.session);
                    picker
                })
            },
        );
        div()
            .relative()
            .size_full()
            .bg(rgb(background))
            .text_color(rgb(foreground))
            .text_size(gpui::px(ui_px))
            .font_family_opt(ui_family)
            .capture_key_down(cx.listener(|root, _: &gpui::KeyDownEvent, _, cx| {
                if root.account_exit.take().is_some() {
                    cx.notify();
                }
            }))
            .children(self.account_exit.as_ref().map(|(outgoing, _)| {
                let cached =
                    gpui::AnyView::from(outgoing.clone()).cached(div().size_full().style().clone());
                div().absolute().inset_0().child(cached)
            }))
            .child(
                div()
                    .relative()
                    .size_full()
                    .when(self.account_exit.is_some(), |active| active.occlude())
                    .child(self.active.clone()),
            )
            .children(picker)
    }
}

pub(super) fn switch(id: &str, confirmed_with_enter: bool, window: &mut Window, cx: &mut App) {
    if let Some(root) = window.root::<AccountWindow>().flatten() {
        root.update(cx, |view, cx| {
            view.switch_with_input(id, confirmed_with_enter, window, cx)
        });
    }
}

pub(super) fn refresh_all(
    account: &fell_core::AccountId,
    source: &Entity<Inbox>,
    window: &Window,
    cx: &mut App,
) {
    if let Some(root) = window.root::<AccountWindow>().flatten() {
        let root = root.read(cx);
        if (root.all_inboxes_active() || root.pending_all_inboxes.is_some())
            && root.views.get(account.as_str()) == Some(source)
            && let Some(merged) = root.all_inboxes.clone()
        {
            merged.update(cx, |inbox, cx| {
                inbox.bind_all_reader(cx);
                inbox.request_threads(
                    ReadIntent {
                        refresh_open: true,
                        ..ReadIntent::default()
                    },
                    cx,
                );
            });
        }
    }
}

pub(super) fn perform_in_account(action: Action, window: &mut Window, cx: &mut App) {
    if let Some(root) = window.root::<AccountWindow>().flatten() {
        root.update(cx, |view, cx| {
            let current = view.active.read(cx);
            let Some(all) = &current.all_inboxes else {
                return;
            };
            let id = all
                .account_for(current.session.cursor_id.as_deref())
                .to_owned();
            let Some(account) = view.views.get(&id).cloned() else {
                return;
            };
            let position = current
                .session
                .cursor_id
                .as_deref()
                .and_then(super::all_inboxes::owner_and_thread)
                .map(|(_, thread)| thread)
                .filter(|thread| {
                    account
                        .read(cx)
                        .session
                        .threads
                        .iter()
                        .any(|row| row.id == thread.as_str())
                })
                .map(|thread| super::all_inboxes::ListPosition::new(thread.0));
            let entry = all.previous.clone();
            view.activate(&id, account, Activation::Temporary(position), window, cx);
            view.active.update(cx, |inbox, cx| {
                let before = inbox.before_step();
                let rows = inbox.page_rows();
                let step = inbox.session.perform(action, rows);
                inbox.apply_step(step, before, cx);
            });
            let session = &view.active.read(cx).session;
            let opened = match action {
                Action::Settings | Action::Setting(_) if session.overlay == Overlay::Settings => {
                    TemporaryView::Settings
                }
                Action::FolderPicker | Action::LabelList if session.overlay == Overlay::Folders => {
                    TemporaryView::FolderPicker(session.folder_intent)
                }
                Action::Search if session.search.is_some() => TemporaryView::Search,
                _ => return,
            };
            view.watch_temporary_account(
                ReturnToAll {
                    entry,
                    opened,
                    folder: session.folder.clone(),
                    label: session.label_scope.clone(),
                },
                window,
                cx,
            );
        });
    }
}

pub(super) fn remove(id: &str, removal: RequestedRemoval, window: &mut Window, cx: &mut App) {
    if let Some(root) = window.root::<AccountWindow>().flatten()
        && let Ok(registry) = Registry::resolve()
    {
        root.update(cx, |view, cx| {
            view.request_removal(id, &registry, removal, window, cx);
        });
    }
}

pub(super) fn active_inbox(window: &Window, cx: &App) -> Option<Entity<Inbox>> {
    window
        .root::<AccountWindow>()
        .flatten()
        .map(|root| root.read(cx).active())
        .or_else(|| window.root::<Inbox>().flatten())
}

pub(super) fn all_inboxes_blend(window: &Window, inbox: &Entity<Inbox>, cx: &App) -> Option<f32> {
    let root = window.root::<AccountWindow>().flatten()?;
    let view = root.read(cx);
    let (_, fade) = view
        .account_exit
        .as_ref()
        .filter(|_| view.active == *inbox)?;
    Some(1.0 - fade.remaining(view.picker_clock.at(Instant::now())))
}

pub(super) fn change_held_writes(id: &str, resend: bool, window: &Window, cx: &App) {
    if let Some(root) = window.root::<AccountWindow>().flatten()
        && let Some(view) = root.read(cx).views.get(id)
        && let Some(sync) = &view.read(cx).sync
    {
        sync.held_changes(resend);
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::keymap::KeyId;
    use gpui::TestAppContext;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    fn write_account(registry: &Registry, id: &str, suffix: &str) {
        let path = registry.path(id).unwrap();
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        writeln!(
            file,
            "email = '{id}@example.test'\npassword = 'fixture'\nport = 1\nnotifications = 'off'\n{suffix}"
        )
        .unwrap();
    }

    pub(in crate::view) fn all_inboxes_fixture(
        app: &mut TestAppContext,
        ids: &[&str],
    ) -> (
        Registry,
        gpui::WindowHandle<AccountWindow>,
        HashMap<String, super::super::StoreClient>,
    ) {
        let registry = Registry::resolve().unwrap();
        std::fs::create_dir_all(registry.directory()).unwrap();
        for id in ids {
            write_account(&registry, id, &format!("name = '{id}'"));
        }
        let window = app.add_window(|window, cx| {
            AccountWindow::new(mailbox::startup(), false, None, window, cx)
        });
        let stores: HashMap<_, _> = window
            .update(app, |view, _, cx| {
                view.views
                    .iter()
                    .map(|(id, view)| (id.clone(), view.read(cx).store.clone()))
                    .collect()
            })
            .unwrap();
        for config in registry.load().configs() {
            let account = config.account();
            futures::executor::block_on(stores[&config.id].call(move |store| {
                crate::fixtures::seed_if_empty(store, &account).unwrap();
            }))
            .unwrap();
            futures::executor::block_on(stores[&config.id].call_maintenance(|_| ())).unwrap();
        }
        app.run_until_parked();
        // These tests drive mailbox updates themselves. Drain connection
        // events so a sync retry cannot queue another read mid-assertion.
        let workers = window
            .update(app, |view, _, cx| {
                view.views
                    .values()
                    .filter_map(|view| {
                        view.update(cx, |inbox, _| {
                            inbox
                                .sync
                                .take()
                                .and_then(crate::sync_worker::SyncHandle::stop)
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap();
        for worker in workers {
            worker.join().unwrap();
        }
        settle_inbox_reads(app, &stores);
        (registry, window, stores)
    }

    pub(in crate::view) fn settle_inbox_reads(
        app: &mut TestAppContext,
        stores: &HashMap<String, super::super::StoreClient>,
    ) {
        // The list can queue a separate conversation read after it lands.
        for _ in 0..2 {
            app.run_until_parked();
            for store in stores.values() {
                futures::executor::block_on(store.call(|_| ())).unwrap();
                futures::executor::block_on(store.call_background(|_| ())).unwrap();
            }
        }
        app.run_until_parked();
    }

    #[test]
    fn accounts_paints_the_active_account_and_its_connection_actions() {
        use crate::model::settings::{Page, Row, Section};

        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let registry = Registry::resolve().unwrap();
        std::fs::create_dir_all(registry.directory()).unwrap();
        write_account(&registry, "mail", "");
        let mut app = TestAppContext::single();
        let window = app.add_window(|window, cx| {
            AccountWindow::new(mailbox::startup(), false, None, window, cx)
        });
        window
            .update(&mut app, |view, _, cx| {
                view.active.update(cx, |inbox, cx| {
                    inbox.session.overlay = Overlay::Settings;
                    inbox.session.settings_nav.page = Page::Section(Section::Accounts);
                    assert_eq!(
                        inbox.session.settings_nav.availability.active_account,
                        Some(0)
                    );
                    assert_eq!(
                        inbox.session.settings_nav.rows(Section::Accounts).next(),
                        Some(Row::Account(0))
                    );
                    cx.notify();
                });
            })
            .unwrap();
        app.update(|cx| {
            gpui::AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        });
    }

    #[test]
    fn a_catalog_scan_during_a_wal_write_keeps_the_open_account_view() {
        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let registry = Registry::resolve().unwrap();
        std::fs::create_dir_all(registry.directory()).unwrap();
        write_account(&registry, "mail", "");
        let mut app = TestAppContext::single();
        let window = app.add_window(|window, cx| {
            AccountWindow::new(mailbox::startup(), false, None, window, cx)
        });
        let original = window.update(&mut app, |view, _, _| view.active()).unwrap();
        let store = original.read_with(&app, |inbox, _| inbox.store.clone());
        futures::executor::block_on(store.call(|_| ())).unwrap();
        app.run_until_parked();

        let base = mailbox::store_path().unwrap();
        let path = registry.store_path(&base, "mail").unwrap();
        let writer = rusqlite::Connection::open(path).unwrap();
        assert_eq!(
            writer
                .query_row::<String, _, _>("PRAGMA journal_mode", [], |row| row.get(0))
                .unwrap(),
            "wal"
        );
        writer
            .execute_batch(
                "BEGIN IMMEDIATE; UPDATE accounts SET email = 'uncommitted@example.test'",
            )
            .unwrap();
        window
            .update(&mut app, |view, window, cx| {
                original.update(cx, |inbox, _| {
                    inbox.session.folder = "Sent".into();
                    inbox.session.cursor_id = Some("selected-thread".into());
                    inbox.session.search = Some(Default::default());
                    inbox.session.search.as_mut().unwrap().query = "trail".into();
                });
                let accounts = catalog(&registry);
                assert_eq!(
                    accounts.default_config().unwrap().email,
                    "mail@example.test"
                );
                view.reconcile(&registry, accounts, None, window, cx);
                assert_eq!(view.active_id.as_deref(), Some("mail"));
                assert_eq!(view.active(), original);
                let inbox = original.read(cx);
                assert!(!inbox.retired);
                assert_eq!(inbox.session.folder, "Sent");
                assert_eq!(inbox.session.cursor_id.as_deref(), Some("selected-thread"));
                assert_eq!(inbox.session.search.as_ref().unwrap().query, "trail");
            })
            .unwrap();
        writer.execute_batch("ROLLBACK").unwrap();
    }

    #[test]
    fn replaced_accounts_wait_for_the_previous_worker_before_reopening() {
        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let registry = Registry::resolve().unwrap();
        std::fs::create_dir_all(registry.directory()).unwrap();
        write_account(&registry, "mail", "");
        write_account(&registry, "work", "");
        let mut app = TestAppContext::single();
        let window = app.add_window(|window, cx| {
            AccountWindow::new(mailbox::startup(), false, None, window, cx)
        });
        let old = window
            .update(&mut app, |view, _, _| view.views["work"].clone())
            .unwrap();
        let store = old.read_with(&app, |inbox, _| inbox.store.clone());
        let sibling_store = window
            .update(&mut app, |view, _, cx| {
                view.views["mail"].read(cx).store.clone()
            })
            .unwrap();
        futures::executor::block_on(sibling_store.call(|_| ())).unwrap();
        futures::executor::block_on(store.call(|_| ())).unwrap();
        app.run_until_parked();
        let check_position = |inbox: &Inbox| {
            assert_eq!(inbox.session.folder, "Sent");
            assert_eq!(inbox.session.cursor_id.as_deref(), Some("selected-thread"));
            assert_eq!(inbox.session.search.as_ref().unwrap().query, "trail");
        };
        window
            .update(&mut app, |view, window, cx| {
                view.switch("work", window, cx);
                old.update(cx, |inbox, _| {
                    inbox.session.folder = "Sent".into();
                    inbox.session.search = Some(Default::default());
                    inbox.session.search.as_mut().unwrap().query = "trail".into();
                    inbox.session.cursor_id = Some("selected-thread".into());
                });
            })
            .unwrap();

        mailbox::import_identities(
            &fell_core::AccountId("work".into()),
            vec!["alias@example.test".into()],
        )
        .unwrap();
        window
            .update(&mut app, |view, window, cx| {
                view.reconcile(&registry, registry.load(), None, window, cx);
                assert_eq!(view.active(), old);
                assert!(view.stopping.is_empty());
                check_position(old.read(cx));
            })
            .unwrap();
        futures::executor::block_on(store.call(|_| ())).unwrap();

        write_account(&registry, "work", "name = 'New work'");
        window
            .update(&mut app, |view, window, cx| {
                view.reconcile(&registry, registry.load(), None, window, cx);
                assert!(view.stopping.contains("work"));
                assert!(!view.views.contains_key("work"));
                assert!(old.read(cx).retired);
                assert_eq!(view.active(), old);
                assert_eq!(view.active_id.as_deref(), Some("work"));
                check_position(old.read(cx));
            })
            .unwrap();
        app.run_until_parked();
        let reloaded = window
            .update(&mut app, |view, _, cx| {
                let next = &view.views["work"];
                assert_ne!(next, &old);
                assert_eq!(&view.active(), next);
                assert_eq!(next.read(cx).session.account_name, "New work");
                check_position(next.read(cx));
                assert!(!view.stopping.contains("work"));
                next.clone()
            })
            .unwrap();
        assert!(futures::executor::block_on(store.call(|_| ())).is_err());

        // A keyring-only password change publishes a new file with the same
        // parsed settings. The file identity still has to trigger a reload.
        let reopened_store = reloaded.read_with(&app, |inbox, _| inbox.store.clone());
        futures::executor::block_on(reopened_store.call(|_| ())).unwrap();
        app.run_until_parked();
        let (mut unchanged, identity) = registry
            .get_with_identity(&fell_core::AccountId("work".into()))
            .unwrap()
            .unwrap();
        mailbox::stage_connection_config(
            &mut unchanged,
            mailbox::AccountSave::Update,
            Some(identity),
        )
        .unwrap()
        .publish()
        .unwrap();
        window
            .update(&mut app, |view, window, cx| {
                view.reconcile(&registry, registry.load(), None, window, cx);
                assert!(reloaded.read(cx).retired);
                assert!(!view.views.contains_key("work"));
            })
            .unwrap();
        app.run_until_parked();
        assert!(futures::executor::block_on(reopened_store.call(|_| ())).is_err());
        window
            .update(&mut app, |view, _, cx| {
                assert_ne!(view.active(), reloaded);
                check_position(view.active.read(cx));
            })
            .unwrap();
    }

    #[test]
    fn mailto_waits_for_the_new_active_account() {
        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let registry = Registry::resolve().unwrap();
        std::fs::create_dir_all(registry.directory()).unwrap();
        write_account(&registry, "mail", "");
        write_account(&registry, "work", "");
        let mut app = TestAppContext::single();
        let hub = std::sync::Arc::new(fell_core::compose::DraftHub::new());
        let (mut send, requests) = futures::channel::mpsc::channel(4);
        app.update(|cx| {
            cx.set_global(ExternalCompose(Some(requests)));
            cx.set_global(crate::draft_host::AgentDrafts(hub.clone()));
        });
        let window = app.add_window(|window, cx| {
            AccountWindow::new(mailbox::startup(), false, None, window, cx)
        });
        let clients = window
            .update(&mut app, |view, _, cx| {
                view.views
                    .values()
                    .map(|inbox| inbox.read(cx).store.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap();
        for client in clients {
            futures::executor::block_on(client.call(|_| ())).unwrap();
        }
        app.run_until_parked();
        let first = window.update(&mut app, |view, _, _| view.active()).unwrap();
        let (first_ready, first_wait) = oneshot::channel();
        let (second_ready, second_wait) = oneshot::channel();
        window
            .update(&mut app, |view, _, cx| {
                first.update(cx, |inbox, _| inbox.compose_ready = first_wait.shared());
                view.views["work"]
                    .update(cx, |inbox, _| inbox.compose_ready = second_wait.shared());
            })
            .unwrap();
        send.try_send(crate::compose_launch::mailto("mailto:friend@example.test").unwrap())
            .unwrap();
        app.run_until_parked();
        assert!(hub.focused_id().is_none());

        window
            .update(&mut app, |view, window, cx| view.switch("work", window, cx))
            .unwrap();
        let _ = first_ready.send(());
        app.run_until_parked();
        assert!(hub.focused_id().is_none());

        second_ready.send(()).unwrap();
        app.run_until_parked();
        let draft = hub.focused_id().unwrap();
        assert_eq!(
            hub.with_session(&draft, |draft| draft.account_id().0.clone())
                .as_deref(),
            Some("work")
        );
    }

    #[test]
    fn account_picker_and_inbox_fade_on_every_switch() {
        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let registry = Registry::resolve().unwrap();
        std::fs::create_dir_all(registry.directory()).unwrap();
        write_account(&registry, "mail", "");
        write_account(&registry, "work", "");
        let mut app = TestAppContext::single();
        let window = app.add_window(|window, cx| {
            AccountWindow::new(mailbox::startup(), false, None, window, cx)
        });
        for id in ["work", "mail", "work"] {
            window
                .update(&mut app, |view, _, cx| {
                    let current = view.active();
                    current.update(cx, |inbox, cx| {
                        inbox.motion.motion = motion::Motion::new(true);
                        inbox.session.on_key(KeyId::Char('g'), 10);
                        inbox.session.on_key(KeyId::Char('A'), 10);
                        assert_eq!(inbox.session.overlay, Overlay::Folders);
                        // Exercise the switch after the picker has finished opening.
                        let now = inbox.motion.clock.now();
                        inbox
                            .motion
                            .observe_layout(&inbox.session, (true, true), now);
                        inbox.motion.settle(now);
                        cx.notify();
                    });
                })
                .unwrap();
            app.update(|cx| {
                gpui::AnyWindowHandle::from(window)
                    .update(cx, |_, window, cx| window.draw(cx).clear(cx))
                    .unwrap();
            });
            window
                .update(&mut app, |view, window, cx| {
                    let stale = Instant::now() - Duration::from_secs(1);
                    for inbox in [&view.active, &view.views[id]] {
                        inbox.update(cx, |inbox, _| {
                            inbox.motion.motion = motion::Motion::new(true);
                            inbox.motion.clock.idle();
                            inbox.motion.clock.now_at(stale);
                        });
                    }
                    view.switch(id, window, cx);
                    let active = view.active();
                    let first = Instant::now();
                    let opacity = |real, cx: &mut App| {
                        active.update(cx, |inbox, _| {
                            let now = inbox.motion.clock.frame(real);
                            inbox.account_opacity(now)
                        })
                    };
                    let mut arrival = opacity(first, cx);
                    let mut exit = view.picker_opacity(first).unwrap().surface;
                    assert!(arrival < 1.0 && exit > 0.9);
                    for millis in [20, 40, 60, 80] {
                        let frame = first + Duration::from_millis(millis);
                        let next_arrival = opacity(frame, cx);
                        let next_exit = view.picker_opacity(frame).unwrap().surface;
                        assert!(next_arrival > arrival && next_arrival < 1.0);
                        assert!(next_exit < exit && next_exit > 0.0);
                        arrival = next_arrival;
                        exit = next_exit;
                    }
                    let _ = opacity(first + Duration::from_millis(100), cx);
                    let _ = view.picker_opacity(first + Duration::from_millis(100));
                    let last = first + motion::FADE;
                    assert_eq!(opacity(last, cx), 1.0);
                    assert!(view.picker_opacity(last).is_none());
                })
                .unwrap();
        }
    }

    #[test]
    fn account_switch_rebuilds_the_picker_and_guards_queued_enter() {
        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let registry = Registry::resolve().unwrap();
        std::fs::create_dir_all(registry.directory()).unwrap();
        write_account(&registry, "mail", "");
        write_account(&registry, "work", "");
        let leftover = registry.directory().parent().unwrap().join("account.toml");
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(leftover)
            .unwrap()
            .write_all(b"invalid = [")
            .unwrap();
        let mut app = TestAppContext::single();
        let window = app.add_window(|window, cx| {
            AccountWindow::new(mailbox::startup(), false, None, window, cx)
        });
        window
            .update(&mut app, |view, window, cx| {
                let original = view.active();
                assert!(original.read(cx).session.account_config_error.is_none());
                original.update(cx, |inbox, _| {
                    inbox.motion.motion = motion::Motion::new(true);
                    inbox.session.overlay = Overlay::Settings;
                    inbox.session.settings_nav.page = crate::model::settings::Page::Section(
                        crate::model::settings::Section::Accounts,
                    );
                });
                view.switch_with_input("work", true, window, cx);
                let at = Instant::now();
                assert!(view.picker_opacity(at).unwrap().surface > 0.9);
                for millis in [20, 40, 60, 80, 100] {
                    assert!(
                        view.picker_opacity(at + Duration::from_millis(millis))
                            .is_some()
                    );
                }
                assert!(view.picker_opacity(at + motion::FADE).is_none());
                view.active().update(cx, |inbox, _| {
                    let after_stall = at + Duration::from_millis(300);
                    assert!(inbox.advance_switch_enter_guard(after_stall));
                    for _ in 0..4 {
                        assert!(inbox.swallow_switch_enter(false, after_stall));
                    }
                    for millis in (316..=600).step_by(16) {
                        inbox.advance_switch_enter_guard(at + Duration::from_millis(millis));
                    }
                    let deliberate = at + Duration::from_millis(600);
                    assert!(!inbox.swallow_switch_enter(false, deliberate));
                    assert!(inbox.swallow_switch_enter(true, deliberate));

                    inbox.session.on_key(KeyId::Char('g'), 10);
                    inbox.session.on_key(KeyId::Char('A'), 10);
                    assert_eq!(inbox.session.overlay, Overlay::Folders);
                    let choices = inbox.session.picker_choices();
                    assert_eq!(
                        choices
                            .iter()
                            .filter(|choice| choice.mark == Some("✓"))
                            .map(|choice| choice.name.as_str())
                            .collect::<Vec<_>>(),
                        ["work"]
                    );
                    assert_eq!(choices[inbox.session.folder_index].name, "work");
                });
                view.switch("mail", window, cx);
                original.update(cx, |inbox, _| {
                    assert!(!inbox.swallow_switch_enter(false, Instant::now()));
                });
            })
            .unwrap();
    }

    #[test]
    fn the_switch_enter_guard_expires_with_slow_frames() {
        for interval in [50, 100] {
            let start = Instant::now();
            let mut guard = super::super::AccountSwitchEnterGuard::new(start);
            for millis in (0..=600).step_by(interval) {
                guard.frame(start + Duration::from_millis(millis));
            }
            assert!(
                !guard.armed(start + Duration::from_millis(600)),
                "{interval} ms frames"
            );
        }
    }

    #[test]
    fn the_switch_enter_guard_keeps_queued_input_blocked_after_a_stall() {
        let start = Instant::now();
        let mut guard = super::super::AccountSwitchEnterGuard::new(start);
        assert!(guard.frame(start));
        let late_frame = start + Duration::from_millis(300);
        assert!(guard.frame(late_frame));
        for millis in [300, 310, 320] {
            assert!(guard.armed(start + Duration::from_millis(millis)));
        }
    }

    #[test]
    fn the_switch_enter_guard_expires_during_repeated_presses_without_frames() {
        let start = Instant::now();
        let guard = super::super::AccountSwitchEnterGuard::new(start);
        for millis in [300, 601, 950] {
            assert!(guard.armed(start + Duration::from_millis(millis)));
        }
        for millis in [1000, 1050, 1200] {
            assert!(!guard.armed(start + Duration::from_millis(millis)));
        }
    }

    #[test]
    fn a_failed_removal_reopens_the_outgoing_mailbox_view() {
        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let registry = Registry::resolve().unwrap();
        std::fs::create_dir_all(registry.directory()).unwrap();
        write_account(&registry, "mail", "name = 'Harbor Desk'");
        write_account(&registry, "work", "");
        let mut app = TestAppContext::single();
        let window = app.add_window(|window, cx| {
            AccountWindow::new(mailbox::startup(), false, None, window, cx)
        });
        let original = window.update(&mut app, |view, _, _| view.active()).unwrap();
        let store = original.read_with(&app, |inbox, _| inbox.store.clone());
        futures::executor::block_on(store.call(|_| ())).unwrap();
        app.run_until_parked();
        let base = mailbox::store_path().unwrap();
        let mailbox = registry.mailbox_path(&base, "mail").unwrap();
        let other_session = fell_core::Store::open_existing(&mailbox).unwrap();
        let path = registry.path("mail").unwrap();
        let expected = catalog(&registry)
            .entries
            .into_iter()
            .find(|entry| entry.path == path)
            .unwrap()
            .file_identity;
        window
            .update(&mut app, |view, window, cx| {
                original.update(cx, |inbox, _| {
                    inbox.session.folder = "Sent".into();
                    inbox.session.cursor_id = Some("selected-thread".into());
                    inbox.session.search = Some(Default::default());
                    inbox.session.search.as_mut().unwrap().query = "trail".into();
                });
                view.request_removal(
                    "mail",
                    &registry,
                    RequestedRemoval {
                        kind: AccountRemovalKind::Account,
                        path: path.clone(),
                        expected,
                        delete: true,
                        name: "Harbor Desk".into(),
                    },
                    window,
                    cx,
                );
            })
            .unwrap();
        app.run_until_parked();
        window
            .update(&mut app, |view, _, cx| {
                assert_eq!(view.active_id.as_deref(), Some("mail"));
                assert_ne!(view.active(), original);
                let inbox = view.active.read(cx);
                assert_eq!(inbox.session.folder, "Sent");
                assert_eq!(inbox.session.cursor_id.as_deref(), Some("selected-thread"));
                assert_eq!(inbox.session.search.as_ref().unwrap().query, "trail");
                let toast = inbox.session.toast.as_ref().unwrap();
                assert!(toast.text.starts_with("Couldn't remove Harbor Desk"));
                assert!(toast.text.contains("fell-mcp"));
            })
            .unwrap();
        assert!(path.is_file());
        assert!(mailbox.is_file());
        drop(other_session);
    }

    #[test]
    fn deleting_the_active_account_moves_the_inbox_and_cursor_past_damaged_rows() {
        use crate::model::settings::{Page, Row, Section};

        let Some(_root) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let registry = Registry::resolve().unwrap();
        std::fs::create_dir_all(registry.directory()).unwrap();
        for id in ["mail", "studio", "work"] {
            write_account(&registry, id, "");
        }
        let damaged = registry.path("unreadable").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&damaged)
            .unwrap()
            .write_all(b"invalid = [")
            .unwrap();
        let mut app = TestAppContext::single();
        let window = app.add_window(|window, cx| {
            AccountWindow::new(mailbox::startup(), false, None, window, cx)
        });
        // This interrupted row joins the catalog while removal is in progress.
        let base = mailbox::store_path().unwrap();
        std::fs::create_dir_all(base.with_extension("accounts").join("000.db.removing")).unwrap();
        for (id, index, next, next_index) in [
            ("studio", 1, Some("work"), 3),
            ("work", 3, Some("mail"), 1),
            ("mail", 1, None, 1),
        ] {
            let path = registry.path(id).unwrap();
            let expected = catalog(&registry)
                .entries
                .into_iter()
                .find(|entry| entry.path == path)
                .unwrap()
                .file_identity;
            window
                .update(&mut app, |view, window, cx| {
                    view.switch(id, window, cx);
                    assert_eq!(view.active_id.as_deref(), Some(id));
                    view.active.update(cx, |inbox, _| {
                        inbox.session.overlay = Overlay::Settings;
                        inbox.session.settings_nav.page = Page::Section(Section::Accounts);
                        inbox.session.settings_nav.select_row(Row::Account(index));
                    });
                    view.request_removal(
                        id,
                        &registry,
                        RequestedRemoval {
                            kind: AccountRemovalKind::Account,
                            path: path.clone(),
                            expected,
                            delete: true,
                            name: id.into(),
                        },
                        window,
                        cx,
                    );
                })
                .unwrap();
            app.run_until_parked();
            window
                .update(&mut app, |view, _, cx| {
                    let inbox = view.active.read(cx);
                    assert_eq!(view.active_id.as_deref(), next, "{:?}", inbox.session.toast);
                    let selected =
                        next.map_or_else(|| damaged.clone(), |id| registry.path(id).unwrap());
                    let selection = inbox
                        .settings_view
                        .account_selection(&inbox.session.settings_nav);
                    assert_eq!(selection, Some((next_index, selected)));
                })
                .unwrap();
            assert!(!path.exists());
        }
        assert!(damaged.is_file());
    }

    #[test]
    fn a_confirmed_removal_waiting_on_reload_runs_before_reopening() {
        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let registry = Registry::resolve().unwrap();
        std::fs::create_dir_all(registry.directory()).unwrap();
        write_account(&registry, "mail", "");
        write_account(&registry, "work", "");
        let mut app = TestAppContext::single();
        let window = app.add_window(|window, cx| {
            AccountWindow::new(mailbox::startup(), false, None, window, cx)
        });
        let sibling_store = window
            .update(&mut app, |view, _, cx| {
                view.views["mail"].read(cx).store.clone()
            })
            .unwrap();
        futures::executor::block_on(sibling_store.call(|_| ())).unwrap();
        let (entered, wait) = std::sync::mpsc::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let job = window
            .update(&mut app, |view, _, cx| {
                view.views["work"].read(cx).store.call(move |_| {
                    entered.send(()).unwrap();
                    blocked.recv().unwrap();
                })
            })
            .unwrap();
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        write_account(&registry, "work", "name = 'New work'");
        let catalog = registry.load();
        let path = registry.path("work").unwrap();
        let expected = catalog
            .entries
            .iter()
            .find(|entry| entry.path == path)
            .unwrap()
            .file_identity;
        window
            .update(&mut app, |view, window, cx| {
                view.reconcile(&registry, catalog, None, window, cx);
                assert!(view.stopping.contains("work"));
                view.request_removal(
                    "work",
                    &registry,
                    RequestedRemoval {
                        kind: AccountRemovalKind::Account,
                        path: path.clone(),
                        expected,
                        delete: false,
                        name: "New work".into(),
                    },
                    window,
                    cx,
                );
                assert!(view.removing.contains_key("work"));
                assert!(!view.views.contains_key("work"));
                assert!(path.is_file());
            })
            .unwrap();
        release.send(()).unwrap();
        futures::executor::block_on(job).unwrap();
        app.run_until_parked();
        window
            .update(&mut app, |view, _, cx| {
                assert!(!view.stopping.contains("work"));
                assert!(!view.removing.contains_key("work"));
                assert!(
                    !view.views.contains_key("work"),
                    "{:?}",
                    view.active.read(cx).session.toast
                );
            })
            .unwrap();
        assert!(!path.exists());
        let base = mailbox::store_path().unwrap();
        assert!(registry.store_path(&base, "work").unwrap().is_file());
    }

    #[test]
    fn compose_listener_routes_again_after_its_first_account_is_removed() {
        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let registry = Registry::resolve().unwrap();
        std::fs::create_dir_all(registry.directory()).unwrap();
        write_account(&registry, "mail", "");
        write_account(&registry, "work", "");
        let mut app = TestAppContext::single();
        let hub = std::sync::Arc::new(fell_core::compose::DraftHub::new());
        let (send, requests) = futures::channel::mpsc::channel(4);
        app.update(|cx| {
            cx.set_global(ExternalCompose(Some(requests)));
            cx.set_global(crate::draft_host::AgentDrafts(hub.clone()));
        });
        let window = app.add_window(|window, cx| {
            AccountWindow::new(mailbox::startup(), false, None, window, cx)
        });
        let clients = window
            .update(&mut app, |view, _, cx| {
                view.views
                    .values()
                    .map(|view| view.read(cx).store.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap();
        for client in clients {
            futures::executor::block_on(client.call(|_| ())).unwrap();
        }
        app.run_until_parked();
        let mut send = send;
        send.try_send(crate::compose_launch::mailto("mailto:first@example.test").unwrap())
            .unwrap();
        app.run_until_parked();
        let first = hub.focused_id().unwrap();
        assert_eq!(
            hub.with_session(&first, |draft| draft.account_id().0.clone())
                .as_deref(),
            Some("mail")
        );

        registry
            .remove(&mailbox::store_path().unwrap(), "mail", false)
            .unwrap();
        window
            .update(&mut app, |view, window, cx| {
                view.reconcile(&registry, registry.load(), None, window, cx);
                assert_eq!(view.active_id.as_deref(), Some("work"));
            })
            .unwrap();
        send.try_send(crate::compose_launch::cli(&["--to=second@example.test".into()]).unwrap())
            .unwrap();
        app.run_until_parked();
        let second = hub.focused_id().unwrap();
        assert_ne!(first, second);
        assert_eq!(
            hub.with_session(&second, |draft| draft.account_id().0.clone())
                .as_deref(),
            Some("work")
        );
    }

    #[test]
    fn all_inboxes_waits_for_its_first_page_and_restores_each_account_view() {
        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let mut app = TestAppContext::single();
        let (_, window, stores) = all_inboxes_fixture(&mut app, &["mail", "work"]);

        let (entered, wait) = std::sync::mpsc::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let held = stores["work"].call(move |_| {
            entered.send(()).unwrap();
            blocked.recv().unwrap();
        });
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        let (personal, work, personal_scroll, work_scroll, merged) = window
            .update(&mut app, |view, window, cx| {
                let prepare = |view: &Entity<Inbox>, folder: &str, position: f32, cx: &mut App| {
                    view.update(cx, |inbox, _| {
                        inbox.session.folder = folder.into();
                        inbox.session.cursor_id = Some(format!("{folder}-selection"));
                        inbox.set_list_offset(position);
                        inbox.list_scroll.clone()
                    })
                };
                let personal = view.views["mail"].clone();
                let work = view.views["work"].clone();
                let personal_scroll = prepare(&personal, "Sent", -120.0, cx);
                let work_scroll = prepare(&work, "Drafts", -240.0, cx);
                assert!(personal.read(cx).session.discovers(Action::AllInboxes));
                view.switch(ALL_INBOXES, window, cx);
                let merged = view.all_inboxes.clone().unwrap();
                assert_eq!(view.active(), personal);
                assert!(merged.read(cx).session.loading);
                (personal, work, personal_scroll, work_scroll, merged)
            })
            .unwrap();
        app.run_until_parked();
        window
            .update(&mut app, |view, _, _| assert_eq!(view.active(), personal))
            .unwrap();
        release.send(()).unwrap();
        futures::executor::block_on(held).unwrap();
        settle_inbox_reads(&mut app, &stores);
        window
            .update(&mut app, |view, window, cx| {
                assert_eq!(view.active(), merged);
                let inbox = merged.read(cx);
                assert!(inbox.session.all_inboxes);
                assert!(!inbox.session.threads.is_empty());
                view.switch(TOGGLE_ALL_INBOXES, window, cx);
                assert_eq!(view.active(), personal);
                let personal_state = personal.read(cx);
                assert_eq!(personal_state.session.folder, "Sent");
                assert_eq!(
                    personal_state.session.cursor_id.as_deref(),
                    Some("Sent-selection")
                );
                assert!(std::rc::Rc::ptr_eq(
                    &personal_state.list_scroll.0,
                    &personal_scroll.0
                ));
                assert_eq!(personal_state.list_offset(), -120.0);
                view.switch("work", window, cx);
                view.switch(ALL_INBOXES, window, cx);
            })
            .unwrap();
        settle_inbox_reads(&mut app, &stores);
        window
            .update(&mut app, |view, window, cx| {
                assert_eq!(view.active(), merged);
                view.switch(TOGGLE_ALL_INBOXES, window, cx);
                assert_eq!(view.active(), work);
                let work_state = work.read(cx);
                assert_eq!(work_state.session.folder, "Drafts");
                assert_eq!(
                    work_state.session.cursor_id.as_deref(),
                    Some("Drafts-selection")
                );
                assert!(std::rc::Rc::ptr_eq(
                    &work_state.list_scroll.0,
                    &work_scroll.0
                ));
            })
            .unwrap();
    }

    #[test]
    fn rapid_all_inboxes_navigation_drops_the_previous_accounts_reader() {
        use gpui::{px, size};

        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let mut app = TestAppContext::single();
        let accounts = ["mail", "studio", "work"];
        let (_, window, stores) = all_inboxes_fixture(&mut app, &accounts);
        app.simulate_window_resize(window.into(), size(px(1200.), px(780.)));
        window
            .update(&mut app, |view, window, cx| {
                view.switch(ALL_INBOXES, window, cx)
            })
            .unwrap();
        settle_inbox_reads(&mut app, &stores);
        let rows = window
            .update(&mut app, |view, _, cx| {
                view.active.update(cx, |inbox, cx| {
                    let rows = accounts.map(|account| {
                        inbox
                            .session
                            .threads
                            .iter()
                            .find(|row| row.account_label.as_deref() == Some(account))
                            .unwrap()
                            .clone()
                    });
                    assert!(inbox.session.select_if_present(&rows[0].id));
                    inbox.request_messages(true, cx);
                    rows
                })
            })
            .unwrap();
        settle_inbox_reads(&mut app, &stores);
        app.update(|cx| {
            gpui::AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        });
        let selected = rows.each_ref().map(|row| row.id.clone());
        window
            .update(&mut app, |view, _, cx| {
                view.active.update(cx, |inbox, cx| {
                    assert_eq!(inbox.open_thread.as_ref(), Some(&selected[0]));
                    assert!(inbox.painted_reader.is_some());
                    let first_subject = inbox.shown_subject();
                    // Fix the row order after painting, since a list read can repopulate it.
                    inbox.session.set_page(Vec::from(rows), false, false, 0);
                    assert!(inbox.session.select_if_present(&selected[0]));
                    // Both keys are dispatched in one update, before the first read can land.
                    for id in &selected[1..] {
                        let before = inbox.before_step();
                        let step = inbox.session.on_key(KeyId::Char('j'), 10);
                        inbox.apply_step(step, before, cx);
                        assert_eq!(inbox.session.cursor_id.as_ref(), Some(id));
                        assert!(inbox.session.messages.is_empty());
                        if id == &selected[1] {
                            let waiting = inbox.waiting_all_reader.as_ref().unwrap();
                            assert_eq!(waiting.snapshot.subject, first_subject);
                        }
                    }
                    assert_eq!(inbox.account_id.as_str(), "work");
                    assert!(
                        inbox.waiting_all_reader.is_none(),
                        "the reader from two accounts ago is still held"
                    );
                });
            })
            .unwrap();
        settle_inbox_reads(&mut app, &stores);
        window
            .update(&mut app, |view, _, cx| {
                let inbox = view.active.read(cx);
                assert_eq!(inbox.open_thread.as_ref(), Some(&selected[2]));
                assert!(!inbox.session.messages.is_empty());
            })
            .unwrap();
    }

    #[test]
    fn all_inboxes_entry_and_temporary_views_keep_the_selection() {
        use crate::keymap::KeyId;

        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let mut app = TestAppContext::single();
        let (_, window, stores) = all_inboxes_fixture(&mut app, &["mail", "work"]);
        let selected = window
            .update(&mut app, |view, window, cx| {
                let id = view.active.update(cx, |inbox, _| {
                    let id = inbox.session.threads[2].id.clone();
                    assert!(inbox.session.select_if_present(&id));
                    row_id(&inbox.account_id, &fell_core::ThreadId(id))
                });
                view.switch(ALL_INBOXES, window, cx);
                id
            })
            .unwrap();
        settle_inbox_reads(&mut app, &stores);
        let selected = window
            .update(&mut app, |view, _, cx| {
                assert!(view.all_inboxes_active());
                view.active.update(cx, |inbox, cx| {
                    assert_eq!(inbox.session.cursor_id.as_ref(), Some(&selected));
                    assert_eq!(inbox.open_thread.as_ref(), Some(&selected));
                    let subject = inbox.shown_subject();
                    inbox.painted_reader = Some(super::super::ReaderLayout {
                        columns: super::super::ReaderColumns::split(740., 15.),
                        left: 430.,
                        focus: 0.,
                        message_cursor: inbox.session.message_cursor,
                    });
                    inbox.conv_layout_current = true;
                    let row = inbox
                        .session
                        .threads
                        .iter()
                        .filter(|row| row.account_label.as_deref() == Some("work"))
                        .nth(1)
                        .unwrap()
                        .id
                        .clone();
                    assert!(inbox.session.select_if_present(&row));
                    assert_eq!(
                        inbox.all_reader_account(cx).as_deref(),
                        Some("work · work@example.test")
                    );
                    inbox.request_messages(true, cx);
                    let waiting = inbox.waiting_all_reader.as_ref().unwrap();
                    assert_eq!(waiting.snapshot.subject, subject);
                    assert!(!waiting.snapshot.messages.is_empty());
                    assert!(inbox.session.messages.is_empty());
                    row
                })
            })
            .unwrap();
        settle_inbox_reads(&mut app, &stores);
        window
            .update(&mut app, |view, _, cx| {
                let inbox = view.active.read(cx);
                assert_eq!(inbox.open_thread.as_ref(), Some(&selected));
                assert!(inbox.waiting_all_reader.is_none());
            })
            .unwrap();

        for action in [
            Action::Settings,
            Action::Search,
            Action::FolderPicker,
            Action::LabelList,
        ] {
            window
                .update(&mut app, |view, _, cx| {
                    view.active.update(cx, |inbox, cx| {
                        let before = inbox.before_step();
                        let step = inbox.session.perform(action, 10);
                        inbox.apply_step(step, before, cx);
                    });
                })
                .unwrap();
            app.run_until_parked();
            window
                .update(&mut app, |view, _, cx| {
                    let (_, thread) =
                        super::super::all_inboxes::owner_and_thread(&selected).unwrap();
                    if action != Action::Search {
                        assert_eq!(
                            view.active.read(cx).session.cursor_id.as_deref(),
                            Some(thread.as_str())
                        );
                    }
                })
                .unwrap();
            let held = if action == Action::Settings {
                window
                    .update(&mut app, |view, _, cx| {
                        view.active.update(cx, |inbox, cx| {
                            let before = inbox.before_step();
                            let step = inbox.session.on_key(KeyId::Char(':'), 10);
                            inbox.apply_step(step, before, cx);
                        });
                    })
                    .unwrap();
                app.run_until_parked();
                let (entered, wait) = std::sync::mpsc::channel();
                let (release, blocked) = std::sync::mpsc::channel();
                let reply = stores["work"].call(move |_| {
                    entered.send(()).unwrap();
                    let _ = blocked.recv();
                });
                wait.recv_timeout(Duration::from_secs(5)).unwrap();
                Some((release, reply))
            } else {
                None
            };
            window
                .update(&mut app, |view, _, cx| {
                    assert_eq!(view.active, view.views["work"]);
                    view.active.update(cx, |inbox, cx| {
                        if action == Action::Search {
                            inbox
                                .web_mail
                                .preferences
                                .insert("sender@example.test".into(), (None, false));
                        }
                        for _ in 0..2 {
                            if inbox.session.overlay == Overlay::None
                                && inbox.session.search.is_none()
                            {
                                break;
                            }
                            let before = inbox.before_step();
                            let step = inbox.session.on_key(KeyId::Escape, 10);
                            inbox.apply_step(step, before, cx);
                        }
                    });
                })
                .unwrap();
            app.run_until_parked();
            window
                .update(&mut app, |view, _, cx| {
                    assert!(view.all_inboxes_active(), "{action:?}");
                    assert_eq!(view.active_id.as_deref(), Some("mail"));
                    let inbox = view.active.read(cx);
                    assert_eq!(inbox.session.cursor_id.as_ref(), Some(&selected));
                    assert_eq!(inbox.open_thread.as_ref(), Some(&selected));
                    assert!(inbox.waiting_all_reader.is_none());
                    if action == Action::Search {
                        assert_eq!(
                            inbox.web_mail.preferences.get("sender@example.test"),
                            Some(&(None, false))
                        );
                    }
                })
                .unwrap();
            if let Some((release, reply)) = held {
                release.send(()).unwrap();
                futures::executor::block_on(reply).unwrap();
            }
            settle_inbox_reads(&mut app, &stores);
        }
    }

    #[test]
    fn merged_entry_waits_for_account_edits_and_remembers_the_live_cursor() {
        use super::super::all_inboxes::row_id;

        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let mut app = TestAppContext::single();
        let (_, window, stores) = all_inboxes_fixture(&mut app, &["mail", "work"]);
        let (entered, wait) = std::sync::mpsc::channel();
        let (release_first, blocked) = std::sync::mpsc::channel();
        let first = stores["work"].call(move |_| {
            entered.send(()).unwrap();
            blocked.recv().unwrap();
        });
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        window
            .update(&mut app, |view, window, cx| {
                view.switch(ALL_INBOXES, window, cx);
                assert_eq!(view.active(), view.views["mail"]);
            })
            .unwrap();
        let first_page_read = stores["work"].call(|_| ());
        let (release_follow_up, blocked) = std::sync::mpsc::channel();
        let follow_up = stores["work"].call_background(move |_| blocked.recv().unwrap());
        // The merged read has already captured this account's pre-edit rows.
        futures::executor::block_on(stores["mail"].call(|_| ())).unwrap();
        let (archived, initial_cursor) = window
            .update(&mut app, |view, _, cx| {
                view.active.update(cx, |inbox, cx| {
                    let initial_cursor = inbox.session.cursor_id.clone().unwrap();
                    let before = inbox.before_step();
                    let rows = inbox.page_rows();
                    let step = inbox.session.on_key(KeyId::Char('j'), rows);
                    inbox.apply_step(step, before, cx);
                    let selected = inbox.session.cursor_id.clone().unwrap();
                    assert_ne!(selected, initial_cursor);
                    let archived = row_id(&inbox.account_id, &fell_core::ThreadId(selected));
                    let before = inbox.before_step();
                    let step = inbox.session.on_key(KeyId::Char('e'), rows);
                    inbox.apply_step(step, before, cx);
                    (archived, initial_cursor)
                })
            })
            .unwrap();
        for _ in 0..2 {
            futures::executor::block_on(stores["mail"].call(|_| ())).unwrap();
            app.run_until_parked();
        }
        let cursor = window
            .update(&mut app, |view, _, cx| {
                let inbox = view.active.read(cx);
                assert!(
                    inbox
                        .session
                        .threads
                        .iter()
                        .any(|row| row.id == initial_cursor)
                );
                let cursor = inbox.session.cursor_id.clone().unwrap();
                assert_ne!(cursor, initial_cursor);
                assert!(
                    view.all_inboxes
                        .as_ref()
                        .unwrap()
                        .read(cx)
                        .read_wanted
                        .is_some()
                );
                cursor
            })
            .unwrap();
        release_first.send(()).unwrap();
        futures::executor::block_on(first).unwrap();
        futures::executor::block_on(first_page_read).unwrap();
        app.run_until_parked();
        window
            .update(&mut app, |view, _, cx| {
                let merged = view.all_inboxes.as_ref().unwrap().read(cx);
                assert!(!merged.session.loading);
                assert!(merged.read_in_flight);
                assert_eq!(view.active(), view.views["mail"]);
            })
            .unwrap();
        release_follow_up.send(()).unwrap();
        futures::executor::block_on(follow_up).unwrap();
        settle_inbox_reads(&mut app, &stores);
        window
            .update(&mut app, |view, window, cx| {
                assert!(view.all_inboxes_active());
                let merged = view.active.read(cx);
                assert!(!merged.session.threads.iter().any(|row| row.id == archived));
                view.switch(TOGGLE_ALL_INBOXES, window, cx);
                assert_eq!(view.active(), view.views["mail"]);
                assert_eq!(
                    view.active.read(cx).session.cursor_id.as_deref(),
                    Some(cursor.as_str())
                );
            })
            .unwrap();
    }

    #[test]
    fn removing_the_entry_account_keeps_all_inboxes_with_two_survivors() {
        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let mut app = TestAppContext::single();
        let (registry, window, stores) = all_inboxes_fixture(&mut app, &["mail", "studio", "work"]);
        window
            .update(&mut app, |view, window, cx| {
                assert_eq!(view.active_id.as_deref(), Some("mail"));
                view.switch(ALL_INBOXES, window, cx);
            })
            .unwrap();
        settle_inbox_reads(&mut app, &stores);
        registry
            .remove(&mailbox::store_path().unwrap(), "mail", false)
            .unwrap();
        window
            .update(&mut app, |view, window, cx| {
                assert!(view.all_inboxes_active());
                view.reconcile(&registry, registry.load(), None, window, cx);
                assert!(view.all_inboxes_active());
                assert_eq!(view.active_id.as_deref(), Some("studio"));
                let merged = view.active.read(cx).all_inboxes.as_ref().unwrap();
                assert_eq!(merged.previous, "studio");
                assert_eq!(merged.members.len(), 2);
                assert!(!merged.members.contains_key("mail"));
                view.switch(TOGGLE_ALL_INBOXES, window, cx);
                assert_eq!(view.active(), view.views["studio"]);
            })
            .unwrap();
    }

    #[test]
    fn notification_edits_are_the_next_undo_from_all_inboxes() {
        use crate::notifications::{Action as Notification, Invoked, Receipt};
        use fell_core::{AccountId, FolderRole};

        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let mut app = TestAppContext::single();
        let (_, window, stores) = all_inboxes_fixture(&mut app, &["mail", "work"]);
        window
            .update(&mut app, |view, window, cx| {
                view.switch(ALL_INBOXES, window, cx)
            })
            .unwrap();
        settle_inbox_reads(&mut app, &stores);

        let account = AccountId("work".into());
        let inbox_folder = FolderRole::Inbox.default_name();
        let (row, message) = futures::executor::block_on(stores["work"].call({
            let account = account.clone();
            move |store| {
                store
                    .list_threads(&account)
                    .unwrap()
                    .into_iter()
                    .find_map(|row| {
                        store
                            .thread_messages(&account, &row.thread_id)
                            .unwrap()
                            .into_iter()
                            .find(|message| {
                                message.unread
                                    && message.folders.iter().any(|folder| folder == inbox_folder)
                            })
                            .map(|message| (row.thread_id, message.headers.message_id))
                    })
                    .unwrap()
            }
        }))
        .unwrap();
        let unread = || {
            let account = account.clone();
            let message = message.clone();
            futures::executor::block_on(stores["work"].call(move |store| {
                !store
                    .unread_inbox_messages(&account, &[message])
                    .unwrap()
                    .is_empty()
            }))
            .unwrap()
        };
        let notify = |action, app: &mut TestAppContext| {
            let owner = window
                .update(app, |view, _, _| {
                    assert!(view.all_inboxes_active());
                    view.views["work"].clone()
                })
                .unwrap();
            app.update(|cx| {
                gpui::AnyWindowHandle::from(window)
                    .update(cx, |_, window, cx| {
                        owner.update(cx, |inbox, cx| {
                            inbox.notification_action(
                                Invoked {
                                    action,
                                    messages: vec![message.clone()],
                                    subject: None,
                                    token: None,
                                    receipt: Receipt::fixture(),
                                },
                                window,
                                cx,
                            )
                        });
                    })
                    .unwrap();
            });
        };
        let undo = |app: &mut TestAppContext, text| {
            window
                .update(app, |view, _, cx| {
                    view.active.update(cx, |inbox, cx| inbox.apply_undo(cx));
                })
                .unwrap();
            settle_inbox_reads(app, &stores);
            window
                .update(app, |view, _, cx| {
                    assert_eq!(
                        view.active.read(cx).session.toast.as_ref().unwrap().text,
                        text
                    );
                })
                .unwrap();
        };
        window
            .update(&mut app, |view, _, cx| {
                let personal = view.views["mail"].read(cx);
                let older = personal.session.threads.first().unwrap();
                let id = super::super::all_inboxes::row_id(
                    &personal.account_id,
                    &fell_core::ThreadId(older.id.clone()),
                );
                view.active.update(cx, |inbox, cx| {
                    inbox.all_removal(vec![id], super::super::Removal::Archive, cx)
                });
            })
            .unwrap();
        settle_inbox_reads(&mut app, &stores);
        for (action, title) in [
            (Notification::Archive, "Moved back"),
            (Notification::Read, "Marked unread"),
        ] {
            notify(action, &mut app);
            settle_inbox_reads(&mut app, &stores);
            assert!(!unread());
            let archived = futures::executor::block_on(stores["work"].call({
                let account = account.clone();
                let row = row.clone();
                move |store| {
                    store
                        .folder_key_of(&account, inbox_folder, &row)
                        .unwrap()
                        .is_none()
                }
            }))
            .unwrap();
            assert_eq!(archived, matches!(action, Notification::Archive));
            undo(&mut app, title);
            assert!(unread());
        }
        undo(&mut app, "Moved back");
        undo(&mut app, "Nothing to undo in All inboxes");
    }

    #[test]
    fn mixed_undo_retries_the_store_that_stopped() {
        use super::super::{Removal, StoreClient, all_inboxes::owner_and_thread};

        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let mut app = TestAppContext::single();
        let (_, window, stores) = all_inboxes_fixture(&mut app, &["mail", "work"]);
        window
            .update(&mut app, |view, window, cx| {
                view.switch(ALL_INBOXES, window, cx)
            })
            .unwrap();
        settle_inbox_reads(&mut app, &stores);
        let ids = window
            .update(&mut app, |view, _, cx| {
                view.active.update(cx, |inbox, cx| {
                    let ids: Vec<_> = ["mail", "work"]
                        .into_iter()
                        .map(|id| {
                            inbox
                                .session
                                .threads
                                .iter()
                                .find(|row| owner_and_thread(&row.id).unwrap().0.as_str() == id)
                                .unwrap()
                                .id
                                .clone()
                        })
                        .collect();
                    inbox.all_removal(ids.clone(), Removal::Archive, cx);
                    ids
                })
            })
            .unwrap();
        settle_inbox_reads(&mut app, &stores);
        let (send, _events) = futures::channel::mpsc::unbounded();
        let (stopped, ready) =
            StoreClient::spawn(|| (fell_core::Store::open_in_memory().unwrap(), ()), send);
        futures::executor::block_on(ready).unwrap();
        stopped.stop().unwrap().join().unwrap();
        let visible = |index: usize| {
            let (account, thread) = owner_and_thread(&ids[index]).unwrap();
            futures::executor::block_on(stores[account.as_str()].call(move |store| {
                store
                    .folder_key_of(&account, "INBOX", &thread)
                    .unwrap()
                    .is_some()
            }))
            .unwrap()
        };
        assert!(!visible(0) && !visible(1));
        for (store, expected) in [
            (
                stopped,
                "Undid part of the change · A mailbox store stopped",
            ),
            (stores["work"].clone(), "Moved back"),
        ] {
            window
                .update(&mut app, |view, _, cx| {
                    view.views["work"].update(cx, |inbox, _| inbox.store = store);
                    view.active.update(cx, |inbox, cx| inbox.apply_undo(cx));
                })
                .unwrap();
            settle_inbox_reads(&mut app, &stores);
            window
                .update(&mut app, |view, _, cx| {
                    assert_eq!(
                        view.active.read(cx).session.toast.as_ref().unwrap().text,
                        expected
                    );
                })
                .unwrap();
            assert!(visible(0));
            assert_eq!(visible(1), expected == "Moved back");
        }
    }

    #[test]
    fn choosing_an_account_cancels_a_pending_all_inboxes_entry() {
        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let mut app = TestAppContext::single();
        let (_, window, stores) = all_inboxes_fixture(&mut app, &["mail", "work"]);
        settle_inbox_reads(&mut app, &stores);
        window
            .update(&mut app, |view, window, cx| {
                view.switch(ALL_INBOXES, window, cx);
                assert!(view.pending_all_inboxes.is_some());
                view.switch("work", window, cx);
                assert!(view.pending_all_inboxes.is_none());
            })
            .unwrap();
        settle_inbox_reads(&mut app, &stores);
        window
            .update(&mut app, |view, _, _| {
                assert!(!view.all_inboxes_active());
                assert_eq!(view.active(), view.views["work"].clone());
            })
            .unwrap();
    }

    #[test]
    fn merged_undo_waits_behind_a_newer_action_on_its_account() {
        use super::super::{Removal, all_inboxes::owner_and_thread};

        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let mut app = TestAppContext::single();
        let (_, window, stores) = all_inboxes_fixture(&mut app, &["mail", "work"]);
        window
            .update(&mut app, |view, window, cx| {
                view.switch(ALL_INBOXES, window, cx)
            })
            .unwrap();
        settle_inbox_reads(&mut app, &stores);
        let row_of = |app: &mut TestAppContext, account: &str| {
            window
                .update(app, |view, _, cx| {
                    view.active
                        .read(cx)
                        .session
                        .threads
                        .iter()
                        .find(|row| owner_and_thread(&row.id).unwrap().0.as_str() == account)
                        .unwrap()
                        .id
                        .clone()
                })
                .unwrap()
        };
        let mut ids = Vec::new();
        for account in ["mail", "work"] {
            let id = row_of(&mut app, account);
            window
                .update(&mut app, |view, _, cx| {
                    view.active.update(cx, |inbox, cx| {
                        inbox.all_removal(vec![id.clone()], Removal::Archive, cx)
                    });
                })
                .unwrap();
            settle_inbox_reads(&mut app, &stores);
            ids.push(id);
        }
        let visible = |index: usize| {
            let (account, thread) = owner_and_thread(&ids[index]).unwrap();
            futures::executor::block_on(stores[account.as_str()].call(move |store| {
                store
                    .folder_key_of(&account, "INBOX", &thread)
                    .unwrap()
                    .is_some()
            }))
            .unwrap()
        };
        let (work, _) = owner_and_thread(&ids[1]).unwrap();
        futures::executor::block_on(stores["work"].call({
            let work = work.clone();
            move |store| {
                let newer = store
                    .list_threads(&work)
                    .unwrap()
                    .into_iter()
                    .map(|summary| summary.thread_id)
                    .find(|thread| {
                        store
                            .folder_key_of(&work, "INBOX", thread)
                            .unwrap()
                            .is_some()
                    })
                    .expect("another work inbox thread");
                store.archive_thread(&work, &newer, "INBOX").unwrap();
            }
        }))
        .unwrap();
        let undo = |app: &mut TestAppContext, text: &str| {
            window
                .update(app, |view, _, cx| {
                    view.active.update(cx, |inbox, cx| inbox.apply_undo(cx));
                })
                .unwrap();
            settle_inbox_reads(app, &stores);
            window
                .update(app, |view, _, cx| {
                    assert_eq!(
                        view.active.read(cx).session.toast.as_ref().unwrap().text,
                        text
                    );
                })
                .unwrap();
        };
        // The work archive stays on top while a newer work change is open,
        // and the older mail batch is left alone.
        for _ in 0..2 {
            undo(
                &mut app,
                "Couldn't undo · A newer mailbox action is available to undo",
            );
            assert!(!visible(0) && !visible(1));
        }
        futures::executor::block_on(stores["work"].call(move |store| {
            store.undo(&work).unwrap();
        }))
        .unwrap();
        undo(&mut app, "Moved back");
        assert!(!visible(0) && visible(1));
        undo(&mut app, "Moved back");
        assert!(visible(0) && visible(1));
    }

    #[test]
    fn merged_undo_follows_a_reopened_account_and_skips_a_removed_one() {
        use super::super::{Removal, all_inboxes::owner_and_thread};

        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let mut app = TestAppContext::single();
        let (registry, window, mut stores) =
            all_inboxes_fixture(&mut app, &["mail", "studio", "work"]);
        let old = window
            .update(&mut app, |view, window, cx| {
                view.switch(ALL_INBOXES, window, cx);
                view.views["work"].clone()
            })
            .unwrap();
        settle_inbox_reads(&mut app, &stores);
        let archive = |app: &mut TestAppContext, stores: &HashMap<_, _>, account| {
            let id = window
                .update(app, |view, _, cx| {
                    view.active.update(cx, |inbox, cx| {
                        let id = inbox
                            .session
                            .threads
                            .iter()
                            .find(|row| owner_and_thread(&row.id).unwrap().0.as_str() == account)
                            .unwrap()
                            .id
                            .clone();
                        inbox.all_removal(vec![id.clone()], Removal::Archive, cx);
                        id
                    })
                })
                .unwrap();
            settle_inbox_reads(app, stores);
            id
        };
        let visible = |stores: &HashMap<String, super::super::StoreClient>, id: &str| {
            let (account, thread) = owner_and_thread(id).unwrap();
            futures::executor::block_on(stores[account.as_str()].call(move |store| {
                store
                    .folder_key_of(&account, "INBOX", &thread)
                    .unwrap()
                    .is_some()
            }))
            .unwrap()
        };
        let undo = |app: &mut TestAppContext, stores: &HashMap<_, _>| {
            window
                .update(app, |view, _, cx| {
                    assert!(view.all_inboxes_active());
                    view.active.update(cx, |inbox, cx| inbox.apply_undo(cx));
                })
                .unwrap();
            settle_inbox_reads(app, stores);
        };

        let mail = archive(&mut app, &stores, "mail");
        let work = archive(&mut app, &stores, "work");
        assert!(!visible(&stores, &mail) && !visible(&stores, &work));
        write_account(&registry, "work", "name = 'Reopened work'");
        window
            .update(&mut app, |view, window, cx| {
                view.reconcile(&registry, registry.load(), None, window, cx);
                assert!(old.read(cx).retired);
                // Undo during the restart keeps the entry for the new store.
                view.active.update(cx, |inbox, cx| inbox.apply_undo(cx));
            })
            .unwrap();
        app.run_until_parked();
        let reopened = window
            .update(&mut app, |view, _, cx| {
                let next = &view.views["work"];
                assert_ne!(next, &old);
                next.read(cx).store.clone()
            })
            .unwrap();
        stores.insert("work".into(), reopened);
        undo(&mut app, &stores);
        assert!(visible(&stores, &work));
        assert!(!visible(&stores, &mail));

        archive(&mut app, &stores, "work");
        registry
            .remove(&mailbox::store_path().unwrap(), "work", false)
            .unwrap();
        window
            .update(&mut app, |view, window, cx| {
                view.reconcile(&registry, registry.load(), None, window, cx);
            })
            .unwrap();
        stores.remove("work");
        undo(&mut app, &stores);
        assert!(visible(&stores, &mail));
    }

    #[test]
    fn merged_read_keeps_other_rows_when_a_mailbox_is_unavailable() {
        use super::super::{StoreClient, all_inboxes::owner_and_thread};

        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let mut app = TestAppContext::single();
        let (_, window, stores) = all_inboxes_fixture(&mut app, &["mail", "work"]);
        let (send, _events) = futures::channel::mpsc::unbounded();
        let (stopped, ready) =
            StoreClient::spawn(|| (fell_core::Store::open_in_memory().unwrap(), ()), send);
        futures::executor::block_on(ready).unwrap();
        stopped.stop().unwrap().join().unwrap();
        for failure in [true, false] {
            window
                .update(&mut app, |view, window, cx| {
                    view.views["work"].update(cx, |inbox, _| {
                        inbox.session.sync = if failure {
                            SyncKind::StoreError
                        } else {
                            SyncKind::LocalOffline
                        };
                        if failure {
                            inbox.session.account_name.clear();
                            inbox.session.account_email.clear();
                        } else {
                            inbox.session.account_name = "work".into();
                            inbox.session.account_email = "work@example.test".into();
                            inbox.store = stopped.clone();
                        }
                    });
                    if view.all_inboxes_active() {
                        view.active.update(cx, |inbox, cx| {
                            inbox.request_threads(ReadIntent::default(), cx);
                        });
                    } else {
                        view.switch(ALL_INBOXES, window, cx);
                    }
                })
                .unwrap();
            settle_inbox_reads(&mut app, &stores);
            window
                .update(&mut app, |view, _, cx| {
                    assert!(view.all_inboxes_active());
                    let session = &view.active.read(cx).session;
                    assert!(!session.threads.is_empty());
                    assert!(
                        session
                            .threads
                            .iter()
                            .all(|row| { owner_and_thread(&row.id).unwrap().0.as_str() == "mail" }),
                        "merged page kept unavailable rows with StoreError={failure}"
                    );
                    let notice = session.status_notice().unwrap();
                    assert_eq!(notice.text, "Inbox unavailable · work");
                    assert!(notice.hint.is_none());
                })
                .unwrap();
        }
        window
            .update(&mut app, |view, _, cx| {
                view.views["work"].update(cx, |inbox, _| inbox.store = stores["work"].clone());
                view.active.update(cx, |inbox, cx| {
                    inbox.request_threads(ReadIntent::default(), cx);
                });
            })
            .unwrap();
        settle_inbox_reads(&mut app, &stores);
        window
            .update(&mut app, |view, _, cx| {
                let session = &view.active.read(cx).session;
                assert!(
                    session
                        .threads
                        .iter()
                        .any(|row| { owner_and_thread(&row.id).unwrap().0.as_str() == "work" })
                );
                assert!(session.all_inboxes_read_notice.is_none());
            })
            .unwrap();
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum LabelLookup {
        Labelled,
        Unlabelled,
        Missing,
    }

    #[test]
    fn merged_label_picker_keeps_marks_and_targets_when_one_store_stops() {
        check_merged_label_lookup(LabelLookup::Labelled, false);
    }

    #[test]
    fn merged_label_picker_can_label_unlabelled_mail_when_one_store_stops() {
        check_merged_label_lookup(LabelLookup::Unlabelled, false);
    }

    #[test]
    fn merged_label_picker_distinguishes_an_empty_read_from_total_failure() {
        check_merged_label_lookup(LabelLookup::Missing, false);
    }

    #[test]
    fn merged_label_picker_requires_a_fresh_confirm_after_a_partial_read() {
        check_merged_label_lookup(LabelLookup::Labelled, true);
    }

    fn check_merged_label_lookup(lookup: LabelLookup, early_enter: bool) {
        use super::super::{StoreClient, all_inboxes::owner_and_thread};
        use fell_core::{AccountId, LabelChange, Store, ThreadId};

        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let mut app = TestAppContext::single();
        let (_, window, stores) = all_inboxes_fixture(&mut app, &["mail", "work"]);
        let (send, _events) = futures::channel::mpsc::unbounded();
        let (stopped, ready) = StoreClient::spawn(|| (Store::open_in_memory().unwrap(), ()), send);
        futures::executor::block_on(ready).unwrap();
        stopped.stop().unwrap().join().unwrap();

        let mail = AccountId("mail".into());
        let thread = window
            .update(&mut app, |view, window, cx| {
                let thread = view.views["mail"]
                    .read(cx)
                    .session
                    .cursor_id
                    .clone()
                    .unwrap();
                view.switch(ALL_INBOXES, window, cx);
                ThreadId(thread)
            })
            .unwrap();
        if lookup == LabelLookup::Labelled {
            let account = mail.clone();
            let thread = thread.clone();
            futures::executor::block_on(stores["mail"].call(move |store| {
                store
                    .label_threads(&account, &[thread], LabelChange::Add("Follow up".into()))
                    .unwrap();
            }))
            .unwrap();
        }
        let selected = row_id(&mail, &thread);
        settle_inbox_reads(&mut app, &stores);
        window
            .update(&mut app, |view, _, cx| {
                view.views["work"].update(cx, |inbox, _| inbox.store = stopped);
                view.active.update(cx, |inbox, cx| {
                    inbox.session.set_labels(vec!["Follow up".into()]);
                    let other = inbox
                        .session
                        .threads
                        .iter()
                        .find(|row| owner_and_thread(&row.id).unwrap().0.as_str() == "work")
                        .unwrap();
                    inbox
                        .session
                        .picked
                        .insert(other.id.clone(), other.subject.clone());
                    let target = if lookup == LabelLookup::Missing {
                        // The marked thread went away after the list was read.
                        row_id(&mail, &ThreadId("missing thread".into()))
                    } else {
                        selected.clone()
                    };
                    inbox.session.picked.insert(target, "Selected mail".into());
                    let before = inbox.before_step();
                    let step = inbox.session.perform(Action::Label, 10);
                    inbox.apply_step(step, before, cx);
                    if early_enter {
                        assert_eq!(inbox.session.visible_overlay(), Overlay::None);
                        let before = inbox.before_step();
                        let step = inbox.session.on_key(KeyId::Enter, 10);
                        assert!(step.labels.is_none());
                        inbox.apply_step(step, before, cx);
                    }
                });
            })
            .unwrap();
        settle_inbox_reads(&mut app, &stores);
        window
            .update(&mut app, |view, _, cx| {
                view.active.update(cx, |inbox, cx| {
                    if early_enter {
                        assert!(
                            inbox.session.label_picker_active(),
                            "the queued choice was applied before the partial scope was shown"
                        );
                    }
                    let notice = inbox.session.status_notice().unwrap();
                    assert_eq!(notice.text, "Labels unavailable · work");
                    assert_eq!(notice.alert, lookup == LabelLookup::Missing);
                    if lookup == LabelLookup::Missing {
                        assert!(!inbox.session.label_picker_active());
                        return;
                    }
                    assert!(inbox.session.label_picker_active());
                    inbox.session.clear_toast();
                    assert_eq!(
                        inbox.session.folder_target().as_deref(),
                        Some("1 of 2 · work unavailable")
                    );
                    let choices = inbox.session.picker_choices();
                    let choice = choices
                        .iter()
                        .find(|choice| choice.name == "Follow up")
                        .unwrap();
                    let labelled = lookup == LabelLookup::Labelled;
                    assert_eq!(choice.mark, labelled.then_some("✓"));
                    let before = inbox.before_step();
                    let step = inbox.session.confirm_folder();
                    let edit = step.labels.as_ref().unwrap();
                    assert_eq!(edit.ids, [selected]);
                    assert_eq!(edit.add, !labelled);
                    inbox.apply_step(step, before, cx);
                });
            })
            .unwrap();
        if lookup != LabelLookup::Missing {
            settle_inbox_reads(&mut app, &stores);
            let has_label = futures::executor::block_on(stores["mail"].call(move |store| {
                store
                    .thread_labels(&mail, std::slice::from_ref(&thread.0))
                    .unwrap()[&thread.0]
                    .labels
                    .contains("Follow up")
            }))
            .unwrap();
            assert_eq!(has_label, lookup == LabelLookup::Unlabelled);
        }
    }

    #[test]
    fn all_inboxes_move_holds_the_reader_through_picker_exit() {
        check_merged_move_undo(|exit| exit - motion::QUICK / 2);
    }

    #[test]
    fn all_inboxes_move_undo_keeps_the_painted_rows_when_the_slide_interrupts() {
        check_merged_move_undo(|exit| exit + motion::SLIDE / 4);
    }

    fn check_merged_move_undo(interrupt_at: fn(Instant) -> Instant) {
        use super::super::{ROW_PX, ReadIntent, all_inboxes::owner_and_thread};
        use gpui::{px, size};

        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let mut app = TestAppContext::single();
        let (_, window, stores) = all_inboxes_fixture(&mut app, &["mail", "work"]);
        app.simulate_window_resize(window.into(), size(px(1200.), px(780.)));
        window
            .update(&mut app, |view, window, cx| {
                view.switch(ALL_INBOXES, window, cx)
            })
            .unwrap();
        settle_inbox_reads(&mut app, &stores);

        let rows = window
            .update(&mut app, |view, _, cx| {
                view.active.update(cx, |inbox, cx| {
                    let list = &inbox.session.threads;
                    let mail = list
                        .iter()
                        .find(|row| row.account_label.as_deref() == Some("mail"))
                        .unwrap();
                    let (_, thread) = owner_and_thread(&mail.id).unwrap();
                    let work_id = row_id(&fell_core::AccountId("work".into()), &thread);
                    let work = list.iter().find(|row| row.id == work_id).unwrap();
                    let survivor = list
                        .iter()
                        .find(|row| {
                            row.account_label.as_deref() == Some("work") && row.id != work_id
                        })
                        .unwrap();
                    let rows = [mail.clone(), work.clone(), survivor.clone()];
                    assert!(inbox.session.select_if_present(&rows[0].id));
                    inbox.request_messages(true, cx);
                    rows
                })
            })
            .unwrap();
        settle_inbox_reads(&mut app, &stores);

        let [first, second, survivor] = rows.each_ref().map(|row| row.id.clone());
        let landing = rows[..2]
            .iter()
            .map(super::super::row_key)
            .min()
            .unwrap()
            .thread_id;
        let other = if landing.as_str() == first {
            &second
        } else {
            &first
        };
        let key = |inbox: &mut super::super::Inbox, key, cx: &mut Context<super::super::Inbox>| {
            let before = inbox.before_step();
            let step = inbox.session.on_key(key, 10);
            inbox.apply_step(step, before, cx);
        };
        window
            .update(&mut app, |view, _, cx| {
                view.active.update(cx, |inbox, cx| {
                    inbox.motion.motion = motion::Motion::new(true);
                    inbox.session.set_page(rows.to_vec(), false, false, 0);
                    assert!(inbox.session.select_if_present(&first));
                    inbox.set_list_offset(0.);
                    for row in &rows[..2] {
                        inbox
                            .session
                            .picked
                            .insert(row.id.clone(), row.subject.clone());
                    }
                    key(inbox, KeyId::Char('m'), cx);
                    for ch in "archive".chars() {
                        key(inbox, KeyId::Char(ch), cx);
                    }
                    assert_eq!(inbox.session.picker_choices()[0].title, "Archive");
                });
            })
            .unwrap();
        app.update(|cx| {
            gpui::AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        });

        let (entered, wait) = std::sync::mpsc::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let held = stores["work"].call(move |_| {
            entered.send(()).unwrap();
            let _ = blocked.recv();
        });
        wait.recv_timeout(Duration::from_secs(5)).unwrap();

        window
            .update(&mut app, |view, _, cx| {
                view.active.update(cx, |inbox, cx| {
                    assert_eq!(inbox.open_thread.as_deref(), Some(first.as_str()));
                    inbox.session.set_page(Vec::from(rows), false, false, 0);
                    inbox.motion.clock.idle();
                    inbox
                        .motion
                        .clock
                        .now_at(Instant::now() - Duration::from_secs(1));
                    key(inbox, KeyId::Enter, cx);
                    assert_eq!(inbox.session.cursor_id.as_deref(), Some(survivor.as_str()));
                    assert_eq!(inbox.account_id.as_str(), "work");
                    let exit = inbox.motion.move_picker_exit_end().unwrap();
                    let during_exit = exit - motion::QUICK / 2;
                    let held_reader = inbox.picker_reader.as_ref().unwrap();
                    assert_eq!(held_reader.thread, first);
                    assert!(!held_reader.messages.is_empty());
                    let waiting = inbox.waiting_all_reader.as_ref().unwrap();
                    assert!(std::rc::Rc::ptr_eq(held_reader, &waiting.snapshot));
                    let dim = waiting.dim.unwrap();
                    assert_eq!(dim.linear(during_exit), 0.);
                    assert_eq!(dim.linear(exit), 0.);
                    assert!(dim.linear(exit + motion::QUICK / 2) > 0.);
                    let shift = inbox.motion.list.as_mut().unwrap();
                    assert!(shift.holding(during_exit));
                    assert_eq!(
                        shift.batch_row(&survivor, 0., false, during_exit).dy,
                        2. * ROW_PX
                    );
                    assert!(!shift.holding(exit));

                    let painted = interrupt_at(exit);
                    if painted >= exit {
                        shift.begin_frame(exit);
                        let offset = shift.batch_row(&survivor, 0., false, painted).dy;
                        assert!(offset > 0. && offset < 2. * ROW_PX);
                    }
                    inbox.motion.clock.idle();
                    inbox.frame_now = inbox.motion.clock.frame(painted);
                    key(inbox, KeyId::Char('u'), cx);
                    assert!(inbox.undo_in_progress());
                    let shift = inbox.motion.list.as_ref().unwrap();
                    assert!(shift.is_paused());
                    assert_eq!(shift.paint_time(painted + motion::SLIDE), painted);
                    assert_eq!(inbox.session.status_notice().unwrap().text, "Undoing…");
                    inbox.request_threads(ReadIntent::default(), cx);
                    assert!(inbox.read_wanted.is_some());
                    // Keep the completed undo's intent visible before allowing its next page.
                    assert!(!inbox.read_in_flight);
                    inbox.read_in_flight = true;
                });
            })
            .unwrap();

        release.send(()).unwrap();
        futures::executor::block_on(held).unwrap();
        settle_inbox_reads(&mut app, &stores);
        settle_inbox_reads(&mut app, &stores);
        window
            .update(&mut app, |view, _, cx| {
                view.active.update(cx, |inbox, cx| {
                    assert!(!inbox.undo_in_progress());
                    let intent = inbox.read_wanted.take().unwrap();
                    assert_eq!(intent.select.as_ref().unwrap().thread_id, landing);
                    assert_eq!(intent.restored.len(), 2);
                    assert!(intent.restored.iter().any(|id| id.as_str() == first));
                    assert!(intent.restored.iter().any(|id| id.as_str() == second));
                    assert!(inbox.motion.list.as_ref().unwrap().is_paused());
                    inbox.read_in_flight = false;
                    inbox.request_threads(intent, cx);
                });
            })
            .unwrap();
        settle_inbox_reads(&mut app, &stores);
        window
            .update(&mut app, |view, _, cx| {
                let inbox = view.active.read(cx);
                assert!(!inbox.undo_in_progress());
                assert_eq!(inbox.session.cursor_id.as_deref(), Some(landing.as_str()));
                assert!(inbox.session.threads.iter().any(|row| &row.id == other));
                assert!(
                    inbox
                        .motion
                        .list
                        .as_ref()
                        .is_none_or(|shift| !shift.is_paused())
                );
            })
            .unwrap();
    }

    #[test]
    fn all_inboxes_move_lists_unshared_folders_without_selecting_them() {
        use crate::keymap::KeyId;

        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let mut app = TestAppContext::single();
        let (_, window, stores) = all_inboxes_fixture(&mut app, &["mail", "work"]);
        window
            .update(&mut app, |view, window, cx| {
                view.switch(ALL_INBOXES, window, cx)
            })
            .unwrap();
        settle_inbox_reads(&mut app, &stores);
        window
            .update(&mut app, |view, _, cx| {
                for (id, folder, shared) in [
                    ("mail", "Receipts", "Shared"),
                    ("work", "Clients", "shared"),
                ] {
                    view.views[id].update(cx, |inbox, _| {
                        inbox.session.folders = vec![folder.into(), shared.into()]
                    });
                }
                view.active.update(cx, |inbox, cx| {
                    use super::super::all_inboxes::owner_and_thread;
                    for account in ["mail", "work"] {
                        let row = inbox
                            .session
                            .threads
                            .iter()
                            .find(|row| owner_and_thread(&row.id).unwrap().0.as_str() == account)
                            .unwrap();
                        inbox
                            .session
                            .picked
                            .insert(row.id.clone(), row.subject.clone());
                    }
                    let before = inbox.before_step();
                    let step = inbox.session.perform(Action::Move, 10);
                    inbox.apply_step(step, before, cx);
                    let choices = inbox.session.picker_choices();
                    assert!(
                        choices
                            .iter()
                            .any(|choice| choice.title == "Shared" && !choice.unavailable)
                    );
                    assert!(choices.iter().any(|choice| choice.title == "Receipts"
                        && choice.unavailable
                        && choice.detail.as_deref() == Some("only in mail")));
                    inbox.session.on_key(KeyId::Up, 10);
                    assert!(!choices[inbox.session.folder_index].unavailable);
                    for key in "lient".chars() {
                        inbox.session.on_key(KeyId::Char(key), 10);
                    }
                    let choices = inbox.session.picker_choices();
                    assert_eq!(choices.len(), 1);
                    assert_eq!(choices[0].title, "Clients");
                    assert_eq!(choices[0].detail.as_deref(), Some("only in work"));
                    assert!(inbox.session.confirm_folder().move_edit.is_none());
                    assert_eq!(
                        inbox.session.status_notice().unwrap().text,
                        "Clients is only in work · select mail from there"
                    );
                    assert_eq!(inbox.session.overlay, Overlay::Folders);
                    assert_eq!(inbox.session.picked.len(), 2);
                })
            })
            .unwrap();
    }

    #[test]
    fn switching_restores_each_accounts_folder_selection_search_and_reader() {
        let Some(_temp) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let registry = Registry::resolve().unwrap();
        std::fs::create_dir_all(registry.directory()).unwrap();
        write_account(&registry, "mail", "trust_verified_sender_header = true");
        write_account(&registry, "work", "");

        let mut app = TestAppContext::single();
        let window = app.add_window(|window, cx| {
            AccountWindow::new(mailbox::startup(), false, None, window, cx)
        });
        let stores = window
            .update(&mut app, |view, _, cx| {
                view.views
                    .values()
                    .map(|inbox| inbox.read(cx).store.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap();
        for store in stores {
            futures::executor::block_on(store.call(|_| ())).unwrap();
        }
        app.run_until_parked();

        let sender = "dispatch@example.test";
        app.update(|cx| {
            window
                .update(cx, |view, window, cx| {
                    let personal = view.active();
                    personal.update(cx, |inbox, _| {
                        assert!(inbox.web_mail.trusted_delivery);
                        inbox
                            .web_mail
                            .preferences
                            .insert(sender.into(), (Some(false), true));
                        inbox.session.folder = "Sent".into();
                        inbox.session.on_key(KeyId::Char('/'), 10);
                        inbox.session.on_key(KeyId::Char('x'), 10);
                        inbox.session.on_key(KeyId::Char('g'), 10);
                        inbox.session.on_key(KeyId::Enter, 10);
                        inbox.session.cursor_id = Some("personal-thread".into());
                        assert_eq!(inbox.session.search.as_ref().unwrap().query, "xg");
                        inbox.session.on_key(KeyId::Char('g'), 10);
                        inbox.session.on_key(KeyId::Char('A'), 10);
                        inbox.session.on_key(KeyId::Char('w'), 10);
                        assert_eq!(
                            inbox.session.confirm_folder().switch_account.as_deref(),
                            Some("work")
                        );
                    });
                    view.switch("work", window, cx);
                    let work = view.active();
                    assert_ne!(personal, work);
                    work.update(cx, |inbox, _| {
                        assert!(!inbox.web_mail.trusted_delivery);
                        assert!(!inbox.web_mail.preferences.contains_key(sender));
                        inbox
                            .web_mail
                            .preferences
                            .insert(sender.into(), (Some(true), false));
                        assert!(inbox.session.search.is_none());
                        inbox.session.folder = "Drafts".into();
                        inbox.session.cursor_id = Some("work-thread".into());
                        inbox.session.on_key(KeyId::Space, 10);
                        inbox.session.on_key(KeyId::Char('A'), 10);
                        inbox.session.on_key(KeyId::Char('m'), 10);
                        assert_eq!(
                            inbox.session.confirm_folder().switch_account.as_deref(),
                            Some("mail")
                        );
                    });
                    view.switch("mail", window, cx);
                    let personal = view.active();
                    let personal = personal.read(cx);
                    assert_eq!(personal.web_mail.preferences[sender], (Some(false), true));
                    let session = &personal.session;
                    assert_eq!(session.folder, "Sent");
                    assert_eq!(session.cursor_id.as_deref(), Some("personal-thread"));
                    assert_eq!(session.search.as_ref().unwrap().query, "xg");
                    view.switch("work", window, cx);
                    let work = view.active();
                    assert_eq!(
                        work.read(cx).web_mail.preferences[sender],
                        (Some(true), false)
                    );
                    assert_eq!(work.read(cx).session.folder, "Drafts");
                    assert_eq!(
                        work.read(cx).session.cursor_id.as_deref(),
                        Some("work-thread")
                    );
                })
                .unwrap();
        });
    }
}
