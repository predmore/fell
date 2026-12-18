use fell_agent::{AgentHost, ModeId};
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, ScrollHandle,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px, rgb,
};

use crate::agent_panel::Session;
use crate::keymap::KeyId;
use crate::theme::Theme;

use super::{Inbox, PAD_PX};

const WARNING: &str = "Runs outside-Fell tools without asking";

pub(super) struct Picker {
    generation: u64,
    row: usize,
    confirm: Option<ModeId>,
    scroll: ScrollHandle,
}

impl Picker {
    fn new(session: &Session) -> Self {
        let current = session
            .modes
            .iter()
            .position(|mode| Some(&mode.id) == session.mode.as_ref());
        let safe = || session.modes.iter().position(|mode| !mode.skips_prompts());
        let row = current.or_else(safe).unwrap_or_default();
        let scroll = ScrollHandle::new();
        scroll.scroll_to_item(row);
        Self {
            generation: session.generation,
            row,
            confirm: None,
            scroll,
        }
    }

    fn matches_session(&self, session: &Session) -> bool {
        self.generation == session.generation
            && self
                .confirm
                .as_ref()
                .is_none_or(|id| session.modes.iter().any(|mode| &mode.id == id))
    }
}

impl Inbox {
    pub(super) fn open_agent_mode_picker(&mut self, cx: &mut Context<Self>) {
        if self.agent.mode_picker.take().is_some() {
            cx.notify();
            return;
        }
        let Some(session) = self.session.agent_panel.mode_session() else {
            self.session.show_toast("No agent modes available", false);
            self.expire_action_notice(cx);
            cx.notify();
            return;
        };
        let picker = Picker::new(session);
        if !self.session.agent_focused || !self.session.agent_panel.open {
            self.session.toggle_agent_panel();
        }
        if self.session.agent_focused && self.session.agent_panel.open {
            self.leave_agent_visual();
            self.session.agent_panel.prompt.normal_mode();
            self.agent.latest_glide = None;
            self.agent.mode_picker = Some(picker);
            cx.notify();
        }
    }

    pub(super) fn mode_picker_session(&self) -> Option<&Session> {
        let picker = self.agent.mode_picker.as_ref()?;
        self.session
            .agent_panel
            .mode_session()
            .filter(|session| picker.matches_session(session))
    }

    pub(super) fn agent_mode_key(&mut self, key: Option<KeyId>, cx: &mut Context<Self>) {
        let Some(session) = self.mode_picker_session() else {
            self.agent.mode_picker = None;
            cx.notify();
            return;
        };
        let last = session.modes.len() - 1;
        let Some(picker) = self.agent.mode_picker.as_mut() else {
            return;
        };
        if let Some(mode) = picker.confirm.clone() {
            match confirm_key(key) {
                Some(true) => self.commit_agent_mode(mode, true),
                Some(false) => self.agent.mode_picker = None,
                None => {}
            }
        } else {
            match key {
                Some(KeyId::Char('j') | KeyId::Down) => {
                    picker.row = (picker.row + 1).min(last);
                    picker.scroll.scroll_to_item(picker.row);
                }
                Some(KeyId::Char('k') | KeyId::Up) => {
                    picker.row = picker.row.saturating_sub(1);
                    picker.scroll.scroll_to_item(picker.row);
                }
                Some(KeyId::Enter) => {
                    let row = picker.row;
                    self.choose_agent_mode(row);
                }
                Some(KeyId::Escape) => self.agent.mode_picker = None,
                _ => {}
            }
        }
        cx.notify();
    }

    fn choose_agent_mode(&mut self, row: usize) {
        if self
            .agent
            .mode_picker
            .as_ref()
            .is_some_and(|picker| picker.confirm.is_some())
        {
            return;
        }
        let Some(session) = self.mode_picker_session() else {
            self.agent.mode_picker = None;
            return;
        };
        let Some(mode) = session.modes.get(row) else {
            return;
        };
        let id = mode.id.clone();
        if session.mode.as_ref() == Some(&id) {
            self.agent.mode_picker = None;
        } else if mode.skips_prompts() {
            if let Some(picker) = self.agent.mode_picker.as_mut() {
                picker.confirm = Some(id);
            }
        } else {
            self.commit_agent_mode(id, false);
        }
    }

    fn commit_agent_mode(&mut self, id: ModeId, confirmed: bool) {
        let allowed = self.mode_picker_session().is_some_and(|session| {
            session
                .modes
                .iter()
                .find(|mode| mode.id == id)
                .is_some_and(|mode| !mode.skips_prompts() || confirmed)
        });
        self.agent.mode_picker = None;
        if allowed && let Some(host) = self.agent.hosts.get_mut(self.account_id.as_str()) {
            host.set_mode(id);
        }
    }

    pub(super) fn agent_mode_picker(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let picker = self.agent.mode_picker.as_ref()?;
        let session = self.mode_picker_session()?;
        let warning = crate::theme::ensure_all(
            theme.draft_pending_mark,
            &[theme.background, theme.surface],
            4.5,
        );
        let card = div()
            .id("agent-mode-picker")
            .block_mouse_except_scroll()
            .flex_none()
            .px(px(PAD_PX))
            .py(px(10.))
            .bg(rgb(theme.background))
            .border_b_1()
            .border_color(rgb(theme.border));
        if let Some(id) = &picker.confirm {
            let mode = session.modes.iter().find(|mode| mode.id == *id)?;
            let id = id.clone();
            return Some(
                card.child(div().text_color(rgb(warning)).child(one_line(&mode.name)))
                    .child(div().text_color(rgb(warning)).child(WARNING))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(8.))
                            .pt(px(8.))
                            .child(
                                div()
                                    .id("agent-mode-keep")
                                    .px(px(6.))
                                    .bg(rgb(theme.selection))
                                    .text_color(rgb(theme.on_selection))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|inbox, _, _, cx| {
                                        inbox.agent.mode_picker = None;
                                        cx.notify();
                                    }))
                                    .child("Keep current mode · Enter"),
                            )
                            .child(
                                div()
                                    .id("agent-mode-confirm")
                                    .px(px(6.))
                                    .text_color(rgb(warning))
                                    .cursor_pointer()
                                    .on_click(cx.listener(
                                        move |inbox, event: &gpui::ClickEvent, _, cx| {
                                            // A double-click on the choice can land its second
                                            // click on the newly revealed confirmation.
                                            if event.click_count() == 1
                                                && inbox.agent.mode_picker.as_ref().is_some_and(
                                                    |picker| picker.confirm.as_ref() == Some(&id),
                                                )
                                            {
                                                inbox.commit_agent_mode(id.clone(), true);
                                                cx.notify();
                                            }
                                        },
                                    ))
                                    .child("Switch mode · y"),
                            ),
                    )
                    .into_any_element(),
            );
        }
        let mut rows = Vec::with_capacity(session.modes.len());
        for (row, mode) in session.modes.iter().enumerate() {
            let selected = picker.row == row;
            let dangerous = mode.skips_prompts();
            let current = session.mode.as_ref() == Some(&mode.id);
            let mark = if current { " · current" } else { "" };
            let name = one_line(&mode.name);
            rows.push(
                div()
                    .id(("agent-mode-row", row))
                    .px(px(6.))
                    .py(px(3.))
                    .rounded(px(3.))
                    .cursor_pointer()
                    .when(selected, |row| {
                        row.bg(rgb(theme.selection))
                            .text_color(rgb(theme.on_selection))
                    })
                    .child(format!("{name}{mark}"))
                    .when(dangerous, |row| {
                        let tone = if selected {
                            crate::theme::ensure_all(warning, &[theme.selection], 4.5)
                        } else {
                            warning
                        };
                        row.text_color(rgb(tone))
                            .child(div().text_size(px(theme.ui_px - 1.)).child(WARNING))
                    })
                    .on_click(cx.listener(move |inbox, _, _, cx| {
                        inbox.choose_agent_mode(row);
                        cx.notify();
                    })),
            );
        }
        Some(
            card.child(div().mb(px(6.)).child("Agent mode"))
                .child(
                    div()
                        .id("agent-mode-choices")
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .track_scroll(&picker.scroll)
                        .children(rows),
                )
                .into_any_element(),
        )
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn confirm_key(key: Option<KeyId>) -> Option<bool> {
    match key {
        Some(KeyId::Char('y')) => Some(true),
        Some(KeyId::Enter | KeyId::Escape | KeyId::Char('n')) => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_panel::{Cursor, Mode};
    use fell_agent::{HostEvent, TurnId};
    use gpui::{KeyDownEvent, Keystroke};
    use std::time::Instant;

    #[test]
    fn permission_skipping_mode_requires_yes() {
        assert_eq!(confirm_key(Some(KeyId::Enter)), Some(false));
        assert_eq!(confirm_key(Some(KeyId::Escape)), Some(false));
        assert_eq!(confirm_key(Some(KeyId::Char('n'))), Some(false));
        assert_eq!(confirm_key(Some(KeyId::Space)), None);
        assert_eq!(confirm_key(Some(KeyId::Char('y'))), Some(true));
    }

    #[test]
    fn dismissing_the_picker_consumes_repeats_until_a_fresh_press() {
        let (mut app, inbox) = crate::view::tests::pending_inbox();
        inbox
            .update(&mut app, |inbox, window, cx| {
                let now = Instant::now();
                let account = inbox.account_id.as_str().to_owned();
                let mut session = Session::new(
                    account.clone(),
                    "qa".into(),
                    "QA".into(),
                    super::super::never_fell,
                    now,
                );
                session.apply(
                    HostEvent::Started {
                        agent_name: None,
                        agent_version: None,
                        modes: ["default", "bypass"]
                            .map(|name| fell_agent::Mode {
                                id: ModeId(name.into()),
                                name: name.into(),
                                description: None,
                            })
                            .into(),
                        current_mode: Some(ModeId("default".into())),
                    },
                    now,
                );
                session.apply(HostEvent::TurnStarted { turn: TurnId(1) }, now);
                let panel = &mut inbox.session.agent_panel;
                panel.account = account;
                panel.open = true;
                panel.begin_session(session, now);
                panel.cursor = Some(Cursor::Prompt);
                panel.prompt.insert("Keep this draft");
                inbox.session.agent_focused = true;

                let key = |key: &str,
                           is_held,
                           inbox: &mut Inbox,
                           window: &mut gpui::Window,
                           cx: &mut Context<Inbox>| {
                    inbox.on_key_down(
                        &KeyDownEvent {
                            keystroke: Keystroke::parse_with_os(key, gpui::OperatingSystem::Linux)
                                .unwrap(),
                            is_held,
                            prefer_character_input: false,
                        },
                        window,
                        cx,
                    );
                };
                for dismiss in ["enter", "n->n", "y->y"] {
                    inbox.session.agent_panel.prompt.insert_mode();
                    inbox.open_agent_mode_picker(cx);
                    assert_eq!(inbox.session.agent_panel.prompt.mode, Mode::Normal);
                    key("j", false, inbox, window, cx);
                    key("enter", false, inbox, window, cx);
                    assert!(inbox.agent.mode_picker.as_ref().unwrap().confirm.is_some());
                    key(dismiss, false, inbox, window, cx);
                    assert!(inbox.agent.mode_picker.is_none());

                    // A click can resume editing before the key is released.
                    inbox.session.agent_panel.focus_prompt_insert();
                    key(dismiss, true, inbox, window, cx);
                    let panel = &inbox.session.agent_panel;
                    assert_eq!(panel.prompt.text(), "Keep this draft");
                    assert!(panel.session().unwrap().queue.is_none());
                }

                inbox.session.agent_panel.prompt.set_caret(usize::MAX);
                key("y->y", false, inbox, window, cx);
                assert_eq!(inbox.session.agent_panel.prompt.text(), "Keep this drafty");
                key("enter", false, inbox, window, cx);
                assert!(inbox.session.agent_panel.session().unwrap().queue.is_some());
            })
            .unwrap();
    }

    #[test]
    fn removing_the_pending_mode_invalidates_the_picker() {
        let mut session = Session::new(
            "fixture".into(),
            "qa".into(),
            "QA".into(),
            super::super::never_fell,
            std::time::Instant::now(),
        );
        session.modes = ["default", "bypass"]
            .map(|name| fell_agent::Mode {
                id: ModeId(name.into()),
                name: name.into(),
                description: None,
            })
            .into();
        let mut picker = Picker::new(&session);
        picker.confirm = Some(ModeId("bypass".into()));
        assert!(picker.matches_session(&session));
        session.modes.pop();
        assert!(!picker.matches_session(&session));
    }
}
