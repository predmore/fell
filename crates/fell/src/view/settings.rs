use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fell_core::embed::{
    LocalEmbedder, MINILM_L6_V2_INT8, ModelError, default_models_dir, load_local_embedder,
    model_dir, remove_model,
};
use fell_core::{AccountConfig, Identity};
use futures::channel::mpsc;
use futures::{FutureExt, StreamExt};
use gpui::{
    Bounds, Context, FontWeight, InteractiveElement, MouseButton, ParentElement, ScrollHandle,
    StatefulInteractiveElement, Styled, TitlebarOptions, Window, WindowOptions, div, prelude::*,
    px, rgb,
};

mod ai;

use super::{FontOpt, Inbox};
use crate::agent_config::{self, Choice, Config, Problem};
use crate::keymap::KeyId;
use crate::model::Overlay;
use crate::model::settings::{self as nav, Availability, Page, Request, Row, Section};
use crate::motion::{self, CrossFade, Glide, Motion, Transition};
use crate::onboarding::SetupTarget;
use crate::settings::{self, Edit, Snapshot, Values};
use crate::ui_scale::space;
use crate::{embeddings, mailbox, theme};

const MODEL: fell_core::embed::LocalModel = MINILM_L6_V2_INT8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ModelStatus {
    #[default]
    Checking,
    Missing,
    Installed,
    NeedsRepair,
    Unavailable,
    Installing,
    Removing,
}

impl ModelStatus {
    fn read(root: &Path) -> Self {
        match load_local_embedder(&MODEL, Some(root)) {
            LocalEmbedder::Model(_) => Self::Installed,
            LocalEmbedder::Placeholder(ModelError::Missing)
                if !model_dir(&MODEL, root).exists() =>
            {
                Self::Missing
            }
            LocalEmbedder::Placeholder(_) | LocalEmbedder::Unavailable(_) => Self::NeedsRepair,
        }
    }

    fn busy(self) -> bool {
        matches!(self, Self::Installing | Self::Removing)
    }

    fn status(self) -> (&'static str, &'static str) {
        match self {
            Self::Checking => ("Checking model files…", "Search can always match keywords."),
            Self::Missing => ("Keyword search", "Finds mail by the words it contains."),
            Self::Installed => (
                "Model installed",
                "Ready for meaning-based search when Fell opens the mailbox.",
            ),
            Self::NeedsRepair => (
                "Model needs repair",
                "Search matches keywords until a usable model is installed.",
            ),
            Self::Unavailable => (
                "Data directory unavailable",
                "Set XDG_DATA_HOME or FELL_MODEL_DIR to manage the model.",
            ),
            Self::Installing => (
                "Downloading model…",
                "Fell verifies each file against its pinned checksum.",
            ),
            Self::Removing => (
                "Removing model…",
                "Mail and the keyword index stay available.",
            ),
        }
    }
}

pub(super) struct View {
    snapshot: Snapshot,
    edits: Option<mpsc::UnboundedSender<ConfigRequest>>,
    harnesses: Option<HarnessSettings>,
    harness_notice_generation: Option<u64>,
    harness_fade: Option<(String, Option<&'static str>, CrossFade)>,
    scroll: ScrollHandle,
    scroll_glide: Option<Glide>,
    fade: Option<(Snapshot, CrossFade)>,
    notice_generation: Option<u64>,
    reveal_index_selection: bool,
    selection: Option<(Page, usize)>,
    chevrons: Option<Transition>,
    page: Option<Page>,
    page_fade: Option<Transition>,
    accounts: Vec<AccountRow>,
    saving_write_back: bool,
    held_actions: Option<(PathBuf, bool, Option<Glide>)>,
    removal: Option<AccountRow>,
    identities: Vec<Identity>,
    identity_read: Option<gpui::Task<()>>,
    identity_candidates: Option<Result<Vec<IdentityCandidate>, String>>,
    importing_identities: bool,
    setup: Option<gpui::AnyWindowHandle>,
    /// A setup window is opening; GPUI 0.3 opens windows asynchronously.
    setup_opening: bool,
    model_root: Option<PathBuf>,
    model: ModelStatus,
    model_generation: u64,
    model_notice: Option<(String, bool)>,
    ai: ai::AiState,
}

#[derive(Clone, Copy)]
enum ConfigRequest {
    Preference(Edit),
    CycleHarness { backwards: bool },
    CheckHarnesses,
}

#[derive(PartialEq, Eq)]
struct HarnessSettings {
    config: Result<Config, Problem>,
    choices: Vec<Choice>,
}

impl HarnessSettings {
    fn read(path: Option<&Path>) -> Self {
        let config = path.map_or_else(|| Ok(Config::default()), agent_config::read);
        let choices = config
            .as_ref()
            .map_or_else(|_| Vec::new(), agent_config::choices);
        Self { config, choices }
    }

    fn display(&self) -> (&str, Option<&'static str>) {
        // An unreadable file reads as an error (dim, with a detail line), not
        // as a working choice; the notice names the line to fix.
        let Ok(config) = &self.config else {
            return ("agents.toml", Some("has an error"));
        };
        let choice = config
            .selected()
            .and_then(|id| self.choices.iter().find(|choice| choice.id == id));
        choice.map_or(("None selected", None), |choice| {
            let detail = match (choice.installed, choice.custom) {
                (true, _) => None,
                (false, true) => Some("not executable"),
                (false, false) => Some("not installed"),
            };
            (choice.label.as_str(), detail)
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AccountRow {
    id: String,
    path: PathBuf,
    file_identity: Option<fell_core::accounts::FileIdentity>,
    name: String,
    email: Option<String>,
    status: String,
    link_damaged: bool,
    alert: bool,
    active: bool,
    removing: bool,
    disconnected: bool,
    held_changes: usize,
    write_back: bool,
    kind: crate::model::settings::AccountRemovalKind,
}

pub(super) struct FrozenAccounts {
    rows: Vec<AccountRow>,
    scroll: ScrollHandle,
}

pub(super) fn selected_account_path<'a>(
    catalog: &'a fell_core::accounts::Accounts,
    path: &Path,
    usable: impl Fn(&fell_core::AccountConfig) -> bool,
) -> Option<&'a Path> {
    let mut paths: Vec<_> = catalog
        .entries
        .iter()
        .map(|entry| entry.path.as_path())
        .filter(|path| path.file_stem().is_some())
        .chain(
            catalog
                .interrupted
                .iter()
                .map(|pending| pending.path.as_path()),
        )
        .collect();
    paths.sort_unstable();
    paths.dedup();
    let index = paths.partition_point(|candidate| *candidate < path);
    paths[index..]
        .iter()
        .chain(paths[..index].iter().rev())
        .copied()
        .find(|path| {
            catalog.entries.iter().any(|entry| {
                entry.path == *path
                    && entry.config.as_ref().is_ok_and(|config| {
                        catalog
                            .interrupted
                            .iter()
                            .all(|pending| pending.id != config.id)
                            && usable(config)
                    })
            })
        })
}

fn account_index<'a>(
    mut paths: impl ExactSizeIterator<Item = &'a Path>,
    index: usize,
    path: &Path,
) -> Option<usize> {
    let last = paths.len().checked_sub(1)?;
    Some(
        paths
            .position(|candidate| candidate == path)
            .unwrap_or(index.min(last)),
    )
}

pub(super) enum CardMode<'a> {
    Live,
    Leaving,
    AccountSwitch(&'a FrozenAccounts),
}

impl AccountRow {
    fn can_edit_connection(&self) -> bool {
        !self.removing
            && !self.disconnected
            && self.kind == crate::model::settings::AccountRemovalKind::Account
    }

    fn can_remove(&self) -> bool {
        !self.removing
            && (self.kind != crate::model::settings::AccountRemovalKind::BrokenFile
                || self.file_identity.is_some())
    }
}

struct IdentityCandidate {
    address: String,
    selected: bool,
}

impl View {
    pub fn new(snapshot: Snapshot, account: Option<&AccountConfig>) -> Self {
        let model_root = default_models_dir();
        let model = model_root
            .as_deref()
            .map_or(ModelStatus::Unavailable, |root| {
                if model_dir(&MODEL, root).symlink_metadata().is_ok() {
                    ModelStatus::Checking
                } else {
                    ModelStatus::Missing
                }
            });
        Self {
            snapshot,
            edits: None,
            harnesses: None,
            harness_notice_generation: None,
            harness_fade: None,
            scroll: ScrollHandle::new(),
            scroll_glide: None,
            fade: None,
            notice_generation: None,
            reveal_index_selection: false,
            selection: None,
            chevrons: None,
            page: None,
            page_fade: None,
            accounts: Vec::new(),
            saving_write_back: false,
            held_actions: None,
            removal: None,
            identities: account
                .map(AccountConfig::compose_identities)
                .unwrap_or_default(),
            identity_read: None,
            identity_candidates: None,
            importing_identities: false,
            setup: None,
            setup_opening: false,
            model_root,
            model,
            model_generation: 0,
            model_notice: None,
            ai: ai::AiState::default(),
        }
    }

    pub fn set_accounts(
        &mut self,
        catalog: &fell_core::accounts::Accounts,
        active: Option<&str>,
        statuses: &std::collections::HashMap<String, (String, bool, usize)>,
        removing: impl Fn(&str) -> bool,
    ) -> bool {
        use crate::model::settings::AccountRemovalKind;

        let mut accounts: Vec<_> = catalog
            .entries
            .iter()
            .filter(|entry| {
                catalog
                    .interrupted
                    .iter()
                    .all(|pending| pending.path != entry.path)
            })
            .filter_map(|entry| {
                let id = entry.path.file_stem()?.to_string_lossy().into_owned();
                let active = entry.config.is_ok() && active == Some(id.as_str());
                let link_damaged = entry
                    .config
                    .as_ref()
                    .is_err_and(|error| error.is_mailbox_link());
                let (name, email, status, alert) = match &entry.config {
                    Ok(config) => {
                        let (status, alert, held) = statuses
                            .get(&id)
                            .cloned()
                            .unwrap_or_else(|| ("Opening mailbox…".into(), false, 0));
                        (
                            config.account().display_name,
                            Some(config.email.clone()),
                            if held == 0 {
                                status
                            } else {
                                super::accounts::held_changes_label(held)
                            },
                            alert || held > 0,
                        )
                    }
                    Err(error) if link_damaged => {
                        use fell_core::accounts::MAILBOX_LINK_DAMAGED;
                        let title = entry.damaged_link_name().map_or_else(
                            || MAILBOX_LINK_DAMAGED.into(),
                            |name| format!("{name} · {MAILBOX_LINK_DAMAGED}"),
                        );
                        (
                            title,
                            None,
                            error.detail.lines().next().unwrap_or_default().into(),
                            true,
                        )
                    }
                    Err(error) => (
                        entry
                            .damaged_link_name()
                            .map(str::to_owned)
                            .unwrap_or_else(|| {
                                entry
                                    .path
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .into_owned()
                            }),
                        None,
                        if entry.file_identity.is_none() {
                            error.cli_message()
                        } else {
                            error.reason(&entry.path).to_owned()
                        },
                        true,
                    ),
                };
                let removing = entry.config.is_ok() && removing(&id);
                Some(AccountRow {
                    held_changes: statuses.get(&id).map_or(0, |status| status.2),
                    write_back: entry.config.as_ref().is_ok_and(|config| config.write_back),
                    id,
                    path: entry.path.clone(),
                    file_identity: entry.file_identity,
                    name,
                    email,
                    status: if removing {
                        "Removing…".into()
                    } else {
                        status
                    },
                    link_damaged,
                    alert: alert && !removing,
                    active,
                    removing,
                    disconnected: false,
                    kind: if entry.config.is_ok() {
                        AccountRemovalKind::Account
                    } else {
                        AccountRemovalKind::BrokenFile
                    },
                })
            })
            .collect();
        accounts.extend(catalog.interrupted.iter().map(|pending| {
            let entry = catalog
                .entries
                .iter()
                .find(|entry| entry.path == pending.path);
            AccountRow {
                id: pending.id.clone(),
                path: pending.path.clone(),
                file_identity: entry.and_then(|entry| entry.file_identity),
                name: pending.name.clone(),
                email: entry
                    .and_then(|entry| entry.config.as_ref().ok())
                    .map(|config| config.email.clone()),
                status: if removing(&pending.id) {
                    "Recovering…"
                } else {
                    "Deletion interrupted"
                }
                .into(),
                link_damaged: false,
                alert: !removing(&pending.id),
                active: false,
                removing: removing(&pending.id),
                disconnected: false,
                held_changes: 0,
                write_back: false,
                kind: AccountRemovalKind::Interrupted {
                    can_restore: pending.can_restore,
                },
            }
        }));
        accounts.extend(catalog.disconnected.iter().map(|kept| {
            AccountRow {
                id: kept.id.clone(),
                path: kept.path.clone(),
                file_identity: None,
                name: kept.email.clone(),
                email: None,
                status: if removing(&kept.id) {
                    "Removing…"
                } else {
                    "Not connected"
                }
                .into(),
                link_damaged: false,
                alert: false,
                active: false,
                removing: removing(&kept.id),
                disconnected: true,
                held_changes: 0,
                write_back: false,
                kind: AccountRemovalKind::Disconnected,
            }
        }));
        accounts.sort_by(|a, b| a.path.cmp(&b.path));
        if self.accounts == accounts {
            return false;
        }
        self.accounts = accounts;
        true
    }

    pub fn availability(&self) -> Availability {
        Availability {
            account_setup: true,
            edit_account: self.accounts.iter().any(|account| account.active)
                || self.broken_legacy_path().is_some(),
            identity_count: self.identities.len(),
            accounts: self.accounts.len(),
            active_account: self.accounts.iter().position(|account| account.active),
            kept_accounts: self.accounts.iter().any(|account| account.disconnected),
            held_changes: self.accounts.iter().any(|account| account.held_changes > 0),
            install_model: matches!(
                self.model,
                ModelStatus::Checking | ModelStatus::Missing | ModelStatus::NeedsRepair
            ),
            remove_model: matches!(
                self.model,
                ModelStatus::Checking | ModelStatus::Installed | ModelStatus::NeedsRepair
            ),
        }
    }

    pub fn broken_legacy_path(&self) -> Option<&Path> {
        let [account] = self.accounts.as_slice() else {
            return None;
        };
        (account.kind == crate::model::settings::AccountRemovalKind::BrokenFile
            && account.file_identity.is_some()
            && account
                .path
                .file_name()
                .is_some_and(|name| name == "account.toml")
            && account
                .path
                .parent()
                .is_some_and(|parent| !parent.ends_with("accounts")))
        .then_some(account.path.as_path())
    }

    pub(super) fn account_selection(
        &self,
        nav: &crate::model::settings::Nav,
    ) -> Option<(usize, PathBuf)> {
        let Some(Row::Account(index)) = nav.row() else {
            return None;
        };
        self.accounts
            .get(index)
            .map(|row| (index, row.path.clone()))
    }

    pub(super) fn restore_account_selection(
        &mut self,
        nav: &mut crate::model::settings::Nav,
        (index, path): (usize, PathBuf),
    ) {
        let row = account_index(
            self.accounts.iter().map(|row| row.path.as_path()),
            index,
            &path,
        )
        .map_or(Row::AccountSetup, Row::Account);
        nav.select_row(row);
        self.scroll_to(nav.selected);
    }

    #[cfg(test)]
    pub fn values(&self) -> Values {
        self.snapshot.values
    }

    pub fn scroll_to(&self, row: usize) {
        self.scroll.scroll_to_item(row);
    }

    pub fn reveal_index_row(&mut self, row: usize, height: f32, final_height: f32) {
        if !self.reveal_index_selection {
            return;
        }
        // The old card can still be growing. Keep the index at its reset
        // position until the final viewport can show the selected row.
        let viewport = final_height - HEADER_HEIGHT - BODY_PADDING - INDEX_FOOTER_HEIGHT - 2.;
        let top = -f32::from(self.scroll.offset().y);
        let row_top = row as f32 * INDEX_ROW_HEIGHT;
        if row_top >= top && row_top + INDEX_ROW_HEIGHT <= top + viewport {
            self.reveal_index_selection = false;
        } else if height >= final_height - 1. {
            self.scroll.scroll_to_item(row);
            self.reveal_index_selection = false;
        }
    }

    pub fn reset_scroll(&mut self) {
        self.scroll_glide = None;
        self.scroll = ScrollHandle::new();
    }

    pub fn freeze_accounts(&self) -> FrozenAccounts {
        let scroll = ScrollHandle::new();
        scroll.set_offset(self.scroll.offset());
        FrozenAccounts {
            rows: self.accounts.clone(),
            scroll,
        }
    }

    pub fn settle(&mut self) {
        self.fade = None;
        self.harness_fade = None;
        self.page_fade = None;
        if let Some((_, _, glide)) = &mut self.held_actions {
            *glide = None;
        }
    }

    fn scroll_lines(&mut self, lines: i32, motion: Motion, now: Instant) {
        let measured = f32::from(self.scroll.offset().y);
        let end = self.scroll_glide.map_or(measured, |glide| glide.to);
        self.glide_scroll(end - lines as f32 * 19., motion, now);
    }

    fn glide_scroll(&mut self, target: f32, motion: Motion, now: Instant) {
        let measured = f32::from(self.scroll.offset().y);
        let max = f32::from(self.scroll.max_offset().y);
        let target = target.clamp(-max, 0.);
        self.scroll_glide = Glide::start(&motion, measured, target, max, motion::SLIDE, now);
        if self.scroll_glide.is_none() {
            self.scroll.set_offset(gpui::point(px(0.), px(target)));
        }
    }

    fn value_fade(&self, now: Instant) -> Option<(&Snapshot, f32, f32)> {
        let (old, fade) = self.fade.as_ref()?;
        let (outgoing, incoming) = fade.frame(now)?;
        Some((old, outgoing, incoming))
    }

    pub fn observe(&mut self, nav: Option<&nav::Nav>, now: Instant, motion: Motion) -> bool {
        let page = nav.map(|nav| nav.page);
        if page.is_none() || !motion.enabled() {
            if let Some(glide) = self.scroll_glide.take() {
                self.scroll.set_offset(gpui::point(px(0.), px(glide.to)));
            }
        } else if let Some(glide) = self.scroll_glide {
            self.scroll
                .set_offset(gpui::point(px(0.), px(glide.value(now))));
            if !glide.running(now) {
                self.scroll_glide = None;
            }
        }
        let selection = nav.map(|nav| (nav.page, nav.selected));
        if self.selection != selection {
            self.reveal_index_selection = page == Some(Page::Index);
            self.selection = selection;
            self.chevrons = selection.and_then(|_| motion.start(motion::FADE, now));
        }
        if self.page != page {
            self.page_fade = if self.page.is_some() && page.is_some() {
                motion.start(motion::FADE, now)
            } else {
                None
            };
            self.page = page;
        }
        self.held_actions = match nav.and_then(nav::Nav::row) {
            Some(Row::Account(index)) => self.accounts.get(index).and_then(|account| {
                if !account.can_edit_connection() {
                    return None;
                }
                let held = account.held_changes > 0;
                let glide = self
                    .held_actions
                    .as_ref()
                    .filter(|(path, _, _)| *path == account.path && motion.enabled())
                    .and_then(|(_, old, glide)| {
                        if *old == held {
                            return glide.filter(|glide| glide.running(now));
                        }
                        let distance = |shown| if shown { HELD_ACTION_SLIDE } else { 0. };
                        let from = glide.map_or(distance(*old), |glide| glide.value(now));
                        Glide::start(&motion, from, distance(held), 0., motion::FADE, now)
                    });
                Some((account.path.clone(), held, glide))
            }),
            _ => None,
        };
        self.scroll_glide.is_some()
            || self.value_fade(now).is_some()
            || self
                .harness_fade
                .as_ref()
                .is_some_and(|(_, _, fade)| fade.frame(now).is_some())
            || self.page_fade.is_some_and(|fade| fade.running(now))
            || self.chevrons.is_some_and(|fade| fade.running(now))
            || self
                .held_actions
                .as_ref()
                .is_some_and(|(_, _, glide)| glide.is_some())
    }
}

impl Inbox {
    pub(super) fn watch_settings(&mut self, legacy: Values, cx: &mut Context<Self>) {
        self.update_settings_notice(true, cx);
        report_unknown(&self.settings_view.snapshot);
        let (edits, mut requests) = mpsc::unbounded();
        self.settings_view.edits = Some(edits);
        let path = settings::path();
        let agents_path = agent_config::path();
        let (changed, mut changes) = mpsc::unbounded();
        let watching = theme::watch_with_config(agents_path.clone(), changed);
        let mut previous = self.settings_view.snapshot.clone();
        cx.spawn(async move |this, cx| {
            let mut startup = true;
            loop {
                let edit = if std::mem::take(&mut startup) {
                    None
                } else {
                    let event = async {
                        if watching {
                            changes.next().await
                        } else {
                            cx.background_executor().timer(Duration::from_secs(1)).await;
                            Some(())
                        }
                    };
                    futures::pin_mut!(event);
                    futures::select_biased! {
                        edit = requests.next().fuse() => match edit {
                            Some(edit) => Some(edit),
                            None => break,
                        },
                        event = event.fuse() => match event {
                            Some(()) => None,
                            None => break,
                        },
                    }
                };
                let read_path = path.clone();
                let read_agents_path = agents_path.clone();
                let previous_settings = previous.clone();
                let preference = match edit {
                    Some(ConfigRequest::Preference(edit)) => Some(edit),
                    _ => None,
                };
                let cycling = matches!(edit, Some(ConfigRequest::CycleHarness { .. }));
                let (settings, harnesses, save_error) = cx
                    .background_executor()
                    .spawn(async move {
                        let agents_path = read_agents_path.as_deref();
                        let (harnesses, harness_error) = match edit {
                            Some(ConfigRequest::CycleHarness { backwards }) => {
                                let updated = agents_path
                                    .ok_or_else(|| Problem::Unsafe("No config directory".into()))
                                    .and_then(|path| agent_config::cycle_choice(path, backwards));
                                match updated {
                                    Ok((config, choices)) => (
                                        Some(HarnessSettings {
                                            config: Ok(config),
                                            choices,
                                        }),
                                        None,
                                    ),
                                    Err(error) => {
                                        // A broken file is the problem to show, with its
                                        // line, not a failed save.
                                        let current = HarnessSettings::read(agents_path);
                                        let message = match &current.config {
                                            Err(problem) => Some(problem.to_string()),
                                            // Repaired in the editor since the cycle
                                            // read it: the old parse error is stale.
                                            Ok(_) if matches!(error, Problem::Invalid(_)) => None,
                                            // A failed write names itself, with the
                                            // OS's reason.
                                            Ok(_) if matches!(error, Problem::Save(_)) => {
                                                Some(error.to_string())
                                            }
                                            Ok(_) => Some(format!(
                                                "Could not save panel harness · {error}"
                                            )),
                                        };
                                        (Some(current), message)
                                    }
                                }
                            }
                            Some(ConfigRequest::CheckHarnesses) | None => {
                                (Some(HarnessSettings::read(agents_path)), None)
                            }
                            Some(ConfigRequest::Preference(_)) => (None, None),
                        };
                        if edit.is_some() && preference.is_none() {
                            return (None, harnesses, harness_error);
                        }
                        let path = read_path.as_deref();
                        let (snapshot, save_error) = match (preference, path) {
                            (Some(edit), Some(path)) => match settings::save(path, legacy, edit) {
                                Ok(snapshot) => (snapshot, None),
                                Err(err) => (
                                    previous_settings.reload(Some(path), legacy),
                                    Some(err.to_string()),
                                ),
                            },
                            (Some(_), None) => (
                                Snapshot::read(None, legacy),
                                Some("No config directory".into()),
                            ),
                            (None, _) => (previous_settings.reload(path, legacy), None),
                        };
                        let theme = theme::load_with(snapshot.values);
                        let motion = Motion::for_preference(snapshot.values.reduce_motion);
                        let save_error =
                            save_error.map(|error| format!("Could not save settings · {error}"));
                        (Some((snapshot, theme, motion)), harnesses, save_error)
                    })
                    .await;
                if let Some((snapshot, _, _)) = &settings {
                    previous = snapshot.clone();
                }
                if this
                    .update(cx, |inbox, cx| {
                        if let Some((snapshot, theme, motion)) = settings {
                            match preference {
                                Some(Edit::PaneSplit(_)) => {
                                    inbox.split_saves = inbox.split_saves.saturating_sub(1);
                                }
                                Some(Edit::AgentPanelWidth(_)) => {
                                    inbox.agent.width_saves =
                                        inbox.agent.width_saves.saturating_sub(1);
                                }
                                _ => {}
                            }
                            inbox.apply_settings(snapshot, theme, motion, cx);
                            inbox.refresh_settings_identities(cx);
                        }
                        if let Some(harnesses) = harnesses {
                            inbox.apply_harness_settings(harnesses, cx);
                        }
                        if let Some(error) = save_error {
                            inbox.settings_notice(error, true, cx);
                            // A broken file's notice clears once the file is fixed.
                            if cycling
                                && inbox
                                    .settings_view
                                    .harnesses
                                    .as_ref()
                                    .is_some_and(|harnesses| harnesses.config.is_err())
                            {
                                inbox.settings_view.harness_notice_generation =
                                    Some(inbox.session.toast_generation());
                            }
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn apply_harness_settings(&mut self, next: HarnessSettings, cx: &mut Context<Self>) {
        let previous = self.settings_view.harnesses.as_ref();
        if previous == Some(&next) {
            return;
        }
        if self.session.overlay == Overlay::Settings
            && self.session.settings_nav.page == Page::Section(Section::Agents)
        {
            let (label, detail) = previous.map_or(("Checking…", None), HarnessSettings::display);
            if (label, detail) != next.display() {
                self.settings_view.harness_fade =
                    CrossFade::start(self.motion.motion, self.motion.clock.now())
                        .map(|fade| (label.to_owned(), detail, fade));
            }
        }
        if let Err(problem) = &next.config {
            if previous.and_then(|state| state.config.as_ref().err()) != Some(problem) {
                self.settings_notice(problem.to_string(), true, cx);
                self.settings_view.harness_notice_generation =
                    Some(self.session.toast_generation());
            }
        } else if let Some(generation) = self.settings_view.harness_notice_generation.take() {
            self.session.clear_toast_if(generation);
        }
        self.settings_view.harnesses = Some(next);
        self.sync_ai_confirm_note();
        cx.notify();
    }

    fn apply_settings(
        &mut self,
        snapshot: Snapshot,
        theme: theme::Theme,
        next_motion: Motion,
        cx: &mut Context<Self>,
    ) {
        gpui_platform_linux::set_kinetic_scrolling(snapshot.values.touchpad_momentum);
        let availability_changed = self.refresh_settings_availability();
        let prior = &self.settings_view.snapshot;
        if *prior == snapshot && self.theme == theme && self.motion.motion == next_motion {
            // Also when nothing changed: a dragged split whose save failed,
            // or an adopted inbox's layout, still has to match the file.
            let layout_changed = self.apply_layout(snapshot.values, next_motion);
            if availability_changed || layout_changed {
                cx.notify();
            }
            return;
        }
        let before = prior.values;
        let next = snapshot.values;
        if prior.unknown != snapshot.unknown {
            report_unknown(&snapshot);
        }
        let notice_changed = prior.notice() != snapshot.notice();
        let old = (before != next || prior.invalid != snapshot.invalid).then(|| prior.clone());
        if self.motion.motion != next_motion {
            self.settle_motion();
            if next_motion.enabled() {
                self.motion.motion = next_motion;
            } else {
                self.motion = crate::inbox_motion::InboxMotion::new(next_motion);
            }
            self.row_widths = crate::row_widths::RowWidths::new(next_motion);
        }
        // After the motion preference, so turning motion on animates this
        // edit's layout change too.
        self.apply_layout(next, next_motion);
        if self.session.overlay == Overlay::Settings
            && let Some(old) = old
        {
            self.settings_view.fade =
                CrossFade::start(next_motion, self.motion.clock.now()).map(|fade| (old, fade));
        }
        if before.notifications != next.notifications {
            self.session.notification_mode = Some(next.notifications);
            if let Some(queue) = &self.notifications {
                queue.set_mode(next.notifications);
            }
        }
        self.session.read_dwell_ms = next.read_dwell_ms;
        self.web_mail.reading = next.reading;
        if before.density != next.density && self.session.overlay != Overlay::Settings {
            self.settings_notice(format!("Density · {}", next.density.label()), false, cx);
        }
        if self.session.keymap.which_key_ms != next.which_key_ms {
            self.session.keymap.which_key_ms = next.which_key_ms;
            if !self.session.chord.is_empty() && !self.session.which_visible {
                self.session.chord_gen += 1;
                self.arm_which(cx);
            }
        }
        if self.theme != theme {
            self.theme = theme;
            self.row_widths.clear();
        }
        self.settings_view.snapshot = snapshot;
        self.update_settings_notice(notice_changed, cx);
        cx.notify();
    }

    /// Move the rows and the divider to the density and split in `values`.
    /// A split dragged since the last save stays where it was dropped.
    /// Returns whether either started to change.
    pub(super) fn apply_layout(&mut self, values: Values, motion: Motion) -> bool {
        let mut changed = false;
        let now = self.motion.clock.now();
        let rows = values.density.rows();
        let target = self.density_shift.map_or(self.rows, |(_, to, _)| to);
        if target != rows {
            // A glide and sliding or fading rows are placed in the old
            // row height: end them where they were going first.
            if let Some(glide) = self.motion.list_glide.take() {
                self.set_list_offset(glide.to);
            }
            self.motion.list = None;
            // The Move picker's exit holds the old list and reader; let
            // both go with the rows they belong to.
            self.motion.finish_move_picker_hold();
            self.picker_reader = None;
            changed = true;
            self.density_shift = motion
                .start(motion::SLIDE, now)
                .map(|transition| (self.rows, rows, transition));
            if self.density_shift.is_none() {
                self.set_rows(rows);
            }
        }
        let split = values.pane_split.map(|share| f32::from(share) / 1000.0);
        let matches = match (self.split, split) {
            (Some(current), Some(next)) => (current - next).abs() < 0.0005,
            (current, next) => current == next,
        };
        if self.split_saves == 0 && !self.dragged && !matches {
            changed = true;
            let width = self.window_width.max(1.0);
            // From the divider on screen: beside the agent panel that is
            // narrower than the window alone would make it.
            let from = self
                .pane_slide
                .drawn_list()
                .unwrap_or_else(|| self.list_width(width))
                / width;
            self.split_shift = motion
                .start(motion::SLIDE, now)
                .map(|transition| (from, transition));
            self.split = split;
        }
        let agent_width = values.agent_panel_width.map(f32::from);
        if self.agent.width_saves == 0 && !self.agent.dragging && self.agent.width != agent_width {
            self.agent.width = agent_width;
            changed = true;
        }
        changed
    }

    /// Remember where the divider was dropped, as the Settings value too.
    pub(super) fn save_dragged_split(&mut self, cx: &mut Context<Self>) {
        let Some(split) = self.split else {
            return;
        };
        let edit = Edit::PaneSplit(settings::split_thousandths(split));
        if let Some(edits) = &self.settings_view.edits
            && edits
                .unbounded_send(ConfigRequest::Preference(edit))
                .is_ok()
        {
            self.split_saves += 1;
            return;
        }
        self.settings_notice("Could not save settings", true, cx);
    }

    pub(super) fn save_dragged_agent_width(&mut self, cx: &mut Context<Self>) {
        let Some(width) = self.agent.width.map(|width| width as u16) else {
            return;
        };
        if self.agent.width_saves == 0
            && self.settings_view.snapshot.values.agent_panel_width == Some(width)
        {
            return;
        }
        if let Some(edits) = &self.settings_view.edits
            && edits
                .unbounded_send(ConfigRequest::Preference(Edit::AgentPanelWidth(width)))
                .is_ok()
        {
            self.agent.width_saves += 1;
            return;
        }
        self.settings_notice("Could not save settings", true, cx);
    }

    pub(super) fn settings_request(
        &mut self,
        request: Request,
        confirmed_with_enter: bool,
        cx: &mut Context<Self>,
    ) {
        match request {
            Request::Save(edit) => {
                let edit = match edit {
                    Edit::Cycle(settings::Preference::PaneSplit, backwards) => {
                        // Below the split-view threshold there is no divider
                        // to step from. Start at the first split width.
                        let width = self.window_width.max(crate::present::NARROW_WIDTH);
                        // Step from the divider on screen: beside the agent
                        // panel the automatic list is narrower than the
                        // window alone would make it.
                        let list = self
                            .pane_slide
                            .drawn_list()
                            .filter(|_| self.window_width >= crate::present::NARROW_WIDTH)
                            .unwrap_or_else(|| super::list_width(width, None, self.theme.ui_px));
                        let share = list / width;
                        Edit::CyclePaneSplit(
                            settings::automatic_split_step(share, backwards),
                            backwards,
                        )
                    }
                    edit => edit,
                };
                if let Some(edits) = &self.settings_view.edits
                    && edits
                        .unbounded_send(ConfigRequest::Preference(edit))
                        .is_ok()
                {
                    return;
                }
                self.settings_notice("Could not save settings", true, cx);
            }
            Request::AccountSetup => self.open_account_setup(SetupTarget::New, cx),
            Request::EditConnection(index) => {
                if let Some(account) = self
                    .settings_view
                    .accounts
                    .get(index)
                    .filter(|account| account.can_edit_connection())
                {
                    let id = fell_core::AccountId(account.id.clone());
                    let config = cx.background_executor().spawn(async move {
                        fell_core::accounts::Registry::resolve()
                            .and_then(|registry| registry.get_with_identity(&id))
                            .map(|record| {
                                record.map(|(config, identity)| {
                                    let queued = mailbox::queued_connection_changes(&config);
                                    SetupTarget::Edit(config, identity, queued)
                                })
                            })
                    });
                    cx.spawn(async move |this, cx| {
                        let config = config.await;
                        let _ = this.update(cx, |inbox, cx| match config {
                            Ok(Some(target)) => inbox.open_account_setup(target, cx),
                            _ => inbox.settings_notice(
                                "Could not read this account. Review it in Settings.",
                                true,
                                cx,
                            ),
                        });
                    })
                    .detach();
                }
            }
            Request::ReconnectAccount => {
                if let Some(row) = self
                    .settings_view
                    .accounts
                    .iter()
                    .find(|row| row.disconnected)
                {
                    self.open_reconnect(row.id.clone(), cx);
                }
            }
            Request::HeldChanges { index, resend } => {
                let accounts = &self.settings_view.accounts;
                let eligible =
                    |row: &&AccountRow| row.held_changes > 0 && row.can_edit_connection();
                if let Some(row) = accounts.get(index).filter(eligible) {
                    let id = row.id.clone();
                    if let Some(window) = cx.try_global::<super::InboxWindow>().copied() {
                        cx.defer(move |cx| {
                            let _ = window.0.update(cx, |_, window, cx| {
                                super::accounts::change_held_writes(&id, resend, window, cx);
                            });
                        });
                    }
                }
            }
            Request::ToggleWriteBack => {
                if self.settings_view.saving_write_back {
                    return;
                }
                let Some(account) = self
                    .settings_view
                    .accounts
                    .iter()
                    .find(|account| account.active)
                    .filter(|account| account.can_edit_connection())
                else {
                    return;
                };
                let Some(expected) = account.file_identity else {
                    return;
                };
                let id = fell_core::AccountId(account.id.clone());
                let enabled = !account.write_back;
                self.settings_view.saving_write_back = true;
                let result = cx
                    .background_executor()
                    .spawn(async move { mailbox::set_account_write_back(&id, expected, enabled) });
                cx.spawn(async move |this, cx| {
                    let result = result.await;
                    let _ = this.update(cx, |inbox, cx| {
                        inbox.settings_view.saving_write_back = false;
                        match result {
                            Ok(()) => {
                                let text = if enabled {
                                    "Server changes enabled"
                                } else {
                                    "Server changes off. Queued changes stay local."
                                };
                                inbox.settings_notice(text, false, cx);
                            }
                            Err(error) => inbox.settings_notice(error, true, cx),
                        }
                    });
                })
                .detach();
            }
            Request::EditAccount => {
                if let Some(path) = self
                    .settings_view
                    .accounts
                    .iter()
                    .find(|account| account.active)
                    .map(|account| account.path.as_path())
                    .or_else(|| self.settings_view.broken_legacy_path())
                {
                    self.open_account_editor(path.to_owned(), cx);
                }
            }
            Request::OpenAccount(index) => {
                if let Some(account) = self
                    .settings_view
                    .accounts
                    .get(index)
                    .cloned()
                    .filter(|account| !account.removing)
                {
                    match account.kind {
                        _ if account.disconnected => self.open_reconnect(account.id, cx),
                        crate::model::settings::AccountRemovalKind::BrokenFile
                            if account.file_identity.is_some() =>
                        {
                            self.open_account_editor(account.path, cx);
                        }
                        crate::model::settings::AccountRemovalKind::Interrupted { .. } => {
                            self.confirm_account_removal(index);
                        }
                        crate::model::settings::AccountRemovalKind::Account if !account.active => {
                            self.account_action(account.id, None, confirmed_with_enter, cx);
                        }
                        _ => {}
                    }
                }
            }
            Request::ConfirmAccountRemoval(index) => self.confirm_account_removal(index),
            Request::RemoveAccount { delete } => {
                if let Some(target) = self.settings_view.removal.clone() {
                    if self.settings_view.accounts.iter().any(|account| {
                        account.path == target.path
                            && account.file_identity == target.file_identity
                            && account.kind == target.kind
                            && account.name == target.name
                            && account.can_remove()
                    }) {
                        let removal = super::accounts::RequestedRemoval {
                            kind: target.kind,
                            path: target.path,
                            expected: target.file_identity,
                            delete,
                            name: target.name,
                        };
                        self.account_action(target.id, Some(removal), false, cx);
                    } else {
                        self.settings_notice(
                            "The account file changed. Select the account again.",
                            true,
                            cx,
                        );
                    }
                }
            }
            Request::ReadIdentityCandidates => self.read_identity_candidates(cx),
            Request::ToggleIdentityCandidate(index) => {
                if !self.settings_view.importing_identities
                    && let Some(Ok(candidates)) = &mut self.settings_view.identity_candidates
                    && let Some(candidate) = candidates.get_mut(index)
                {
                    candidate.selected = !candidate.selected;
                }
            }
            Request::ImportIdentities => self.import_identities(cx),
            Request::EditKeymap => self.open_preferences_file(
                "keymap.toml",
                |dir| ensure_keymap(dir).map_err(|error| error.to_string()),
                cx,
            ),
            Request::EditAgentHarnesses => self.open_preferences_file(
                "agents.toml",
                |dir| {
                    agent_config::ensure_file(&dir.join("agents.toml"))
                        .map_err(|error| error.to_string())
                },
                cx,
            ),
            Request::CycleHarness { backwards } => {
                if let Some(edits) = &self.settings_view.edits
                    && edits
                        .unbounded_send(ConfigRequest::CycleHarness { backwards })
                        .is_ok()
                {
                    return;
                }
                self.settings_notice("Could not save panel harness", true, cx);
            }
            Request::CheckHarnesses => {
                if let Some(edits) = &self.settings_view.edits {
                    let _ = edits.unbounded_send(ConfigRequest::CheckHarnesses);
                }
            }
            Request::CheckModel => self.read_model_status(cx),
            Request::Scroll(lines) => {
                self.settings_view
                    .scroll_lines(lines, self.motion.motion, self.motion.clock.now())
            }
            Request::ScrollToEdge { bottom } => {
                let target = if bottom {
                    -f32::from(self.settings_view.scroll.max_offset().y)
                } else {
                    0.
                };
                self.settings_view.glide_scroll(
                    target,
                    self.motion.motion,
                    self.motion.clock.now(),
                );
            }
            Request::ChangeModel { install } => self.change_model(install, cx),
            Request::CheckAi
            | Request::ToggleAi(_)
            | Request::AiHarness { .. }
            | Request::CycleAiHarness { .. }
            | Request::ConfirmAi
            | Request::TurnOffAi => self.ai_request(request, cx),
        }
    }

    fn settings_notice(&mut self, message: impl Into<String>, error: bool, cx: &mut Context<Self>) {
        self.session.show_toast(message, error);
        self.dismiss_notice_after(self.session.toast_generation(), Duration::from_secs(5), cx);
        cx.notify();
    }

    pub(super) fn update_settings_notice(&mut self, changed: bool, cx: &mut Context<Self>) {
        let snapshot = &self.settings_view.snapshot;
        let inline = snapshot.read_error.is_none()
            && self.session.overlay == Overlay::Settings
            && shows_invalid_value(self.session.settings_nav.page, snapshot);
        let notice = if inline { None } else { snapshot.notice() };
        if let Some(notice) = notice {
            if changed {
                self.settings_notice(notice, true, cx);
                self.settings_view.notice_generation = Some(self.session.toast_generation());
            }
        } else if let Some(generation) = self.settings_view.notice_generation.take() {
            self.session.clear_toast_if(generation);
        }
    }

    fn open_account_setup(&mut self, target: SetupTarget, cx: &mut Context<Self>) {
        if let Some(handle) = self.settings_view.setup
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            return;
        }
        if self.settings_view.setup_opening {
            return;
        }
        let (width, height) = super::window_size();
        let options = WindowOptions {
            window_bounds: Some(gpui::WindowBounds::Windowed(Bounds::centered(
                None,
                gpui::size(px(width), px(height)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some(
                    match &target {
                        SetupTarget::Edit(..) => "Fell · Edit connection",
                        SetupTarget::Reconnect(_) => "Fell · Reconnect account",
                        SetupTarget::New => "Fell account setup",
                    }
                    .into(),
                ),
                ..Default::default()
            }),
            app_id: Some("dev.predmore.fell".into()),
            ..Default::default()
        };
        let Some(previous) = cx.try_global::<super::InboxWindow>().copied() else {
            return;
        };
        let opening = cx.open_window(options, move |window, cx| {
            cx.new(|cx| crate::onboarding::Onboarding::from_inbox(previous.0, target, window, cx))
        });
        self.settings_view.setup_opening = true;
        cx.spawn(async move |this, cx| {
            let opened = opening.await;
            let _ = this.update(cx, |inbox, cx| {
                inbox.settings_view.setup_opening = false;
                match opened {
                    Ok(handle) => inbox.settings_view.setup = Some(handle.into()),
                    Err(_) => inbox.settings_notice("Could not open account setup", true, cx),
                }
            });
        })
        .detach();
    }

    fn open_reconnect(&mut self, id: String, cx: &mut Context<Self>) {
        let work = cx.background_executor().spawn(async move {
            let registry =
                fell_core::accounts::Registry::resolve().map_err(|err| err.to_string())?;
            registry.reconnect_config(&mailbox::store_path()?, &id)
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |inbox, cx| match result {
                Ok(config) => inbox.open_account_setup(SetupTarget::Reconnect(config), cx),
                Err(error) => inbox.settings_notice(error, true, cx),
            });
        })
        .detach();
    }

    fn confirm_account_removal(&mut self, index: usize) {
        if let Some(target) = self
            .settings_view
            .accounts
            .get(index)
            .filter(|row| row.can_remove())
        {
            self.session
                .settings_nav
                .confirm_account_removal(target.kind);
            self.settings_view.removal = Some(target.clone());
        } else {
            self.session.settings_nav.page = Page::Section(Section::Accounts);
        }
    }

    fn account_action(
        &self,
        id: String,
        remove: Option<super::accounts::RequestedRemoval>,
        confirmed_with_enter: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(window) = cx.try_global::<super::InboxWindow>().copied() {
            cx.defer(move |cx| {
                let _ = window.0.update(cx, |_, window, cx| match remove {
                    Some(removal) => super::accounts::remove(&id, removal, window, cx),
                    None => super::accounts::switch(&id, confirmed_with_enter, window, cx),
                });
            });
        }
    }

    fn open_account_editor(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { super::diagnostics::open_in_editor(&path) })
                .await;
            if let Err(error) = result {
                let _ = this.update(cx, |inbox, cx| {
                    inbox.settings_notice(
                        format!("Could not open account file · {error}"),
                        true,
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    pub(super) fn refresh_settings_identities(&mut self, cx: &mut Context<Self>) {
        if self.session.overlay != Overlay::Settings
            || self.session.settings_nav.page != Page::Section(Section::Accounts)
        {
            return;
        }
        let account = self.account_id.clone();
        let read = cx.background_executor().spawn(async move {
            mailbox::send_account_config(&account)
                .map(|config| config.map_or_else(Vec::new, |config| config.compose_identities()))
        });
        self.settings_view.identity_read = Some(cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |inbox, cx| {
                if let Ok(identities) = result
                    && inbox.settings_view.identities != identities
                {
                    inbox.settings_view.identities = identities;
                    inbox.refresh_settings_availability();
                    cx.notify();
                }
            });
        }));
    }

    pub(super) fn set_settings_identities(
        &mut self,
        config: &AccountConfig,
        cx: &mut Context<Self>,
    ) {
        self.settings_view.identity_read = None;
        self.settings_view.identities = config.compose_identities();
        self.refresh_settings_availability();
        cx.notify();
    }

    fn read_identity_candidates(&mut self, cx: &mut Context<Self>) {
        self.settings_view.identity_candidates = None;
        let account = self.account_id.clone();
        let history = self.store.call({
            let account = account.clone();
            move |store| store.delivery_addresses(&account)
        });
        let config = cx.background_executor().spawn(async move {
            mailbox::send_account_config(&account)
                .map_err(|err| err.to_string())?
                .ok_or_else(|| "No account file".to_string())
        });
        cx.spawn(async move |this, cx| {
            let result = async {
                let config = config.await?;
                let candidates = history
                    .await
                    .map_err(|_| "Mailbox reader stopped".to_string())?
                    .map_err(|err| err.to_string())?;
                let known = config.compose_identities();
                Ok(candidates
                    .into_iter()
                    .filter(|address| {
                        !known
                            .iter()
                            .any(|identity| identity.address.eq_ignore_ascii_case(address))
                    })
                    .map(|address| IdentityCandidate {
                        address,
                        selected: false,
                    })
                    .collect::<Vec<_>>())
            }
            .await;
            let _ = this.update(cx, |inbox, cx| {
                if inbox.session.overlay == Overlay::Settings
                    && inbox.session.settings_nav.page == Page::IdentityImport
                {
                    inbox.session.settings_nav.identity_candidates =
                        result.as_ref().map_or(0, Vec::len);
                    inbox.session.settings_nav.selected = 0;
                    inbox.settings_view.identity_candidates = Some(result);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn import_identities(&mut self, cx: &mut Context<Self>) {
        if self.settings_view.importing_identities {
            return;
        }
        let Some(Ok(candidates)) = &self.settings_view.identity_candidates else {
            return;
        };
        let addresses: Vec<_> = candidates
            .iter()
            .filter(|candidate| candidate.selected)
            .map(|candidate| candidate.address.clone())
            .collect();
        if addresses.is_empty() {
            return;
        }
        self.settings_view.importing_identities = true;
        let account = self.account_id.clone();
        let count = addresses.len();
        let task = cx
            .background_executor()
            .spawn(async move { mailbox::import_identities(&account, addresses) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |inbox, cx| {
                inbox.settings_view.importing_identities = false;
                match result {
                    Ok(config) => {
                        inbox.settings_view.identity_read = None;
                        inbox.settings_view.identities = config.compose_identities();
                        inbox.refresh_settings_availability();
                        if inbox.session.settings_nav.page == Page::IdentityImport {
                            inbox.session.settings_nav.back();
                        }
                        let notice = if count == 1 {
                            "Imported 1 sender address".to_string()
                        } else {
                            format!("Imported {count} sender addresses")
                        };
                        inbox.settings_notice(notice, false, cx);
                    }
                    Err(error) => inbox.settings_notice(
                        format!("Couldn't import addresses · {error}"),
                        true,
                        cx,
                    ),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_preferences_file(
        &mut self,
        name: &'static str,
        ensure: fn(&Path) -> Result<PathBuf, String>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let dir =
                        mailbox::config_dir().ok_or_else(|| "No config directory".to_owned())?;
                    let path = ensure(&dir)?;
                    super::diagnostics::open_in_editor(&path).map_err(|error| error.to_string())
                })
                .await;
            if let Err(error) = result {
                let _ = this.update(cx, |inbox, cx| {
                    inbox.settings_notice(format!("Could not open {name} · {error}"), true, cx);
                });
            }
        })
        .detach();
    }

    fn apply_model_status(&mut self, status: ModelStatus) {
        self.settings_view.model = status;
        self.refresh_settings_availability();
    }

    pub(super) fn refresh_settings_availability(&mut self) -> bool {
        let availability = self.settings_view.availability();
        if self.session.settings_nav.availability == availability {
            return false;
        }
        self.session.settings_nav.set_availability(availability);
        if self.session.overlay == Overlay::Palette {
            self.session.palette_index = self
                .session
                .palette_index
                .min(self.session.palette().len().saturating_sub(1));
        }
        true
    }

    fn read_model_status(&mut self, cx: &mut Context<Self>) {
        if self.settings_view.model.busy() {
            return;
        }
        let Some(root) = self.settings_view.model_root.clone() else {
            self.settings_view.model = ModelStatus::Unavailable;
            return;
        };
        self.settings_view.model_generation += 1;
        let generation = self.settings_view.model_generation;
        cx.spawn(async move |this, cx| {
            let status = cx
                .background_executor()
                .spawn(async move { ModelStatus::read(&root) })
                .await;
            let _ = this.update(cx, |inbox, cx| {
                if inbox.settings_view.model_generation == generation {
                    inbox.apply_model_status(status);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn change_model(&mut self, install: bool, cx: &mut Context<Self>) {
        let Some(root) = self.settings_view.model_root.clone() else {
            return;
        };
        if self.settings_view.model.busy() {
            return;
        }
        self.settings_view.model_generation += 1;
        self.settings_view.model_notice = None;
        self.apply_model_status(if install {
            ModelStatus::Installing
        } else {
            ModelStatus::Removing
        });
        cx.spawn(async move |this, cx| {
            let (result, status) =
                cx.background_executor()
                    .spawn(async move {
                        let result =
                            if install {
                                embeddings::install_from_settings(&root)
                                    .map(|()| "Model installed. Reopen Fell to start indexing.")
                            } else {
                                remove_model(&MODEL, &root)
                        .map(|removed| {
                            if removed { "Model removed. Reopen Fell to return to keyword search." }
                            else { "No model files to remove." }
                        })
                        .map_err(|error| error.to_string())
                            };
                        (result, ModelStatus::read(&root))
                    })
                    .await;
            let _ = this.update(cx, |inbox, cx| {
                inbox.apply_model_status(status);
                let notice = match result {
                    Ok(message) => (message.to_owned(), false),
                    Err(error) => (format!("Model change failed · {error}"), true),
                };
                if inbox.session.overlay != Overlay::Settings {
                    inbox.settings_notice(notice.0.clone(), notice.1, cx);
                }
                inbox.settings_view.model_notice = Some(notice);
                cx.notify();
            });
        })
        .detach();
    }

    fn settings_click(&mut self, index: usize, key: crate::keymap::KeyId, cx: &mut Context<Self>) {
        if self.session.overlay != Overlay::Settings {
            return;
        }
        self.settle_motion();
        self.session.settings_nav.selected = index;
        let before = self.before_step();
        let step = self.session.on_key(key, self.page_rows());
        self.apply_step(step, before, cx);
    }

    pub(super) fn validate_settings_step(&mut self, cx: &mut Context<Self>) {
        if let Page::ConfirmModel { install } = self.session.settings_nav.page
            && self.session.overlay == Overlay::Settings
        {
            let issue = if self.settings_view.model.busy() {
                Some("A model change is already running")
            } else if self.settings_view.model_root.is_none() {
                Some("No model data directory")
            } else if install && self.settings_view.model == ModelStatus::Installed {
                Some("The model is already installed")
            } else if !install && self.settings_view.model == ModelStatus::Missing {
                Some("No model files to remove")
            } else {
                None
            };
            if let Some(issue) = issue {
                self.session.settings_nav.back();
                self.settings_notice(issue, false, cx);
            }
        }
    }
}

pub(super) const LEGACY_ACCOUNT_REQUESTS: [Request; 2] =
    [Request::AccountSetup, Request::EditAccount];

pub(super) fn legacy_account_actions(
    theme: &theme::Theme,
    focus: [bool; 2],
    cx: &Context<Inbox>,
) -> gpui::Div {
    div()
        .flex()
        .flex_wrap()
        .justify_center()
        .gap_2()
        .mt_2()
        .children(
            [("Add account", "a"), ("Open account.toml", "e")]
                .into_iter()
                .zip(LEGACY_ACCOUNT_REQUESTS)
                .zip(focus)
                .map(|(((label, key), request), focused)| {
                    div()
                        .id(label)
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_1p5()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(if focused { theme.accent } else { theme.border }))
                        .when(focused, |button| {
                            button
                                .bg(rgb(theme.selection))
                                .text_color(rgb(theme.on_selection))
                        })
                        .text_size(px(12.))
                        .cursor_pointer()
                        .hover(|button| button.bg(rgb(theme.surface)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |inbox, _, _, cx| {
                                cx.stop_propagation();
                                inbox.settings_request(request, false, cx);
                            }),
                        )
                        .child(label)
                        .child(
                            div()
                                .text_color(rgb(if focused {
                                    theme.on_selection_dim
                                } else {
                                    theme.dimmed
                                }))
                                .child(key),
                        )
                }),
        )
}

fn shows_invalid_value(page: Page, snapshot: &Snapshot) -> bool {
    let Page::Section(section) = page else {
        return false;
    };
    snapshot
        .invalid
        .iter()
        .any(|(key, _)| section.rows().contains(&Row::Value(*key)))
}

fn ensure_keymap(dir: &Path) -> io::Result<PathBuf> {
    mailbox::private_config_dir(dir)?;
    let path = dir.join("keymap.toml");
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
    {
        Ok(mut file) => {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            file.write_all(b"# Change the leader key, then reopen Fell.\nleader = \"space\"\n")?;
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            match OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&path)
            {
                Ok(file) if file.metadata()?.is_file() => {
                    mailbox::restrict_permissions(&file, 0o600)?;
                }
                Err(err) if err.raw_os_error() == Some(libc::ELOOP) => {}
                Err(err) => return Err(err),
                Ok(_) => return Err(io::Error::other("keymap.toml must be a regular file")),
            }
        }
        Err(err) => return Err(err),
    }
    Ok(path)
}

fn report_unknown(snapshot: &Snapshot) {
    if !snapshot.unknown.is_empty() {
        fell_core::diagnostic!(INFO, "Ignored unknown settings.toml keys");
    }
}

const HEADER_HEIGHT: f32 = 64.;
const SECTION_ROW_HEIGHT: f32 = 64.;
const INDEX_ROW_HEIGHT: f32 = 49.;
const ACCOUNT_ROW_HEIGHT: f32 = 64.;
const HELD_ACTION_SLIDE: f32 = 5.;
const CARD_WIDTH: f32 = 530.;
const BROKEN_FILE_BUTTON_WIDTH: f32 = 88.;
const BROKEN_FILE_LINK_WIDTH: f32 = 14.;
const BODY_PADDING: f32 = space::LG;
const BINDING_ROW_HEIGHT: f32 = 39.;
const MAX_BINDING_ROWS: f32 = 9.;
const IDENTITY_ROW_HEIGHT: f32 = 48.;
const INDEX_FOOTER_HEIGHT: f32 = 21.;
const SEARCH_SUMMARY_HEIGHT: f32 = 70.;
const AI_CONFIRM_HEIGHT: f32 = 232.;
const VALUE_TEXT_SIZE: f32 = 13.;
const VALUE_ROW_PADDING: f32 = 10.;
const NOTE_LINE_HEIGHT: f32 = 15.;
const READING_NOTE_LINES: usize = 2;
const READING_NOTE_HEIGHT: f32 = NOTE_LINE_HEIGHT * READING_NOTE_LINES as f32;
const CHEVRON_WIDTH: f32 = 11.;

fn has_reading_note(row: Row) -> bool {
    matches!(
        row,
        Row::Value(settings::Preference::WebViewDefault | settings::Preference::RemoteImages)
    )
}

fn reading_label_line_height(font_size: f32) -> f32 {
    font_size + 9.
}

fn section_row_height(row: Row, font_size: f32) -> f32 {
    match row {
        Row::Account(_) => ACCOUNT_ROW_HEIGHT,
        Row::WriteBack | Row::EditAccount | Row::ImportIdentities => 45.,
        _ if has_reading_note(row) => {
            2. * VALUE_ROW_PADDING + reading_label_line_height(font_size) + READING_NOTE_HEIGHT
        }
        _ => SECTION_ROW_HEIGHT,
    }
}

pub(super) fn card_height(nav: &nav::Nav, room: f32, narrow: bool, font_size: f32) -> f32 {
    if nav.page == Page::Bindings {
        let chrome = HEADER_HEIGHT + BODY_PADDING + 2.;
        let rows = ((room - chrome) / BINDING_ROW_HEIGHT)
            .floor()
            .clamp(1., MAX_BINDING_ROWS);
        return chrome + rows * BINDING_ROW_HEIGHT;
    }
    let rows = match nav.page {
        Page::Index => Section::ALL.len() as f32 * INDEX_ROW_HEIGHT + INDEX_FOOTER_HEIGHT,
        Page::Section(section) => {
            nav.rows(section)
                .map(|row| {
                    let height = section_row_height(row, font_size);
                    if narrow && matches!(row, Row::Value(_)) && !has_reading_note(row) {
                        height
                            + if section == Section::Appearance {
                                5.
                            } else {
                                8.
                            }
                    } else {
                        height
                    }
                })
                .sum::<f32>()
                + match section {
                    Section::Accounts if nav.availability.identity_count > 0 => {
                        28. + nav.availability.identity_count as f32 * IDENTITY_ROW_HEIGHT
                    }
                    Section::Search | Section::Ai => SEARCH_SUMMARY_HEIGHT,
                    _ => 0.,
                }
        }
        Page::ConfirmAccountRemoval { .. } if narrow => 115.,
        Page::ConfirmAccountRemoval { .. } => 98.,
        Page::ConfirmModel { install: true } if narrow => 445.,
        Page::ConfirmModel { .. } => 370.,
        // Under 500 px the card narrows and wraps the statement and Read line.
        Page::ConfirmAi { .. } => {
            AI_CONFIRM_HEIGHT
                + if nav.ai_confirm_note { 24. } else { 0. }
                + if narrow { 30. } else { 0. }
        }
        Page::IdentityImport => 54. + (nav.identity_candidates + 1) as f32 * IDENTITY_ROW_HEIGHT,
        Page::Bindings => unreachable!(),
    };
    (HEADER_HEIGHT + rows + 18.).min(room.max(120.))
}

pub(super) fn card(
    theme: &theme::Theme,
    session: &crate::model::Session,
    view: &View,
    mode: CardMode<'_>,
    (height, window): (f32, &Window),
    now: Instant,
    cx: &mut Context<Inbox>,
) -> gpui::Div {
    use crate::model::settings::AccountRemovalKind;

    let live = matches!(mode, CardMode::Live);
    let (accounts, scroll) = match mode {
        CardMode::Live => (&view.accounts, Some(&view.scroll)),
        CardMode::Leaving => (&view.accounts, None),
        CardMode::AccountSwitch(frozen) => (&frozen.rows, Some(&frozen.scroll)),
    };
    let page = session.settings_nav.page;
    let width = f32::from(window.viewport_size().width);
    let content_opacity = if live {
        motion::lerp(
            motion::ARRIVE_FROM,
            1.,
            motion::progress(view.page_fade.as_ref(), now),
        )
    } else {
        1.
    };
    // The confirmation names the account it changes.
    let ai_crumb = format!("AI · {}", session.account_email);
    let back = match page {
        Page::Index => None,
        Page::Section(_) => Some("Settings"),
        Page::Bindings => Some("Keymap"),
        Page::IdentityImport | Page::ConfirmAccountRemoval { .. } => Some("Accounts"),
        Page::ConfirmModel { .. } => Some("Search"),
        Page::ConfirmAi { .. } => Some(ai_crumb.as_str()),
    };
    let account_name = view
        .removal
        .as_ref()
        .map_or("This account", |account| account.name.as_str());
    let title = match page {
        Page::Index => "Settings".into(),
        Page::Section(section) => section.label().into(),
        Page::Bindings => "Effective bindings".into(),
        Page::IdentityImport => "Import sender addresses".into(),
        Page::ConfirmAccountRemoval {
            kind: AccountRemovalKind::BrokenFile,
            ..
        } => format!("Delete {account_name}?"),
        Page::ConfirmAccountRemoval {
            delete: false,
            kind: AccountRemovalKind::Interrupted { .. },
        } => "Deletion interrupted".into(),
        Page::ConfirmAccountRemoval {
            delete: true,
            kind: AccountRemovalKind::Interrupted { .. },
        } => "Finish deleting local mail?".into(),
        Page::ConfirmAccountRemoval { delete: false, .. } => "Remove account".into(),
        Page::ConfirmAccountRemoval { delete: true, .. } => "Delete local mail?".into(),
        Page::ConfirmModel { install: true } => "Install local search model".into(),
        Page::ConfirmModel { install: false } => "Remove local search model".into(),
        Page::ConfirmAi { feature } => ai::confirm_title(feature).into(),
    };
    let header = div()
        .h(px(HEADER_HEIGHT))
        .flex_none()
        .flex()
        .flex_col()
        .justify_center()
        .px(px(20.))
        .border_b_1()
        .border_color(rgb(theme.border))
        .child(div().h(px(16.)).when_some(back, |crumb, back| {
            crumb.child(
                div()
                    .id("settings-back")
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .opacity(content_opacity)
                    .text_color(rgb(theme.dimmed))
                    .when(live, |label| {
                        label.cursor_pointer().on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|inbox, _, _, cx| {
                                // A confirmed AI choice holds the page until it saves.
                                if inbox.session.overlay == Overlay::Settings
                                    && !inbox.session.settings_nav.ai_confirm_busy
                                {
                                    cx.stop_propagation();
                                    inbox.session.settings_nav.back();
                                    inbox.settings_view.reset_scroll();
                                    inbox.update_settings_notice(false, cx);
                                    cx.notify();
                                }
                            }),
                        )
                    })
                    .child(format!("‹  {back}")),
            )
        }))
        .child(
            div()
                .text_size(px(20.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        );

    let mut body = div()
        .id("settings-body")
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .px(px(10.))
        .py(px(space::SM))
        .when_some(scroll, |body, scroll| body.track_scroll(scroll));
    let selected = session.settings_nav.selected;
    let mut details = None;
    let mut footer = None;
    let mut binding_edges = (false, false);
    match page {
        Page::Index => {
            for (index, section) in Section::ALL.into_iter().enumerate() {
                body = body.child(
                    row(theme, index, selected == index, live, INDEX_ROW_HEIGHT, cx)
                        .child(row_label(
                            theme,
                            section.label(),
                            Some(section.description()),
                            selected == index,
                        ))
                        .child(trailing(theme, "›", selected == index)),
                );
            }
            let unknown = &view.snapshot.unknown;
            let note = (!unknown.is_empty()).then(|| {
                format!(
                    "Ignored settings · {}",
                    crate::present::display_safe(&unknown.join(", ")),
                )
            });
            footer = Some(
                div()
                    .h(px(INDEX_FOOTER_HEIGHT))
                    .flex_none()
                    .px(px(20.))
                    .text_size(px(11.))
                    .text_color(rgb(theme.dimmed))
                    .truncate()
                    .children(note),
            );
        }
        Page::Section(section) => {
            // Keep scroll indices aligned with the selectable rows.
            for (index, setting) in session.settings_nav.rows(section).enumerate() {
                let selected = selected == index;
                let height = section_row_height(setting, theme.ui_px);
                let mut control = row(theme, index, selected, live, height, cx);
                if let Row::Account(account) = setting {
                    if let Some(account) = accounts.get(account) {
                        let restore = matches!(
                            account.kind,
                            AccountRemovalKind::Interrupted { can_restore: true }
                        );
                        let recover =
                            matches!(account.kind, AccountRemovalKind::Interrupted { .. });
                        let broken = account.kind == AccountRemovalKind::BrokenFile;
                        let editable_file = broken && account.file_identity.is_some();
                        let status = if editable_file {
                            // Card borders, body and row padding, then the link
                            // and the optional Remove button with their gaps.
                            let room = CARD_WIDTH.min(width * 0.94)
                                - 42.
                                - BROKEN_FILE_LINK_WIDTH
                                - 9.
                                - if account.can_remove() {
                                    BROKEN_FILE_BUTTON_WIDTH + 9.
                                } else {
                                    0.
                                };
                            super::clip_line(
                                window,
                                &super::conversation_line_style(window, theme, px(12.)),
                                &crate::present::display_safe(&account.status),
                                room,
                                FontWeight::NORMAL,
                            )
                        } else {
                            crate::present::display_safe(&account.status)
                        };
                        let actions =
                            div()
                                .flex()
                                .items_center()
                                .gap(px(9.))
                                .when(account.can_edit_connection(), |row| {
                                    row.child(
                                        account_button(
                                            theme,
                                            "edit-connection",
                                            "Edit connection · e",
                                            crate::model::settings::EDIT_CONNECTION_KEY,
                                            false,
                                            false,
                                            live && selected,
                                            cx,
                                        )
                                        .opacity(if selected { 1. } else { 0. }),
                                    )
                                })
                                .when(account.disconnected && !account.removing, |row| {
                                    row.child(
                                        account_button(
                                            theme,
                                            "reconnect-account",
                                            "Reconnect",
                                            KeyId::Enter,
                                            false,
                                            false,
                                            live && selected,
                                            cx,
                                        )
                                        .opacity(if selected { 1. } else { 0. }),
                                    )
                                })
                                .when(account.can_remove(), |row| {
                                    let button = account_button(
                                        theme,
                                        "remove-account",
                                        match (restore, recover) {
                                            (true, _) => "Restore",
                                            (_, true) => "Finish deleting",
                                            _ => "Remove · d",
                                        },
                                        crate::model::settings::REMOVE_ACCOUNT_KEY,
                                        false,
                                        !restore,
                                        live && selected,
                                        cx,
                                    );
                                    row.child(
                                        button
                                            .when(broken, |button| {
                                                button.w(px(BROKEN_FILE_BUTTON_WIDTH)).text_center()
                                            })
                                            .opacity(if selected { 1. } else { 0. }),
                                    )
                                })
                                .when(editable_file, |row| {
                                    row.child(
                                        trailing(theme, "↗", selected)
                                            .w(px(BROKEN_FILE_LINK_WIDTH))
                                            .text_right(),
                                    )
                                });
                        let held = account.held_changes > 0 && account.can_edit_connection();
                        let reveal = view
                            .held_actions
                            .as_ref()
                            .filter(|(path, _, _)| live && selected && *path == account.path)
                            .and_then(|(_, _, glide)| *glide)
                            .map_or(if held { 1. } else { 0. }, |glide| {
                                glide.value(now) / HELD_ACTION_SLIDE
                            });
                        control = control
                            .child(account_label(theme, account, status, selected))
                            .child(div().flex_none().flex().flex_col().items_end().gap(px(2.))
                                // Reserve the lower button slot even when there are no held writes.
                                .when(account.can_edit_connection(), |actions| actions.h(px(56.)))
                                .child(actions)
                                .when(selected && (held || reveal > 0.), |actions| {
                                    let button = |id, title, key, destructive, cx: &mut Context<Inbox>| {
                                        account_button(theme, id, title, key, false, destructive, live && held, cx)
                                            .py(px(3.))
                                    };
                                    actions.child(div().flex().gap(px(9.))
                                        .relative()
                                        .top(px(HELD_ACTION_SLIDE * (1. - reveal)))
                                        .opacity(reveal)
                                        .child(button("resend-held", "Resend · r", nav::RESEND_CHANGES_KEY, false, cx))
                                        .child(button("discard-held", "Discard · x", nav::DISCARD_CHANGES_KEY, true, cx)))
                                }));
                    }
                } else if let Row::Value(preference) = setting {
                    control = control.py(px(VALUE_ROW_PADDING));
                    let reading_note = has_reading_note(setting);
                    let state = preference.display(view.snapshot.values);
                    let note = preference_note(&view.snapshot, preference, &state, width);
                    let previous = view.value_fade(now);
                    let changed = previous.and_then(|(snapshot, outgoing, incoming)| {
                        let old = preference.display(snapshot.values);
                        (old != state).then_some((old, outgoing, incoming))
                    });
                    let old_note = previous.and_then(|(snapshot, outgoing, incoming)| {
                        let old = preference.display(snapshot.values);
                        let old = preference_note(snapshot, preference, &old, width);
                        (old != note).then_some((old, outgoing, incoming))
                    });
                    let opacity = if selected {
                        motion::progress(view.chevrons.as_ref(), now)
                    } else {
                        0.
                    };
                    let incoming = changed.as_ref().map_or(1., |(_, _, incoming)| *incoming);
                    let value = div()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .text_center()
                        .child(value_text(theme, state, selected).opacity(incoming))
                        .when_some(changed, |value, (old, outgoing, _)| {
                            value.child(
                                value_text(theme, old, selected)
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .right_0()
                                    .opacity(outgoing),
                            )
                        });
                    control = control
                        .child(
                            row_label(theme, preference.label(), None::<&str>, selected)
                                .when(reading_note, |label| {
                                    label.line_height(px(reading_label_line_height(theme.ui_px)))
                                })
                                .child({
                                    let incoming =
                                        old_note.as_ref().map_or(1., |(_, _, incoming)| *incoming);
                                    let render = |(text, alert): (String, bool)| {
                                        div()
                                            .text_size(px(12.))
                                            .line_height(px(NOTE_LINE_HEIGHT))
                                            .when(reading_note, |text| {
                                                text.line_clamp(READING_NOTE_LINES).text_ellipsis()
                                            })
                                            .text_color(rgb(if alert {
                                                theme.error
                                            } else if selected {
                                                theme.on_selection_dim
                                            } else {
                                                theme.dimmed
                                            }))
                                            .child(text)
                                    };
                                    div()
                                        .relative()
                                        .when(reading_note, |slot| {
                                            slot.min_h(px(READING_NOTE_HEIGHT))
                                        })
                                        .child(render(note).opacity(incoming))
                                        .when_some(old_note, |note, (old, outgoing, _)| {
                                            note.child(
                                                render(old)
                                                    .absolute()
                                                    .top_0()
                                                    .left_0()
                                                    .right_0()
                                                    .opacity(outgoing),
                                            )
                                        })
                                }),
                        )
                        .child(value_picker(
                            theme,
                            (index, selected, live),
                            value_column_width(preference, theme, window),
                            value,
                            opacity,
                            cx,
                        ));
                } else if let Row::Ai(feature) = setting {
                    let row_view =
                        ai::row_view(&view.ai, view.harnesses.as_ref(), feature, width < 560.);
                    // With nothing to run a feature, its value can't change.
                    let runnable = !view.harnesses.as_ref().is_some_and(|harnesses| {
                        harnesses.config.is_ok() && ai::options(Some(harnesses)).is_empty()
                    });
                    let opacity = if selected && runnable {
                        motion::progress(view.chevrons.as_ref(), now)
                    } else {
                        0.
                    };
                    let blocked = row_view.state == ai::RowState::Blocked;
                    control = control
                        .py(px(VALUE_ROW_PADDING))
                        // One line, so a long harness name never moves the rows below;
                        // the reason nothing is sent reads as a warning.
                        .child(
                            row_label(theme, ai::label(feature), None::<String>, selected).child(
                                div()
                                    .text_size(px(12.))
                                    .line_height(px(15.))
                                    .truncate()
                                    .when(blocked, |line| line.font_weight(FontWeight::SEMIBOLD))
                                    .text_color(rgb(if blocked {
                                        theme.error
                                    } else if row_view.state == ai::RowState::On
                                        && row_view.description.starts_with("Sends text off")
                                    {
                                        remote_tint(theme)
                                    } else if selected {
                                        theme.on_selection_dim
                                    } else {
                                        theme.dimmed
                                    }))
                                    .child(
                                        if row_view.description == ai::BLOCKED_READ && !selected {
                                            ai::BLOCKED_READ_SHORT.to_owned()
                                        } else {
                                            row_view.description.clone()
                                        },
                                    ),
                            ),
                        )
                        .child(
                            value_picker(
                                theme,
                                (index, selected, live),
                                px(200.),
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_center()
                                    .child(ai_value(theme, &row_view, selected)),
                                opacity,
                                cx,
                            )
                            .max_w(gpui::relative(0.47)),
                        );
                } else if setting == Row::AiSearch {
                    control = control
                        .child(row_label(
                            theme,
                            "Semantic search",
                            Some(ai::SEARCH),
                            selected,
                        ))
                        .child(trailing(theme, "›", selected));
                } else if setting == Row::PanelHarness {
                    let (label, detail) = view
                        .harnesses
                        .as_ref()
                        .map_or(("Checking…", None), HarnessSettings::display);
                    let fade = view
                        .harness_fade
                        .as_ref()
                        .and_then(|(label, detail, fade)| {
                            let (outgoing, incoming) = fade.frame(now)?;
                            Some((label, *detail, outgoing, incoming))
                        });
                    let incoming = fade.map_or(1., |(_, _, _, incoming)| incoming);
                    let value = div()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .text_center()
                        .child(harness_value(theme, label, detail, selected).opacity(incoming))
                        .when_some(fade, |value, (label, detail, outgoing, _)| {
                            value.child(
                                harness_value(theme, label, detail, selected)
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .right_0()
                                    .opacity(outgoing),
                            )
                        });
                    let opacity = if selected {
                        motion::progress(view.chevrons.as_ref(), now)
                    } else {
                        0.
                    };
                    control = control
                        .py(px(VALUE_ROW_PADDING))
                        .child(row_label(
                            theme,
                            "Panel harness",
                            Some("Used for the next agent session."),
                            selected,
                        ))
                        .child(
                            value_picker(
                                theme,
                                (index, selected, live),
                                px(142.),
                                value,
                                opacity,
                                cx,
                            )
                            .max_w(gpui::relative(0.47)),
                        );
                } else {
                    let (label, description, suffix, info) = match setting {
                        Row::AccountSetup => {
                            ("Add account", "Connect via Bridge or IMAP.", "›", false)
                        }
                        Row::WriteBack => {
                            let enabled = view
                                .accounts
                                .iter()
                                .any(|account| account.active && account.write_back);
                            (
                                "Send changes to server",
                                if enabled {
                                    "Updates mail on the server."
                                } else {
                                    "Changes stay in Fell."
                                },
                                if enabled { "On" } else { "Off" },
                                false,
                            )
                        }
                        Row::EditAccount => (
                            "Edit account file",
                            "Set display names and Markdown signatures.",
                            "↗",
                            false,
                        ),
                        Row::ImportIdentities => (
                            "Import sender addresses",
                            "Review addresses found in delivery history.",
                            "›",
                            false,
                        ),
                        Row::EffectiveBindings => (
                            "Effective bindings",
                            "Shortcuts for this session.",
                            "›",
                            false,
                        ),
                        Row::EditKeymap => (
                            "Edit keymap.toml",
                            "Reopen Fell to apply leader changes.",
                            "↗",
                            false,
                        ),
                        Row::InstallModel => (
                            if view.model == ModelStatus::NeedsRepair {
                                "Reinstall local model"
                            } else {
                                "Install local model"
                            },
                            "Download from Hugging Face.",
                            "",
                            true,
                        ),
                        Row::RemoveModel => (
                            "Remove local model",
                            "Return to keyword search.",
                            "›",
                            false,
                        ),
                        Row::EditAgentHarnesses => (
                            "Edit agent harnesses",
                            "Set commands, working folders and environment in agents.toml.",
                            "↗",
                            false,
                        ),
                        Row::ManageAgents => (
                            "Open Agents",
                            "Review connected agents and access.",
                            "›",
                            false,
                        ),
                        Row::Value(_)
                        | Row::PanelHarness
                        | Row::Account(_)
                        | Row::RemoveAccount
                        | Row::EditConnection
                        | Row::ReconnectAccount
                        | Row::ResendChanges
                        | Row::DiscardChanges
                        | Row::Ai(_)
                        | Row::AiSearch => unreachable!(),
                    };
                    let suffix = if info {
                        div()
                            .flex_none()
                            .text_size(px(13.))
                            .text_color(rgb(if selected {
                                theme.on_selection_dim
                            } else {
                                theme.dimmed
                            }))
                            .child(embeddings::megabytes(MODEL.download_bytes()))
                    } else {
                        trailing(theme, suffix, selected)
                    };
                    control = control
                        .when(
                            matches!(
                                setting,
                                Row::WriteBack | Row::EditAccount | Row::ImportIdentities
                            ),
                            |row| row.pl(px(26.)),
                        )
                        .child(row_label(theme, label, Some(description), selected))
                        .child(suffix);
                }
                body = if setting == Row::ImportIdentities {
                    body.child(div().child(control).child(sender_identities(theme, view)))
                } else {
                    body.child(control)
                };
            }

            details = match section {
                Section::Search => {
                    let (status, description) = view.model.status();
                    let (message, alert) = view
                        .model_notice
                        .as_ref()
                        .map_or((description, false), |(message, alert)| {
                            (message.as_str(), *alert)
                        });
                    Some(detail(
                        theme,
                        status,
                        message,
                        alert,
                        session.settings_nav.rows(section).next().is_some(),
                    ))
                }
                Section::Ai => Some(detail(
                    theme,
                    format!("For {}", session.account_email),
                    if view.harnesses.as_ref().is_some_and(|harnesses| {
                        harnesses.config.is_ok() && ai::options(Some(harnesses)).is_empty()
                    }) {
                        ai::INTRO_NO_HARNESS
                    } else {
                        ai::INTRO
                    },
                    false,
                    true,
                )),
                _ => None,
            };
        }
        Page::Bindings => {
            let mut rows = 0;
            for (action, keys) in nav::bindings(&session.keymap) {
                rows += 1;
                body = body.child(
                    div()
                        .h(px(BINDING_ROW_HEIGHT))
                        .flex_none()
                        .px(px(10.))
                        .py(px(5.))
                        .flex()
                        .items_center()
                        .gap(px(space::SM))
                        .child(row_label(theme, action.label(), None::<&str>, false))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .justify_end()
                                .gap(px(space::XS))
                                .max_w(gpui::relative(0.57))
                                .children(keys.split(" · ").map(|keys| {
                                    div()
                                        .px(px(5.))
                                        .py(px(2.))
                                        .rounded_sm()
                                        .border_1()
                                        .border_color(rgb(theme.border))
                                        .font_family_opt(theme.mono_family.clone())
                                        .text_color(rgb(theme.dimmed))
                                        .text_size(px(12.))
                                        .whitespace_nowrap()
                                        .child(keys.to_owned())
                                })),
                        ),
                );
            }
            let scrollable =
                rows as f32 * BINDING_ROW_HEIGHT + HEADER_HEIGHT + BODY_PADDING + 2. - height;
            let offset = if live {
                f32::from(view.scroll.offset().y)
            } else {
                0.
            };
            binding_edges = (offset < -1., scrollable + offset > 1.);
        }
        Page::IdentityImport => match &view.identity_candidates {
            Some(Ok(candidates)) if !candidates.is_empty() => {
                body = body.child(
                    div()
                        .px(px(10.))
                        .py(px(6.))
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(rgb(theme.dimmed))
                        .child("Found in delivered mail. Selected addresses go into this account’s file."),
                );
                for (index, candidate) in candidates.iter().enumerate() {
                    let label = crate::present::display_safe(&candidate.address);
                    let focused = selected == index;
                    let mark = if focused {
                        theme.on_selection
                    } else if candidate.selected {
                        theme.accent
                    } else {
                        theme.dimmed
                    };
                    body = body.child(
                        row(
                            theme,
                            index,
                            selected == index,
                            live,
                            IDENTITY_ROW_HEIGHT,
                            cx,
                        )
                        .child(
                            div()
                                .flex_none()
                                .size(px(16.))
                                .rounded_sm()
                                .border_1()
                                .border_color(rgb(mark))
                                .text_color(rgb(mark))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(12.))
                                .line_height(px(14.))
                                .when(candidate.selected, |box_| box_.child("✓")),
                        )
                        .child(row_label(
                            theme,
                            label,
                            None::<&str>,
                            focused,
                        )),
                    );
                }
                let count = candidates
                    .iter()
                    .filter(|candidate| candidate.selected)
                    .count();
                let label = if view.importing_identities {
                    "Importing…".to_string()
                } else if count == 0 {
                    "Import selected addresses".to_string()
                } else {
                    format!("Import selected addresses ({count})")
                };
                body = body.child(
                    row(
                        theme,
                        candidates.len(),
                        selected == candidates.len(),
                        live && count > 0 && !view.importing_identities,
                        IDENTITY_ROW_HEIGHT,
                        cx,
                    )
                    .child(row_label(
                        theme,
                        label,
                        None::<&str>,
                        selected == candidates.len(),
                    )),
                );
            }
            state => {
                let label = match state {
                    None => "Reading delivery history…",
                    Some(Ok(_)) => "No new addresses in delivery history",
                    Some(Err(error)) => error,
                };
                body = body.child(
                    div()
                        .p_2()
                        .text_color(rgb(theme.dimmed))
                        .child(label.to_string()),
                );
            }
        },
        Page::ConfirmAccountRemoval { delete, kind } => {
            let (message, choice, destructive) = match (delete, kind) {
                (_, AccountRemovalKind::BrokenFile) => (
                    "Delete this unreadable account file.".into(),
                    None,
                    Some(("Delete file · y", KeyId::Char('y'))),
                ),
                (true, AccountRemovalKind::Interrupted { .. }) => (
                    format!(
                        "Permanently delete the remaining local mail and drafts for {account_name}?"
                    ),
                    None,
                    Some(("Finish deleting · y", KeyId::Char('y'))),
                ),
                (false, AccountRemovalKind::Interrupted { can_restore }) => (
                    if can_restore {
                        format!("You can restore local mail for {account_name}.")
                    } else {
                        format!("Local mail for {account_name} can no longer be restored.")
                    },
                    can_restore.then_some("Restore local mail"),
                    Some(("Finish deleting · f", KeyId::Char('f'))),
                ),
                (true, AccountRemovalKind::Account) | (_, AccountRemovalKind::Disconnected) => (
                    format!(
                        "Delete the downloaded mail and drafts for {account_name} from this device?"
                    ),
                    None,
                    Some(("Delete local mail · y", KeyId::Char('y'))),
                ),
                (false, AccountRemovalKind::Account) => (
                    format!("Disconnect {account_name} and revoke its agent access."),
                    Some("Keep local mail"),
                    Some(("Delete local mail · d", KeyId::Char('d'))),
                ),
            };
            body = body.child(
                div()
                    .px(px(10.))
                    .py(px(6.))
                    .text_size(px(13.))
                    .line_height(px(19.))
                    .child(message),
            );
            footer = Some(
                div()
                    .flex_none()
                    .flex()
                    .justify_end()
                    .flex_wrap()
                    .gap(px(space::SM))
                    .p(px(space::MD))
                    .border_t_1()
                    .border_color(rgb(theme.border))
                    .child(account_button(
                        theme,
                        "cancel-remove",
                        "Cancel",
                        KeyId::Escape,
                        false,
                        false,
                        live,
                        cx,
                    ))
                    .when_some(choice, |footer, label| {
                        footer.child(account_button(
                            theme,
                            "keep-mail",
                            label,
                            KeyId::Enter,
                            true,
                            false,
                            live,
                            cx,
                        ))
                    })
                    .when_some(destructive, |footer, (label, key)| {
                        footer.child(account_button(
                            theme,
                            "delete-mail",
                            label,
                            key,
                            false,
                            true,
                            live,
                            cx,
                        ))
                    }),
            );
        }
        Page::ConfirmAi { feature } => {
            let options = ai::options(view.harnesses.as_ref());
            let chosen = view.ai.chosen(&options);
            let line = |text: String, dim: bool| {
                div()
                    .px(px(10.))
                    .py(px(3.))
                    .text_size(px(13.))
                    .line_height(px(19.))
                    .when(dim, |line| line.text_color(rgb(theme.dimmed)))
                    .child(text)
            };
            body = match chosen {
                Some(option) => body
                    .child(
                        row(theme, 0, true, false, SECTION_ROW_HEIGHT, cx)
                            .py(px(VALUE_ROW_PADDING))
                            .child(row_label(theme, "Harness", Some(ai::HARNESS_NOTE), true))
                            .child(value_picker(
                                theme,
                                (0, true, live),
                                px(200.),
                                div().flex_1().min_w_0().text_center().child(ai_value(
                                    theme,
                                    &ai::RowView {
                                        state: ai::RowState::On,
                                        description: String::new(),
                                        value: option.name.clone(),
                                        detail: Some(ai::option_detail(option).into()),
                                    },
                                    true,
                                )),
                                1.,
                                cx,
                            )),
                    )
                    .child(line(ai::statement(feature, option), false).pt(px(space::MD)))
                    .child(line(ai::destination(option.locality).into(), false).when(
                        option.locality == fell_api::ai::Locality::Remote,
                        |line| {
                            line.font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(remote_tint(theme)))
                        },
                    ))
                    // Read covers the whole mailbox; for a remote harness that
                    // carries the same weight as mail leaving the computer.
                    .children(view.ai.read_note(option).map(|note| {
                        line(note, false).when(
                            option.locality == fell_api::ai::Locality::Remote,
                            |line| {
                                line.font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(remote_tint(theme)))
                            },
                        )
                    }))
                    .child(line(ai::NEVER_SENT.into(), true))
                    .child(line(ai::KEPT_LOCALLY.into(), true)),
                None => body.child(line(ai::NO_HARNESS.into(), false).text_color(rgb(theme.error))),
            };
            footer = Some(
                div()
                    .flex_none()
                    .flex()
                    .justify_end()
                    .gap(px(space::SM))
                    .p(px(space::MD))
                    .border_t_1()
                    .border_color(rgb(theme.border))
                    .child(confirm_button(theme, "Cancel", false, live, cx))
                    // A blocked feature that is on can be turned off from here.
                    .when(session.settings_nav.ai_confirm_on, |footer| {
                        footer.child(account_button(
                            theme,
                            "turn-off-ai",
                            "Turn off · d",
                            KeyId::Char(nav::TURN_OFF_AI_KEY),
                            false,
                            false,
                            live,
                            cx,
                        ))
                    })
                    .when_some(chosen, |footer, option| {
                        footer.child(confirm_button(
                            theme,
                            if view.ai.read_note(option).is_some() {
                                "Turn on and allow Read  ·  y"
                            } else {
                                "Turn on  ·  y"
                            },
                            true,
                            live,
                            cx,
                        ))
                    }),
            );
        }
        Page::ConfirmModel { install } => {
            body = body.child(if install {
                install_plan(theme, view.model_root.as_deref())
            } else {
                div().px(px(10.)).py(px(6.)).text_size(px(13.)).line_height(px(19.))
                    .child("Fell will remove the local model files. Your mail stays on this device. Reopen Fell to return to keyword search.")
            });
            footer = Some(
                div()
                    .flex_none()
                    .flex()
                    .justify_end()
                    .gap(px(space::SM))
                    .p(px(space::MD))
                    .border_t_1()
                    .border_color(rgb(theme.border))
                    .child(confirm_button(theme, "Cancel", false, live, cx))
                    .child(confirm_button(
                        theme,
                        if install {
                            "Download  ·  y"
                        } else {
                            "Remove  ·  y"
                        },
                        true,
                        live,
                        cx,
                    )),
            );
        }
    }
    div()
        .relative()
        .w(px(CARD_WIDTH))
        .max_w(gpui::relative(0.94))
        .h(px(height))
        .bg(rgb(theme.surface))
        .border_1()
        .border_color(rgb(theme.border))
        .map(|card| crate::elevation::panel(card, theme))
        .flex()
        .flex_col()
        .overflow_hidden()
        .text_color(rgb(theme.foreground))
        .when(live, |card| {
            card.on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
        })
        .child(header)
        .children(details.map(|details| details.opacity(content_opacity)))
        .child(body.opacity(content_opacity))
        .children(footer)
        .when(binding_edges.0, |card| {
            card.child(super::help::edge(theme, true, 32.).top(px(HEADER_HEIGHT)))
        })
        .when(binding_edges.1, |card| {
            card.child(super::help::edge(theme, false, 44.))
        })
}

fn account_label(
    theme: &theme::Theme,
    account: &AccountRow,
    status: String,
    selected: bool,
) -> gpui::Div {
    let (muted, fill) = if selected {
        (theme.on_selection_dim, theme.selection)
    } else {
        (theme.dimmed, theme.surface)
    };
    let muted = theme::account_detail_color(muted, fill);
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .child(
            div()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .when(account.link_damaged, |title| {
                    title.text_color(rgb(theme.error))
                })
                .child(crate::present::display_safe(&account.name)),
        )
        .when(account.link_damaged, |row| {
            row.child(
                div()
                    .text_size(px(12.))
                    .line_height(px(14.))
                    .text_color(rgb(muted))
                    .child(fell_core::accounts::MAILBOX_LINK_RECOVERY),
            )
        })
        .children(
            account
                .email
                .as_deref()
                .filter(|email| !email.eq_ignore_ascii_case(&account.name))
                .map(|email| {
                    div()
                        .truncate()
                        .text_size(px(12.))
                        .line_height(px(15.))
                        .text_color(rgb(muted))
                        .child(crate::present::display_safe(email))
                }),
        )
        .child(
            div()
                .when(account.link_damaged, |detail| {
                    detail.line_clamp(2).text_ellipsis()
                })
                .when(!account.link_damaged, |detail| detail.truncate())
                .text_size(px(12.))
                .line_height(px(if account.link_damaged { 13. } else { 15. }))
                .text_color(rgb(if account.alert && !account.link_damaged {
                    theme.error
                } else {
                    muted
                }))
                .child(status),
        )
}

fn sender_identities(theme: &theme::Theme, view: &View) -> gpui::Div {
    div()
        .pl(px(26.))
        .child(
            div()
                .h(px(28.))
                .flex()
                .items_center()
                .text_color(rgb(theme.dimmed))
                .text_size(px(12.))
                .child("Sender identities"),
        )
        .children(view.identities.iter().enumerate().map(|(index, identity)| {
            let named = !identity.name.is_empty();
            div()
                .h(px(IDENTITY_ROW_HEIGHT))
                .flex()
                .items_center()
                .gap_2()
                .pr(px(10.))
                .child(row_label(
                    theme,
                    crate::present::display_safe(if named {
                        &identity.name
                    } else {
                        &identity.address
                    }),
                    named.then(|| crate::present::display_safe(&identity.address)),
                    false,
                ))
                .when(index == 0, |row| {
                    row.child(
                        div()
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(rgb(theme.dimmed))
                            .child("Default"),
                    )
                })
        }))
}

#[allow(clippy::too_many_arguments)]
fn account_button(
    theme: &theme::Theme,
    id: &'static str,
    title: &'static str,
    key: KeyId,
    focused: bool,
    destructive: bool,
    live: bool,
    cx: &mut Context<Inbox>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px(px(9.))
        .py(px(5.))
        .flex_none()
        .rounded_md()
        .border_1()
        .border_color(rgb(theme.border))
        .text_size(px(12.))
        .line_height(px(16.))
        .whitespace_nowrap()
        .text_color(rgb(if destructive {
            theme::account_detail_color(theme.error, theme.selection)
        } else {
            theme.on_selection
        }))
        .when(focused, |button| button.bg(rgb(theme.selection)))
        .when(live, |button| {
            button.cursor_pointer().on_mouse_down(
                MouseButton::Left,
                cx.listener(move |inbox, _, _, cx| {
                    if inbox.session.overlay == Overlay::Settings {
                        cx.stop_propagation();
                        inbox.settings_click(inbox.session.settings_nav.selected, key, cx);
                    }
                }),
            )
        })
        .child(title)
}

fn install_plan(theme: &theme::Theme, root: Option<&Path>) -> gpui::Div {
    div()
        .px(px(10.))
        .py(px(space::SM))
        .flex()
        .flex_col()
        .gap(px(10.))
        .text_size(px(13.))
        .line_height(px(19.))
        .child(
            div()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(format!(
                    "Hugging Face · {}",
                    embeddings::megabytes(MODEL.download_bytes())
                )))
                .child(div().text_color(rgb(theme.dimmed)).child(MODEL.title)),
        )
        .child(
            div()
                .p(px(space::SM))
                .rounded_sm()
                .border_1()
                .border_color(rgb(theme.border))
                .font_family_opt(theme.mono_family.clone())
                .text_size(px(12.))
                .children(MODEL.files().into_iter().map(|file| {
                    let (start, end) = file.sha256.split_at(8);
                    let end = &end[end.len() - 8..];
                    div()
                        .py(px(3.))
                        .child(div().child(format!(
                            "{} · {}",
                            file.name,
                            embeddings::megabytes(file.bytes)
                        )))
                        .child(
                            div()
                                .whitespace_nowrap()
                                .text_color(rgb(theme.dimmed))
                                .child(format!("SHA-256 {start}…{end}")),
                        )
                })),
        )
        .child(
            div()
                .text_color(rgb(theme.dimmed))
                .child(format!("License · {}", MODEL.license))
                .children(root.map(|root| {
                    div().child(format!(
                        "Saved to {} (owner-only)",
                        model_dir(&MODEL, root).display()
                    ))
                })),
        )
        .child(div().child(embeddings::INSTALL_EFFECT.replace('\n', " ")))
}

fn detail(
    theme: &theme::Theme,
    title: impl Into<gpui::SharedString>,
    explanation: &str,
    alert: bool,
    rows_follow: bool,
) -> gpui::Div {
    div()
        .flex_none()
        .px(px(20.))
        .py(px(13.))
        .when(rows_follow, |summary| {
            summary.border_b_1().border_color(rgb(theme.border))
        })
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .truncate()
                .child(title.into()),
        )
        .child(
            div()
                .text_size(px(12.))
                .line_height(px(17.))
                .text_color(rgb(if alert { theme.error } else { theme.dimmed }))
                .child(explanation.to_owned()),
        )
}

fn row(
    theme: &theme::Theme,
    index: usize,
    selected: bool,
    clickable: bool,
    height: f32,
    cx: &mut Context<Inbox>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(gpui::ElementId::named_usize("settings-row", index))
        .debug_selector(|| format!("settings-row-{index}"))
        .min_h(px(height))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(9.))
        .px(px(10.))
        .rounded_md()
        .when(selected, |row| {
            row.bg(rgb(theme.selection))
                .text_color(rgb(theme.on_selection))
        })
        .when(clickable, |row| {
            row.cursor_pointer().on_mouse_down(
                MouseButton::Left,
                cx.listener(move |inbox, _, _, cx| {
                    cx.stop_propagation();
                    inbox.settings_click(index, crate::keymap::KeyId::Enter, cx);
                }),
            )
        })
}

fn row_label(
    theme: &theme::Theme,
    label: impl Into<gpui::SharedString>,
    description: Option<impl Into<gpui::SharedString>>,
    selected: bool,
) -> gpui::Div {
    div()
        .min_w(px(0.))
        .flex_1()
        .flex()
        .flex_col()
        .justify_center()
        .child(
            div()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .child(label.into()),
        )
        .when_some(description, |label, description| {
            label.child(
                div()
                    .text_size(px(12.))
                    .line_height(px(15.))
                    .text_color(rgb(if selected {
                        theme.on_selection_dim
                    } else {
                        theme.dimmed
                    }))
                    .child(description.into()),
            )
        })
}

fn preference_note(
    snapshot: &Snapshot,
    preference: settings::Preference,
    state: &str,
    width: f32,
) -> (String, bool) {
    let invalid = snapshot.invalid.iter().find(|(key, _)| *key == preference);
    match invalid {
        Some(_) if width < 320. => (format!("Invalid · using {state}"), true),
        Some((_, value)) => (format!("{value} isn't valid · using {state}"), true),
        // One pane shows at a time below the narrow width.
        None if preference == settings::Preference::PaneSplit
            && width < crate::present::NARROW_WIDTH =>
        {
            ("Applies when both panes show.".to_owned(), false)
        }
        None => (preference.description(snapshot.values).to_owned(), false),
    }
}

// Measure with the inbox font. Each label keeps the same column through
// the fade, including values that came from a manual edit of settings.toml.
fn value_column_width(
    preference: settings::Preference,
    theme: &theme::Theme,
    window: &Window,
) -> gpui::Pixels {
    use settings::Preference::*;

    let samples: &[&str] = match preference {
        Theme => &["Follow desktop", "Dark", "Light"],
        FontSize => &["System", "18 px"],
        Density => &["Compact", "Comfortable", "Spacious"],
        PaneSplit => &["Automatic", "52%"],
        AgentPanelWidth => &["Automatic", "560 px"],
        ReduceMotion => &["Follow desktop", "On", "Off"],
        TouchpadMomentum => &["On", "Off"],
        ReadDwell => &["Immediately", "10000 ms"],
        WebViewDefault => &["Automatic", "Simple view"],
        RemoteImages => &["Show prompt", "Hide prompt"],
        WhichKey => &["Immediately", "5000 ms"],
        Notifications => &["Sender + subject", "Private", "Off"],
    };
    let text_width = samples
        .iter()
        .map(|sample| super::bar_px(window, sample, VALUE_TEXT_SIZE, theme.ui_family.as_ref()))
        .fold(0., f32::max);
    px((text_width.ceil() + 2. * CHEVRON_WIDTH + 2.).clamp(56., 142.))
}

/// Room under a two-line harness value.
const DETAIL_PAD_PX: f32 = space::XS;

/// Mail leaving the computer: warmer than the star colour, short of an error.
fn remote_tint(theme: &theme::Theme) -> u32 {
    theme::mix(theme.star, theme.error, 0.35)
}

/// An AI feature's value: Off is quiet, On is the harness in the accent colour,
/// and a harness that can't run yet is marked as such.
fn ai_value(theme: &theme::Theme, view: &ai::RowView, selected: bool) -> gpui::Div {
    use ai::RowState;
    let dim = if selected {
        theme.on_selection_dim
    } else {
        theme.dimmed
    };
    let (color, weight) = match view.state {
        RowState::On if selected => (theme.on_selection_accent, FontWeight::SEMIBOLD),
        RowState::On => (theme.accent, FontWeight::SEMIBOLD),
        RowState::Blocked => (theme.error, FontWeight::MEDIUM),
        RowState::Off | RowState::Loading => (dim, FontWeight::NORMAL),
    };
    div()
        .h(px((VALUE_TEXT_SIZE * 1.35).ceil()
            + NOTE_LINE_HEIGHT
            + DETAIL_PAD_PX))
        .when(view.detail.is_some(), |value| value.pb(px(DETAIL_PAD_PX)))
        .flex()
        .flex_col()
        .justify_center()
        .child(
            div()
                .text_size(px(VALUE_TEXT_SIZE))
                .font_weight(weight)
                .text_color(rgb(color))
                .truncate()
                .child(view.value.clone()),
        )
        .children(view.detail.clone().map(|detail| {
            // Only a feature that is on and sending is tinted and bold.
            let remote = detail.contains("remote") && view.state == RowState::On;
            div()
                .h(px(NOTE_LINE_HEIGHT))
                .line_height(px(NOTE_LINE_HEIGHT))
                .text_size(px(11.))
                // Leaving the computer gets a quiet warm tint; local stays plain.
                .text_color(rgb(match view.state {
                    RowState::Blocked => theme.error,
                    _ if remote => remote_tint(theme),
                    _ => dim,
                }))
                .when(remote, |line| line.font_weight(FontWeight::SEMIBOLD))
                .truncate()
                .child(detail)
        }))
}

fn harness_value(
    theme: &theme::Theme,
    label: &str,
    detail: Option<&'static str>,
    selected: bool,
) -> gpui::Div {
    // A fixed height with the content centred, so a one-line value sits on
    // the chevrons' line and a two-line value doesn't change the pill.
    let dim = if selected {
        theme.on_selection_dim
    } else {
        theme.dimmed
    };
    // The detail line's glyphs sit high in their line, so two lines get
    // room below to sit as far from the outline as from the top.
    div()
        .h(px((VALUE_TEXT_SIZE * 1.35).ceil()
            + NOTE_LINE_HEIGHT
            + DETAIL_PAD_PX))
        .when(detail.is_some(), |value| value.pb(px(DETAIL_PAD_PX)))
        .flex()
        .flex_col()
        .justify_center()
        .child(
            // A choice that can't run isn't drawn in the accent colour.
            value_text(theme, label.to_owned(), selected)
                .when(detail.is_some(), |text| text.text_color(rgb(dim))),
        )
        .children(detail.map(|detail| {
            div()
                .h(px(NOTE_LINE_HEIGHT))
                .line_height(px(NOTE_LINE_HEIGHT))
                .text_size(px(11.))
                .text_color(rgb(dim))
                .truncate()
                .child(detail)
        }))
}

fn value_picker(
    theme: &theme::Theme,
    (index, selected, live): (usize, bool, bool),
    width: gpui::Pixels,
    value: gpui::Div,
    opacity: f32,
    cx: &mut Context<Inbox>,
) -> gpui::Div {
    div()
        .relative()
        .w(width)
        .flex_none()
        .flex()
        .items_center()
        .when(selected, |column| {
            column.child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded_full()
                    .border_1()
                    .border_color(rgb(theme::mix(theme.selection, theme.on_selection, 0.15)))
                    .opacity(opacity),
            )
        })
        .child(chevron(theme, index, true, live && selected, opacity, cx))
        .child(value)
        .child(chevron(theme, index, false, live && selected, opacity, cx))
}

fn chevron(
    theme: &theme::Theme,
    index: usize,
    previous: bool,
    live: bool,
    opacity: f32,
    cx: &mut Context<Inbox>,
) -> gpui::Stateful<gpui::Div> {
    use crate::keymap::KeyId;

    div()
        .id(if previous {
            "previous-value"
        } else {
            "next-value"
        })
        .w(px(CHEVRON_WIDTH))
        .flex_none()
        .text_center()
        .text_size(px(12.))
        .text_color(rgb(theme.on_selection_accent))
        .opacity(opacity)
        .when(live, |control| {
            control.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |inbox, _, _, cx| {
                    cx.stop_propagation();
                    inbox.settings_click(
                        index,
                        if previous { KeyId::Left } else { KeyId::Right },
                        cx,
                    );
                }),
            )
        })
        .child(if previous { "‹" } else { "›" })
}

fn trailing(
    theme: &theme::Theme,
    text: impl Into<gpui::SharedString>,
    selected: bool,
) -> gpui::Div {
    value_text(theme, text, selected)
        .max_w(gpui::relative(0.47))
        .flex_none()
}

fn value_text(
    theme: &theme::Theme,
    text: impl Into<gpui::SharedString>,
    selected: bool,
) -> gpui::Div {
    div()
        .text_size(px(VALUE_TEXT_SIZE))
        .text_color(rgb(if selected {
            theme.on_selection_accent
        } else {
            theme.accent
        }))
        .truncate()
        .child(text.into())
}

fn confirm_button(
    theme: &theme::Theme,
    text: &'static str,
    confirm: bool,
    live: bool,
    cx: &mut Context<Inbox>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(if confirm {
            "settings-confirm"
        } else {
            "settings-cancel"
        })
        .px(px(10.))
        .py(px(5.))
        .rounded_md()
        .border_1()
        .border_color(rgb(theme.border))
        .when(confirm, |button| {
            button
                .bg(rgb(theme.selection))
                .border_color(rgb(theme.accent))
                .text_color(rgb(theme.on_selection))
        })
        .when(live, |button| {
            button.cursor_pointer().on_mouse_down(
                MouseButton::Left,
                cx.listener(move |inbox, _, _, cx| {
                    if inbox.session.overlay != Overlay::Settings {
                        return;
                    }
                    cx.stop_propagation();
                    let page = inbox.page_rows();
                    let before = inbox.before_step();
                    let step = inbox.session.on_key(
                        crate::keymap::KeyId::Char(if confirm { 'y' } else { 'n' }),
                        page,
                    );
                    inbox.settings_view.reset_scroll();
                    inbox.apply_step(step, before, cx);
                }),
            )
        })
        .child(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fell_core::NotificationMode;

    #[test]
    fn reading_rows_keep_their_bounds_when_invalid_values_are_fixed() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.toml");
        let (app, handle) = crate::view::tests::pending_inbox();
        let mut app = gpui::VisualTestContext::from_window(*handle, &app);

        for (width, font_size, expected_height) in [(1200., 15., 74.), (490., 18., 77.)] {
            app.simulate_resize(gpui::size(px(width), px(760.)));
            let mut previous = None;
            for settings in [
                "web_view_for_bulk = 'sometimes'\nremote_image_prompt = 3\n",
                "web_view_for_bulk = false\nremote_image_prompt = 3\n",
                "web_view_for_bulk = false\nremote_image_prompt = false\n",
                "web_view_for_bulk = true\nremote_image_prompt = true\n",
            ] {
                fs::write(&path, settings).unwrap();
                let snapshot = Snapshot::read(Some(&path), Values::default());
                handle
                    .update(&mut app.cx, |inbox, _, cx| {
                        inbox.session.overlay = Overlay::Settings;
                        inbox.session.settings_nav.page = Page::Section(Section::Reading);
                        inbox.session.settings_nav.selected = 1;
                        let mut theme = inbox.theme.clone();
                        theme.ui_px = font_size;
                        inbox.apply_settings(snapshot, theme, Motion::new(false), cx);
                    })
                    .unwrap();
                app.run_until_parked();
                let bounds =
                    ["settings-row-1", "settings-row-2"].map(|row| app.debug_bounds(row).unwrap());
                assert!(
                    bounds
                        .iter()
                        .all(|row| row.size.height == px(expected_height))
                );
                if let Some(previous) = previous {
                    assert_eq!(bounds, previous);
                }
                previous = Some(bounds);
            }
        }
    }

    #[test]
    fn edit_keymap_creates_and_repairs_private_permissions() {
        use std::os::unix::fs::MetadataExt;

        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("fell");
        let path = ensure_keymap(&dir).unwrap();
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        fs::write(&path, "leader = ','").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(ensure_keymap(&dir).unwrap(), path);
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert_eq!(fs::read_to_string(path).unwrap(), "leader = ','");
    }

    #[test]
    fn keymap_permissions_leave_symlink_targets_alone() {
        use std::os::unix::fs::{MetadataExt, symlink};

        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("fell");
        fs::create_dir(&dir).unwrap();
        let owned = temp.path().join("preferences.toml");
        fs::write(&owned, "leader = ','").unwrap();
        fs::set_permissions(&owned, fs::Permissions::from_mode(0o644)).unwrap();
        let path = dir.join("keymap.toml");
        symlink(&owned, &path).unwrap();
        assert_eq!(ensure_keymap(&dir).unwrap(), path);
        assert!(path.is_symlink());
        assert_eq!(fs::metadata(&owned).unwrap().mode() & 0o777, 0o644);
    }

    #[test]
    fn invalid_value_toast_clears_when_fixed_and_stays_inline_in_its_section() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.toml");
        let defaults = Values::default();
        let apply = |inbox: &mut Inbox, text, cx: &mut Context<Inbox>| {
            fs::write(&path, text).unwrap();
            let snapshot = Snapshot::read(Some(&path), defaults);
            inbox.apply_settings(snapshot, inbox.theme.clone(), Motion::new(false), cx);
        };
        let (mut app, handle) = crate::view::tests::pending_inbox();
        handle
            .update(&mut app, |inbox, _, cx| {
                inbox.session.clear_toast();
                apply(inbox, "read_dwell_ms = 'soon'", cx);
                assert!(inbox.settings_view.notice_generation.is_some());
                assert!(inbox.session.toast.is_some());
                apply(inbox, "read_dwell_ms = 500", cx);
                assert!(inbox.session.toast.is_none());

                apply(inbox, "read_dwell_ms = 'soon'", cx);
                inbox.session.show_toast("Another action", false);
                let newer = inbox.session.toast_generation();
                apply(inbox, "read_dwell_ms = 500", cx);
                assert_eq!(inbox.session.toast_generation(), newer);
                assert!(inbox.session.toast.is_some());

                inbox.session.clear_toast();
                inbox.session.overlay = Overlay::Settings;
                inbox.session.settings_nav.page = Page::Section(Section::Reading);
                apply(inbox, "read_dwell_ms = 'soon'", cx);
                assert!(inbox.session.toast.is_none());
                assert_eq!(
                    inbox.settings_view.snapshot.invalid,
                    [(settings::Preference::ReadDwell, r#""soon""#.to_owned())]
                );
            })
            .unwrap();
    }

    #[test]
    fn a_reloaded_snapshot_changes_the_running_inbox() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.toml");
        fs::write(
            &path,
            "theme = 'light'\nfont_size = 17\nreduce_motion = true\nwhich_key_ms = 0\nread_dwell_ms = 500\nnotifications = 'private'\n",
        )
        .unwrap();
        let snapshot = Snapshot::read(Some(&path), Values::default());
        let next = theme::load_with(snapshot.values);
        let (mut app, handle) = crate::view::tests::pending_inbox();
        handle
            .update(&mut app, |inbox, _, cx| {
                let selected = inbox.session.cursor_id.clone();
                inbox.apply_settings(snapshot, next, Motion::new(false), cx);
                assert_eq!(inbox.session.cursor_id, selected);
                assert!(inbox.theme.is_light());
                assert_eq!(inbox.theme.ui_px, 17.);
                assert!(!inbox.motion.motion.enabled());
                assert_eq!(inbox.session.keymap.which_key_ms, 0);
                assert_eq!(inbox.session.read_dwell_ms, 500);
                assert_eq!(
                    inbox.session.notification_mode,
                    Some(NotificationMode::Private)
                );
            })
            .unwrap();
    }
}
