//! Settings › AI: per-account consent for each AI feature and the harness it uses.
//!
//! Turning a feature on always goes through a confirmation that names the
//! harness and says what is sent. Turning it off takes one key.

use std::collections::{HashMap, HashSet};

use crate::store_actor::{AiConsent, AiFeatureSettings};
use crate::view::AccountId;
use fell_api::ai::{AiFeature, Locality};
use gpui::Context;

use super::{ConfigRequest, HarnessSettings, Inbox};
use crate::model::settings::{Page, Request};

#[derive(Default)]
pub(in crate::view) struct AiState {
    /// The account the values below belong to, once read.
    account: Option<AccountId>,
    features: HashMap<AiFeature, AiFeatureSettings>,
    /// Harnesses with Read access to this account; tasks need it to read the mail.
    readers: HashSet<String>,
    /// The newest read; an older one that answers late is dropped.
    load_generation: u64,
    /// The harness override chosen on the confirmation: `None` follows the panel.
    choice: Option<String>,
    /// Writes still on their way. Store calls run in order, so a read that
    /// starts after a write sees it, and a write's own answer updates its row.
    saving: usize,
    /// Saves started so far; a read issued before one may be stale.
    saves_started: u64,
}

/// A harness a feature can be turned on with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HarnessOption {
    /// The saved override; `None` follows the panel harness.
    pub id: Option<String>,
    /// The harness this option runs.
    pub harness_id: String,
    pub name: String,
    pub locality: Locality,
}

/// Installed harnesses, the panel's first. Harnesses that can't run aren't offered.
pub(super) fn options(harnesses: Option<&HarnessSettings>) -> Vec<HarnessOption> {
    let Some(HarnessSettings {
        config: Ok(config),
        choices,
    }) = harnesses
    else {
        return Vec::new();
    };
    let panel = config.selected();
    let locality = |id: &str| config.locality(id).unwrap_or_default();
    let mut options = Vec::new();
    if let Some(choice) = choices
        .iter()
        .find(|choice| Some(choice.id.as_str()) == panel && choice.installed)
    {
        options.push(HarnessOption {
            id: None,
            harness_id: choice.id.clone(),
            name: choice.label.clone(),
            locality: locality(&choice.id),
        });
    }
    options.extend(
        choices
            .iter()
            .filter(|choice| choice.installed && Some(choice.id.as_str()) != panel)
            .map(|choice| HarnessOption {
                id: Some(choice.id.clone()),
                harness_id: choice.id.clone(),
                name: choice.label.clone(),
                locality: locality(&choice.id),
            }),
    );
    options
}

pub(super) fn label(feature: AiFeature) -> &'static str {
    match feature {
        AiFeature::Summary => "Conversation summaries",
        AiFeature::Ask => "Ask about a conversation",
        AiFeature::Triage => "Triage suggestions",
        AiFeature::PlainEnglishSearch => "Plain-English search",
        AiFeature::DraftAssist => "Draft and rewrite",
    }
}

pub(super) fn confirm_title(feature: AiFeature) -> &'static str {
    match feature {
        AiFeature::Summary => "Turn on summaries?",
        AiFeature::Ask => "Turn on Ask?",
        AiFeature::Triage => "Turn on triage suggestions?",
        AiFeature::PlainEnglishSearch => "Turn on plain-English search?",
        AiFeature::DraftAssist => "Turn on draft and rewrite?",
    }
}

fn blurb(feature: AiFeature) -> &'static str {
    match feature {
        AiFeature::Summary => "Summarize the open conversation",
        AiFeature::Ask => "Ask the agent panel about this thread",
        AiFeature::Triage => "Suggest a category, priority and next step",
        AiFeature::PlainEnglishSearch => "Turn a plain question into a search",
        AiFeature::DraftAssist => "Draft a reply or rewrite text in Compose",
    }
}

fn what_is_sent(feature: AiFeature) -> &'static str {
    match feature {
        AiFeature::Summary => "the text of the conversation you summarize",
        AiFeature::Ask => "the text of the conversation you ask about",
        AiFeature::Triage => "the text of each conversation it triages",
        AiFeature::PlainEnglishSearch => "your search question",
        AiFeature::DraftAssist => "the draft text and the conversation you reply to",
    }
}

/// The confirmation's plain statement of where mail goes.
pub(super) fn statement(feature: AiFeature, option: &HarnessOption) -> String {
    format!("Fell sends {} to {}.", what_is_sent(feature), option.name)
}

/// Where the text goes, shown on its own line; leaving the computer is the warning.
pub(super) fn destination(locality: Locality) -> &'static str {
    match locality {
        Locality::Remote => "It leaves this computer.",
        Locality::Local => "It stays on this computer, as you set up this harness to run.",
    }
}

/// A blocked row's reason; the key that fixes it shows only on the selected row.
pub(super) const BLOCKED_READ: &str = "Can't read mail · Enter allows Read";
pub(super) const BLOCKED_READ_SHORT: &str = "Can't read mail";
pub(super) const INTRO: &str = "Each feature stays off until you turn it on here.";
pub(super) const INTRO_NO_HARNESS: &str = "No harness is installed yet. Press a for Agents.";
pub(super) const SEARCH: &str = "Uses the local model, so mail never leaves this computer";
pub(super) const NEVER_SENT: &str = "Never sent: attachment files, passwords or other credentials.";
pub(super) const KEPT_LOCALLY: &str = "Fell keeps the results in this mailbox on this computer.";
pub(super) const NO_HARNESS_NOTICE: &str = "No harness to run this.";
pub(super) const NO_HARNESS: &str = "No harness is installed to run this. Press a to open Agents.";
pub(super) const HARNESS_NOTE: &str = "Panel harness or one for this feature";

/// How a feature row reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RowState {
    Loading,
    Off,
    On,
    /// On, but the harness can't run it yet, so nothing is sent.
    Blocked,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RowView {
    pub state: RowState,
    pub description: String,
    /// The harness name, or Off.
    pub value: String,
    /// Remote, Local, or what blocks it.
    pub detail: Option<String>,
}

/// The row's description and value for the current settings.
/// `compact` drops "panel" so remote or local survives in a narrow card.
pub(super) fn row_view(
    state: &AiState,
    harnesses: Option<&HarnessSettings>,
    feature: AiFeature,
    compact: bool,
) -> RowView {
    let panel_mark = |follows_panel: bool| {
        if follows_panel && !compact {
            " · panel"
        } else {
            ""
        }
    };
    let view = |state, description: String, value: &str, detail: Option<&str>| RowView {
        state,
        description,
        value: value.to_owned(),
        detail: detail.map(str::to_owned),
    };
    if state.account.is_none() {
        return view(RowState::Loading, blurb(feature).into(), "…", None);
    }
    let settings = state.features.get(&feature).cloned().unwrap_or_default();
    if !settings.enabled {
        // Off still says where it would send, so turning it on holds no surprise.
        let detail = harnesses.and_then(|harnesses| {
            let options = options(Some(harnesses));
            let chosen = options
                .iter()
                .find(|option| option.id == settings.harness_override)
                .or(options.first())?;
            Some((
                chosen.locality,
                format!(
                    "{}{} · {}",
                    chosen.name,
                    panel_mark(chosen.id.is_none()),
                    locality_word(chosen.locality)
                ),
            ))
        });
        // Off says what turning it on would send, in the same words, dimmer.
        let description = match detail.as_ref().map(|(locality, _)| *locality) {
            Some(Locality::Remote) => "Would send text off this computer".to_owned(),
            Some(Locality::Local) => "Would keep text on this computer".to_owned(),
            None => blurb(feature).into(),
        };
        let detail = detail.map(|(_, detail)| detail);
        let detail = detail.or_else(|| {
            harnesses
                .is_some_and(|harnesses| harnesses.config.is_ok())
                .then(|| "no harness".to_owned())
        });
        return RowView {
            state: RowState::Off,
            description,
            value: "Off".into(),
            detail,
        };
    }
    let Some(HarnessSettings {
        config: Ok(config),
        choices,
    }) = harnesses
    else {
        return match harnesses {
            Some(_) => view(
                RowState::Blocked,
                "agents.toml has an error · Press a for Agents".into(),
                "On",
                None,
            ),
            None => view(
                RowState::Loading,
                "Checking the harness…".into(),
                "On",
                None,
            ),
        };
    };
    let Some(id) = settings.harness_override.as_deref().or(config.selected()) else {
        return view(
            RowState::Blocked,
            "No panel harness is chosen · Press a for Agents".into(),
            "No harness",
            None,
        );
    };
    let choice = choices.iter().find(|choice| choice.id == id);
    let name = choice.map_or(id, |choice| choice.label.as_str());
    let Some(locality) = config
        .locality(id)
        .filter(|_| choice.is_some_and(|c| c.installed))
    else {
        return RowView {
            state: RowState::Blocked,
            description: format!("{name} isn't installed · Press a for Agents"),
            value: "Blocked".into(),
            detail: Some(format!("{name} · not installed")),
        };
    };
    if !state.readers.contains(id) {
        return RowView {
            state: RowState::Blocked,
            // In a narrow card the fix wins the room.
            description: if compact {
                "Enter allows Read"
            } else {
                BLOCKED_READ
            }
            .to_owned(),
            value: "Blocked".into(),
            detail: Some(format!("{name} · {}", locality_word(locality))),
        };
    }
    // One line, so turning a feature on never moves the rows below.
    let description = match locality {
        Locality::Remote => "Sends text off this computer".to_owned(),
        Locality::Local => "Keeps text on this computer".to_owned(),
    };
    // A feature that follows the panel says so: changing the panel moves it too.
    let panel = panel_mark(settings.harness_override.is_none());
    RowView {
        state: RowState::On,
        description,
        value: "On".into(),
        detail: Some(format!("{name}{panel} · {}", locality_word(locality))),
    }
}

fn locality_word(locality: Locality) -> &'static str {
    match locality {
        Locality::Remote => "remote",
        Locality::Local => "local",
    }
}

/// The confirmation pill's second line.
pub(super) fn option_detail(option: &HarnessOption) -> &'static str {
    locality_detail(option.id.is_none(), option.locality)
}

fn locality_detail(panel: bool, locality: Locality) -> &'static str {
    match (panel, locality) {
        (true, Locality::Remote) => "panel · remote",
        (true, Locality::Local) => "panel · local",
        (false, Locality::Remote) => "remote",
        (false, Locality::Local) => "local",
    }
}

impl AiState {
    /// A note for the confirmation when the harness can't read this mailbox yet.
    pub(super) fn read_note(&self, option: &HarnessOption) -> Option<String> {
        let id = option.harness_id.as_str();
        (!self.readers.contains(id))
            .then(|| format!("{} can then read any mail in this mailbox.", option.name))
    }

    pub(super) fn chosen<'a>(&self, options: &'a [HarnessOption]) -> Option<&'a HarnessOption> {
        options
            .iter()
            .find(|option| option.id == self.choice)
            .or(options.first())
    }
}

impl Inbox {
    pub(super) fn ai_request(&mut self, request: Request, cx: &mut Context<Self>) {
        match request {
            Request::CheckAi => {
                // Values from another account never show while this one loads.
                if self.settings_view.ai.account.as_ref() != Some(&self.account_id) {
                    self.settings_view.ai.account = None;
                }
                if let Some(edits) = &self.settings_view.edits {
                    let _ = edits.unbounded_send(ConfigRequest::CheckHarnesses);
                }
                self.load_ai(cx);
            }
            Request::ToggleAi(feature) => {
                let Some(current) = self.ai_settings(feature) else {
                    return;
                };
                let row = row_view(
                    &self.settings_view.ai,
                    self.settings_view.harnesses.as_ref(),
                    feature,
                    false,
                );
                let can_run = !options(self.settings_view.harnesses.as_ref()).is_empty();
                if current.enabled && row.state == RowState::Blocked && can_run {
                    // Its confirmation can allow Read, which is what blocks it.
                    self.open_ai_confirm(feature, current.harness_override, None, cx);
                } else if current.enabled {
                    self.save_ai(
                        feature,
                        AiFeatureSettings {
                            enabled: false,
                            ..current
                        },
                        None,
                        cx,
                    );
                } else {
                    self.open_ai_confirm(feature, current.harness_override, None, cx);
                }
            }
            Request::AiHarness { feature, backwards } => {
                let Some(current) = self.ai_settings(feature) else {
                    return;
                };
                self.open_ai_confirm(feature, current.harness_override, Some(backwards), cx);
            }
            Request::CycleAiHarness { backwards } => {
                let options = options(self.settings_view.harnesses.as_ref());
                self.settings_view.ai.choice =
                    step(&options, &self.settings_view.ai.choice, backwards);
            }
            Request::TurnOffAi => {
                let Page::ConfirmAi { feature } = self.session.settings_nav.page else {
                    return;
                };
                let current = self.settings_view.ai.features.get(&feature).cloned();
                if let Some(current) = current.filter(|current| current.enabled) {
                    self.save_ai(
                        feature,
                        AiFeatureSettings {
                            enabled: false,
                            ..current
                        },
                        None,
                        cx,
                    );
                }
            }
            Request::ConfirmAi => {
                let Page::ConfirmAi { feature } = self.session.settings_nav.page else {
                    return;
                };
                let options = options(self.settings_view.harnesses.as_ref());
                let Some(option) = self.settings_view.ai.chosen(&options).cloned() else {
                    self.settings_notice(NO_HARNESS, false, cx);
                    return;
                };
                // The feature only works with Read, so the confirmation grants
                // it when the harness lacks it, and says so on the page.
                let allow_read = self
                    .settings_view
                    .ai
                    .read_note(&option)
                    .is_some()
                    .then(|| option.harness_id.clone());
                self.save_ai(
                    feature,
                    AiFeatureSettings {
                        enabled: true,
                        harness_override: option.id,
                    },
                    allow_read,
                    cx,
                );
            }
            _ => {}
        }
        self.sync_ai_confirm_note();
        cx.notify();
    }

    /// The confirmation grows by a line when its harness can't read the mailbox.
    pub(super) fn sync_ai_confirm_note(&mut self) {
        let nav = &mut self.session.settings_nav;
        nav.ai_confirm_busy = self.settings_view.ai.saving > 0;
        nav.ai_confirm_on = match nav.page {
            Page::ConfirmAi { feature } => self
                .settings_view
                .ai
                .features
                .get(&feature)
                .is_some_and(|settings| settings.enabled),
            _ => false,
        };
        let options = options(self.settings_view.harnesses.as_ref());
        let ai = &self.settings_view.ai;
        self.session.settings_nav.ai_confirm_note = ai
            .chosen(&options)
            .is_some_and(|option| ai.read_note(option).is_some());
    }

    /// The feature's settings, once read for the inbox's account and once
    /// Fell knows which harnesses can run it.
    fn ai_settings(&self, feature: AiFeature) -> Option<AiFeatureSettings> {
        if !matches!(
            self.settings_view.harnesses,
            Some(HarnessSettings { config: Ok(_), .. })
        ) {
            return None;
        }
        let state = &self.settings_view.ai;
        (state.account.as_ref() == Some(&self.account_id) && state.saving == 0)
            .then(|| state.features.get(&feature).cloned().unwrap_or_default())
    }

    fn open_ai_confirm(
        &mut self,
        feature: AiFeature,
        current: Option<String>,
        step_by: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let options = options(self.settings_view.harnesses.as_ref());
        if options.is_empty() {
            // Nothing could run it, so there is nothing to confirm.
            self.settings_notice(NO_HARNESS_NOTICE, false, cx);
            return;
        }
        let start = options
            .iter()
            .any(|option| option.id == current)
            .then_some(current)
            .or_else(|| options.first().map(|option| option.id.clone()))
            .flatten();
        self.settings_view.ai.choice = match step_by {
            Some(backwards) => step(&options, &start, backwards),
            None => start,
        };
        self.session.settings_nav.page = Page::ConfirmAi { feature };
    }

    fn load_ai(&mut self, cx: &mut Context<Self>) {
        let account = self.account_id.clone();
        if account.as_str().is_empty() {
            return;
        }
        self.settings_view.ai.load_generation += 1;
        let generation = self.settings_view.ai.load_generation;
        let saves = self.settings_view.ai.saves_started;
        let reply = self.store.ai_consent(account.clone());
        cx.spawn(async move |this, cx| {
            let reply = reply.await;
            let _ = this.update(cx, |inbox, cx| {
                if inbox.settings_view.ai.load_generation != generation {
                    return;
                }
                // A save that started after this read may have landed first.
                if inbox.settings_view.ai.saves_started != saves {
                    inbox.load_ai(cx);
                    return;
                }
                match reply {
                    Ok(Ok(AiConsent { features, readers })) => {
                        inbox.settings_view.ai.account = Some(account);
                        inbox.settings_view.ai.features = features;
                        inbox.settings_view.ai.readers = readers;
                        inbox.sync_ai_confirm_note();
                    }
                    _ => inbox.settings_notice("Could not read AI settings", true, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_ai(
        &mut self,
        feature: AiFeature,
        settings: AiFeatureSettings,
        allow_read: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let account = self.account_id.clone();
        self.settings_view.ai.saving += 1;
        self.settings_view.ai.saves_started += 1;
        self.sync_ai_confirm_note();
        let saved = settings.clone();
        let reply =
            self.store
                .save_ai_consent(account.clone(), feature, settings, allow_read.clone());
        cx.spawn(async move |this, cx| {
            let reply = reply.await;
            let _ = this.update(cx, |inbox, cx| {
                let state = &mut inbox.settings_view.ai;
                state.saving = state.saving.saturating_sub(1);
                let confirming = inbox.session.settings_nav.page == Page::ConfirmAi { feature };
                match reply {
                    Ok(Ok(())) => {
                        if state.account.as_ref() == Some(&account) {
                            state.features.insert(feature, saved);
                            state.readers.extend(allow_read);
                        }
                        if confirming {
                            inbox.session.settings_nav.back();
                        }
                    }
                    _ => inbox.settings_notice("Could not save AI settings", true, cx),
                }
                inbox.sync_ai_confirm_note();
                cx.notify();
            });
        })
        .detach();
    }
}

fn step(options: &[HarnessOption], current: &Option<String>, backwards: bool) -> Option<String> {
    if options.is_empty() {
        return current.clone();
    }
    let index = options
        .iter()
        .position(|option| &option.id == current)
        .unwrap_or(0);
    let next = if backwards {
        index.checked_sub(1).unwrap_or(options.len() - 1)
    } else {
        (index + 1) % options.len()
    };
    options[next].id.clone()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use futures::executor::block_on;
    use gpui::{TestAppContext, WindowHandle};

    use super::*;
    use crate::agent_config::{self, Choice};
    use crate::keymap::{Action, KeyId};
    use crate::model::settings::{Row, Section};

    fn ai_page() -> (TestAppContext, WindowHandle<Inbox>) {
        let (mut app, window) = crate::view::tests::pending_inbox_with_live_store();
        let ready = window
            .update(&mut app, |inbox, _, _| {
                let account = crate::fixtures::fixture_account();
                inbox.account_id = account.id.clone();
                // Codex can read this mailbox; Goose can't.
                inbox.store.seed_ai_account("codex")
            })
            .unwrap();
        block_on(ready).unwrap().unwrap();
        window
            .update(&mut app, |inbox, _, cx| {
                let before = inbox.before_step();
                let step = inbox
                    .session
                    .perform(Action::Setting(Row::Ai(AiFeature::Summary)), 10);
                inbox.apply_step(step, before, cx);
            })
            .unwrap();
        wait_until(&mut app, window, |inbox| {
            inbox.settings_view.ai.account.is_some()
        });
        inject_harnesses(&mut app, window);
        (app, window)
    }

    /// Goose is the panel harness; Codex is installed; Claude Code isn't.
    fn inject_harnesses(app: &mut TestAppContext, window: WindowHandle<Inbox>) {
        window
            .update(app, |inbox, _, _| {
                let choice = |id: &str, label: &str, installed| Choice {
                    id: id.into(),
                    label: label.into(),
                    installed,
                    custom: false,
                };
                inbox.settings_view.harnesses = Some(HarnessSettings {
                    config: agent_config::parse("[panel]\nharness = 'goose'\n"),
                    choices: vec![
                        choice("goose", "Goose", true),
                        choice("codex", "Codex", true),
                        choice("claude-code", "Claude Code", false),
                    ],
                });
            })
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
            assert!(Instant::now() < deadline, "AI settings did not update");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn key(app: &mut TestAppContext, window: WindowHandle<Inbox>, key: KeyId) {
        window
            .update(app, |inbox, _, cx| {
                let before = inbox.before_step();
                let step = inbox.session.on_key(key, inbox.page_rows());
                inbox.apply_step(step, before, cx);
            })
            .unwrap();
        app.run_until_parked();
    }

    fn page(app: &mut TestAppContext, window: WindowHandle<Inbox>) -> Page {
        window
            .update(app, |inbox, _, _| inbox.session.settings_nav.page)
            .unwrap()
    }

    fn saved(app: &mut TestAppContext, window: WindowHandle<Inbox>) -> AiFeatureSettings {
        let reply = window
            .update(app, |inbox, _, _| {
                inbox.store.ai_consent(inbox.account_id.clone())
            })
            .unwrap();
        block_on(reply)
            .unwrap()
            .unwrap()
            .features
            .remove(&AiFeature::Summary)
            .unwrap_or_default()
    }

    #[test]
    fn a_feature_turns_on_only_through_its_confirmation() {
        let (mut app, window) = ai_page();
        assert_eq!(page(&mut app, window), Page::Section(Section::Ai));

        // Declining leaves the feature off.
        key(&mut app, window, KeyId::Enter);
        assert_eq!(
            page(&mut app, window),
            Page::ConfirmAi {
                feature: AiFeature::Summary
            }
        );
        key(&mut app, window, KeyId::Char('l'));
        key(&mut app, window, KeyId::Char('n'));
        assert_eq!(page(&mut app, window), Page::Section(Section::Ai));
        assert_eq!(saved(&mut app, window), AiFeatureSettings::default());

        // h/l on the row opens the confirmation too, already on the next harness.
        key(&mut app, window, KeyId::Char('l'));
        let (title, statement) = window
            .update(&mut app, |inbox, _, _| {
                let options = options(inbox.settings_view.harnesses.as_ref());
                let chosen = inbox.settings_view.ai.chosen(&options).unwrap().clone();
                (
                    confirm_title(AiFeature::Summary),
                    statement(AiFeature::Summary, &chosen),
                )
            })
            .unwrap();
        assert_eq!(title, "Turn on summaries?");
        let notes = window
            .update(&mut app, |inbox, _, _| {
                let state = &inbox.settings_view.ai;
                options(inbox.settings_view.harnesses.as_ref())
                    .iter()
                    .map(|option| state.read_note(option))
                    .collect::<Vec<_>>()
            })
            .unwrap();
        assert_eq!(
            notes,
            [
                Some("Goose can then read any mail in this mailbox.".into()),
                None
            ]
        );
        assert_eq!(
            statement,
            "Fell sends the text of the conversation you summarize to Codex."
        );
        // Claude Code isn't installed, so cycling skips it and wraps to the panel's.
        key(&mut app, window, KeyId::Char('l'));
        key(&mut app, window, KeyId::Char('l'));
        // Enter never confirms, so a stray press can't send mail anywhere.
        key(&mut app, window, KeyId::Enter);
        assert_eq!(saved(&mut app, window), AiFeatureSettings::default());
        key(&mut app, window, KeyId::Char('y'));
        wait_until(&mut app, window, |inbox| {
            inbox.session.settings_nav.page == Page::Section(Section::Ai)
        });
        assert_eq!(
            saved(&mut app, window),
            AiFeatureSettings {
                enabled: true,
                harness_override: Some("codex".into()),
            }
        );
        let row = |app: &mut TestAppContext| {
            window
                .update(app, |inbox, _, _| {
                    row_view(
                        &inbox.settings_view.ai,
                        inbox.settings_view.harnesses.as_ref(),
                        AiFeature::Summary,
                        false,
                    )
                })
                .unwrap()
        };
        assert_eq!(
            row(&mut app),
            RowView {
                state: RowState::On,
                description: "Sends text off this computer".into(),
                value: "On".into(),
                detail: Some("Codex · remote".into()),
            }
        );
        // A harness without Read access is on but sends nothing, and says so.
        window
            .update(&mut app, |inbox, _, _| {
                inbox.settings_view.ai.readers.clear()
            })
            .unwrap();
        let blocked = row(&mut app);
        assert_eq!(blocked.state, RowState::Blocked);
        assert_eq!(blocked.value, "Blocked");
        assert_eq!(blocked.detail.as_deref(), Some("Codex · remote"));
        // Enter on a blocked row reopens its confirmation, which can allow Read.
        key(&mut app, window, KeyId::Enter);
        assert_eq!(
            page(&mut app, window),
            Page::ConfirmAi {
                feature: AiFeature::Summary
            }
        );
        // A blocked feature that is on can be turned off right here, without
        // confirming a harness or granting Read.
        key(&mut app, window, KeyId::Char('d'));
        wait_until(&mut app, window, |inbox| {
            inbox.settings_view.ai.saving == 0
                && inbox.session.settings_nav.page == Page::Section(Section::Ai)
        });
        assert_eq!(
            saved(&mut app, window),
            AiFeatureSettings {
                enabled: false,
                harness_override: Some("codex".into()),
            }
        );
        let codex = window
            .update(&mut app, |inbox, _, _| {
                inbox
                    .store
                    .agent_grant_for_test(inbox.account_id.clone(), "codex")
            })
            .unwrap();
        // The test cleared Codex from the page's list, not from the store.
        assert!(block_on(codex).unwrap().unwrap().read);
    }

    #[test]
    fn a_confirmed_choice_holds_until_it_is_saved() {
        let (mut app, window) = ai_page();
        key(&mut app, window, KeyId::Enter);
        // y, then n or Escape before the write answers: neither can cancel
        // a consent that is already being saved.
        window
            .update(&mut app, |inbox, _, cx| {
                for press in [KeyId::Char('y'), KeyId::Char('n'), KeyId::Escape] {
                    let before = inbox.before_step();
                    let step = inbox.session.on_key(press, 10);
                    inbox.apply_step(step, before, cx);
                    assert_eq!(
                        inbox.session.settings_nav.page,
                        Page::ConfirmAi {
                            feature: AiFeature::Summary
                        }
                    );
                }
            })
            .unwrap();
        wait_until(&mut app, window, |inbox| {
            inbox.settings_view.ai.saving == 0
                && inbox.session.settings_nav.page == Page::Section(Section::Ai)
        });
        assert!(saved(&mut app, window).enabled);
    }

    #[test]
    fn reopening_the_page_while_a_save_runs_leaves_the_rows_working() {
        let (mut app, window) = ai_page();
        key(&mut app, window, KeyId::Enter);
        // Confirm and reopen the page before the write answers.
        window
            .update(&mut app, |inbox, _, cx| {
                let before = inbox.before_step();
                let step = inbox.session.on_key(KeyId::Char('y'), 10);
                inbox.apply_step(step, before, cx);
                let before = inbox.before_step();
                let step = inbox
                    .session
                    .perform(Action::Setting(Row::Ai(AiFeature::Summary)), 10);
                inbox.apply_step(step, before, cx);
            })
            .unwrap();
        wait_until(&mut app, window, |inbox| {
            inbox.settings_view.ai.saving == 0 && inbox.settings_view.ai.account.is_some()
        });
        // Reopening re-read the test's empty agents.toml.
        inject_harnesses(&mut app, window);
        assert!(saved(&mut app, window).enabled);
        assert_eq!(
            window
                .update(&mut app, |inbox, _, _| row_view(
                    &inbox.settings_view.ai,
                    inbox.settings_view.harnesses.as_ref(),
                    AiFeature::Summary,
                    false
                )
                .state)
                .unwrap(),
            RowState::On
        );
        // Goose couldn't read the mailbox, so confirming also allowed Read.
        let grant = window
            .update(&mut app, |inbox, _, _| {
                inbox
                    .store
                    .agent_grant_for_test(inbox.account_id.clone(), "goose")
            })
            .unwrap();
        let grant = block_on(grant).unwrap().unwrap();
        assert!(grant.enabled && grant.read && !grant.triage && !grant.draft);
        key(&mut app, window, KeyId::Enter);
        wait_until(&mut app, window, |inbox| inbox.settings_view.ai.saving == 0);
        assert!(!saved(&mut app, window).enabled);
    }

    #[test]
    fn rows_ignore_keys_until_the_harnesses_are_known() {
        let (mut app, window) = ai_page();
        key(&mut app, window, KeyId::Enter);
        key(&mut app, window, KeyId::Char('y'));
        wait_until(&mut app, window, |inbox| {
            inbox.settings_view.ai.saving == 0
                && inbox.session.settings_nav.page == Page::Section(Section::Ai)
        });
        assert!(saved(&mut app, window).enabled);
        // Still checking, then an agents.toml that doesn't parse: Enter must
        // not quietly turn the feature off, nor claim there is no harness.
        for harnesses in [
            None,
            Some(HarnessSettings {
                config: agent_config::parse("[panel]\nharness = 42"),
                choices: Vec::new(),
            }),
        ] {
            let broken = harnesses.is_some();
            window
                .update(&mut app, |inbox, _, _| {
                    inbox.settings_view.harnesses = harnesses
                })
                .unwrap();
            for press in [KeyId::Enter, KeyId::Char('l')] {
                key(&mut app, window, press);
                assert_eq!(page(&mut app, window), Page::Section(Section::Ai));
            }
            wait_until(&mut app, window, |inbox| inbox.settings_view.ai.saving == 0);
            assert!(saved(&mut app, window).enabled);
            let state = window
                .update(&mut app, |inbox, _, _| {
                    row_view(
                        &inbox.settings_view.ai,
                        inbox.settings_view.harnesses.as_ref(),
                        AiFeature::Summary,
                        false,
                    )
                    .state
                })
                .unwrap();
            assert_eq!(
                state,
                if broken {
                    RowState::Blocked
                } else {
                    RowState::Loading
                }
            );
        }
    }

    #[test]
    fn without_a_harness_a_feature_cannot_be_turned_on() {
        let (mut app, window) = ai_page();
        window
            .update(&mut app, |inbox, _, _| {
                inbox.settings_view.harnesses = Some(HarnessSettings {
                    config: agent_config::parse(""),
                    choices: Vec::new(),
                });
            })
            .unwrap();
        for opening in [KeyId::Enter, KeyId::Char('l')] {
            key(&mut app, window, opening);
            assert_eq!(page(&mut app, window), Page::Section(Section::Ai));
        }
        key(&mut app, window, KeyId::Char('y'));
        assert_eq!(saved(&mut app, window), AiFeatureSettings::default());
        // a opens Agents to set one up.
        key(&mut app, window, KeyId::Char('a'));
        assert_eq!(
            window
                .update(&mut app, |inbox, _, _| inbox.session.overlay.clone())
                .unwrap(),
            crate::model::Overlay::Agents
        );
    }
}
