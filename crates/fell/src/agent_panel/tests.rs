use std::time::{Duration, Instant};

use fell_agent::{
    HarnessId, HostEvent, OptionId, PermissionId, PermissionKind, PermissionOption, ToolCallDelta,
    ToolCallInfo, ToolKind, ToolStatus, TurnEndReason, TurnId,
};

use super::*;

fn never(_: &ToolCallInfo, _: &str) -> bool {
    false
}

fn ready_panel(now: Instant) -> Panel {
    let mut panel = Panel {
        account: "acct".into(),
        ..Panel::default()
    };
    let mut session = Session::new(
        "acct".into(),
        "claude-code".into(),
        "Claude Code".into(),
        never,
        now,
    );
    session.apply(
        HostEvent::Started {
            agent_name: None,
            agent_version: None,
            modes: Vec::new(),
            current_mode: None,
        },
        now,
    );
    panel.begin_session(session, now);
    panel.open_from_closed(now);
    panel
}

fn text(key: &str) -> Key {
    Key::Text(key.into())
}

fn enter() -> Key {
    Key::Enter {
        shift: false,
        ctrl: false,
    }
}

fn press(panel: &mut Panel, key: Key, now: Instant) -> Outcome {
    panel.key(key, &Context::default(), now)
}

fn type_text(panel: &mut Panel, words: &str, now: Instant) {
    press(panel, text(words), now);
}

#[test]
fn transcript_page_keys_take_a_leading_count_once() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    panel
        .session_mut()
        .unwrap()
        .push_user("A transcript item".into(), vec![]);
    panel.latest(now);
    for (key, down, half) in [
        (Key::Ctrl('d'), true, true),
        (Key::Ctrl('u'), false, true),
        (Key::Ctrl('f'), true, false),
        (Key::Ctrl('b'), false, false),
        (Key::PageDown, true, false),
        (Key::PageUp, false, false),
    ] {
        assert_eq!(press(&mut panel, text("2"), now), Outcome::done());
        assert_eq!(press(&mut panel, text("0"), now), Outcome::done());
        assert_eq!(
            press(&mut panel, key.clone(), now),
            Outcome::one(Effect::Page {
                count: 20,
                down,
                half
            })
        );
        assert_eq!(
            press(&mut panel, key, now),
            Outcome::one(Effect::Page {
                count: 1,
                down,
                half
            })
        );
    }
    press(&mut panel, text("3"), now);
    press(&mut panel, text("i"), now);
    type_text(&mut panel, "12", now);
    assert_eq!(press(&mut panel, Key::PageDown, now), Outcome::done());
    assert_eq!(press(&mut panel, Key::Ctrl('f'), now), Outcome::done());
    assert_eq!(panel.prompt.text(), "12");
    assert_eq!(press(&mut panel, Key::Ctrl('u'), now), Outcome::done());
    assert_eq!(panel.prompt.text(), "");
    assert_eq!(panel.cursor, Some(Cursor::Prompt));
    press(&mut panel, Key::Alt('k'), now);
    assert_eq!(
        press(&mut panel, Key::Ctrl('d'), now),
        Outcome::one(Effect::Page {
            count: 1,
            down: true,
            half: true
        })
    );
    // A leading 0 is not a count. A long prefix stops at the same ceiling
    // as a conversation page.
    assert_eq!(press(&mut panel, text("0"), now), Outcome::Pass);
    assert_eq!(
        press(&mut panel, Key::Ctrl('f'), now),
        Outcome::one(Effect::Page {
            count: 1,
            down: true,
            half: false
        })
    );
    for _ in 0..6 {
        press(&mut panel, text("9"), now);
    }
    assert_eq!(
        press(&mut panel, Key::PageDown, now),
        Outcome::one(Effect::Page {
            count: 10_000,
            down: true,
            half: false
        })
    );
}

#[test]
fn transcript_page_target_holds_the_cursor_slot_and_stops_at_the_ends() {
    let page = |distance| page_target(100., 100., 400., 30., distance);
    assert_eq!(page(50.), (50., 180.));
    assert_eq!(page(-50.), (-50., 80.));
    assert_eq!(page(100.), (100., 230.));
    assert_eq!(page(200.), (200., 330.));
    assert_eq!(page(-200.), (-100., 0.));
    let (delta, cursor) = page(500.);
    assert_eq!(delta, 300.);
    assert!(cursor > 499. && cursor < 500.);
}

#[test]
fn only_fell_tool_rows_can_supply_mail_navigation_targets() {
    let now = Instant::now();
    let mut session = Session::new(
        "acct".into(),
        "claude-code".into(),
        "Claude Code".into(),
        |call, server| fell_agent::fell_tool(&HarnessId::ClaudeCode, server, call).is_some(),
        now,
    );
    session.fell_server = "fell_fixture".into();
    let mut call = ToolCallInfo {
        id: "outside".into(),
        title: "Open draft".into(),
        kind: ToolKind::Read,
        status: ToolStatus::Completed,
        raw_input: Some(serde_json::json!({"draft_id": "r123"})),
        raw_output: None,
        content: String::new(),
        mcp_tool: None,
        truncated: Default::default(),
    };
    let fell = fell_agent::McpTool {
        server: "fell_fixture".into(),
        tool: "get_draft".into(),
        source: fell_agent::McpSource::Name,
    };
    let update = |id: &str| {
        HostEvent::ToolCallUpdate(ToolCallDelta {
            id: id.into(),
            title: None,
            kind: None,
            status: Some(ToolStatus::Completed),
            raw_input: Some(serde_json::json!({"draft_id": "different"})),
            raw_output: None,
            content: None,
            mcp_tool: Some(fell.clone()),
            truncated: Default::default(),
        })
    };
    session.apply(HostEvent::ToolCall(call.clone()), now);
    assert!(open_target(session.items.last().unwrap()).is_none());
    session.apply(update("outside"), now);
    assert!(open_target(session.items.last().unwrap()).is_none());
    call.mcp_tool = Some(fell.clone());
    session.apply(HostEvent::ToolCall(call.clone()), now);
    assert!(open_target(session.items.last().unwrap()).is_none());
    let Item::Tools(group) = session.items.last().unwrap() else {
        panic!("expected a tool group");
    };
    assert!(!group.calls[0].fell);

    call.id = "fell".into();
    session.apply(HostEvent::ToolCall(call.clone()), now);
    session.apply(update("fell"), now);
    assert_eq!(
        open_target(session.items.last().unwrap()),
        Some(Effect::OpenDraft("r123".into()))
    );
    call.title = "Other draft".into();
    call.raw_input = Some(serde_json::json!({"draft_id": "r456"}));
    call.mcp_tool = None;
    session.apply(HostEvent::ToolCall(call), now);
    let row = session.items.last().unwrap();
    assert_eq!(open_target(row), Some(Effect::OpenDraft("r123".into())));
    let Item::Tools(group) = row else {
        panic!("expected a tool group");
    };
    assert_eq!(group.calls[0].call.title, "Open draft");

    for key in ["draft_id", "thread_id"] {
        let mut call = group.calls[0].call.clone();
        call.raw_input = Some(serde_json::json!({key: "ab\u{202e}c"}));
        let line = session::ToolLine::new(call, true, true);
        assert!(line.input_preview().contains("\"abc\""));
        let item = Item::Tools(session::ToolGroup {
            calls: vec![line],
            expanded: true,
        });
        assert_eq!(open_target(&item), None);
    }
}

#[test]
fn a_tool_group_opens_only_a_shared_verified_target() {
    let now = Instant::now();
    for second_target in [Some("thread-one"), Some("thread-two"), None] {
        let mut session = Session::new(
            "acct".into(),
            "claude-code".into(),
            "Claude Code".into(),
            |call, server| fell_agent::fell_tool(&HarnessId::ClaudeCode, server, call).is_some(),
            now,
        );
        session.fell_server = "fell_fixture".into();
        let mut call = ToolCallInfo {
            id: "first".into(),
            title: "Read thread".into(),
            kind: ToolKind::Read,
            status: ToolStatus::Completed,
            raw_input: Some(serde_json::json!({"thread_id": "thread-one"})),
            raw_output: None,
            content: String::new(),
            mcp_tool: Some(fell_agent::McpTool {
                server: "fell_fixture".into(),
                tool: "read_thread".into(),
                source: fell_agent::McpSource::Name,
            }),
            truncated: Default::default(),
        };
        session.apply(HostEvent::ToolCall(call.clone()), now);
        call.id = "second".into();
        call.raw_input = second_target.map(|id| serde_json::json!({"thread_id": id}));
        session.apply(HostEvent::ToolCall(call.clone()), now);
        assert_eq!(session.items.len(), 1);
        assert_eq!(
            open_target(&session.items[0]),
            (second_target == Some("thread-one")).then(|| Effect::OpenThread("thread-one".into()))
        );

        // A conflicting request for the latest call revokes its verification,
        // even when it ends up displaying the same target as the earlier call.
        call.title = "A different request".into();
        call.raw_input = Some(serde_json::json!({"thread_id": "thread-one"}));
        let follow = session.apply(
            HostEvent::Permission {
                id: PermissionId(1),
                tool_call: call,
                options: vec![PermissionOption {
                    id: OptionId("once".into()),
                    name: "Allow once".into(),
                    kind: PermissionKind::AllowOnce,
                }],
            },
            now,
        );
        assert_eq!(follow, [super::session::Follow::Notify]);
        let Item::Tools(group) = &session.items[0] else {
            panic!("expected a tool group");
        };
        assert!(group.calls[0].verified_fell);
        assert!(!group.calls[1].verified_fell);
        assert_eq!(open_target(&session.items[0]), None);
    }
}

fn shell_card(panel: &mut Panel, now: Instant) {
    let call = ToolCallInfo {
        id: "c1".into(),
        title: "rm -rf build".into(),
        kind: ToolKind::Execute,
        status: ToolStatus::Pending,
        raw_input: None,
        raw_output: None,
        content: String::new(),
        mcp_tool: None,
        truncated: Default::default(),
    };
    let options = vec![
        PermissionOption {
            id: OptionId("once".into()),
            name: "Allow once".into(),
            kind: PermissionKind::AllowOnce,
        },
        PermissionOption {
            id: OptionId("always".into()),
            name: "Always allow".into(),
            kind: PermissionKind::AllowAlways,
        },
        PermissionOption {
            id: OptionId("no".into()),
            name: "Deny".into(),
            kind: PermissionKind::RejectOnce,
        },
    ];
    panel.session_mut().unwrap().apply(
        HostEvent::Permission {
            id: PermissionId(1),
            tool_call: call,
            options,
        },
        now,
    );
}

fn start_turn(panel: &mut Panel, now: Instant) {
    panel
        .session_mut()
        .unwrap()
        .apply(HostEvent::TurnStarted { turn: TurnId(1) }, now);
}

#[test]
fn opening_from_closed_types_into_the_prompt() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    assert_eq!(panel.cursor, Some(Cursor::Prompt));
    assert_eq!(panel.prompt.mode, Mode::Insert);
    type_text(&mut panel, "summarize this", now);
    let Outcome::Handled(effects) = press(&mut panel, enter(), now) else {
        panic!("sent");
    };
    assert_eq!(
        effects,
        [Effect::Send {
            text: "summarize this".into(),
            chips: Vec::new()
        }]
    );
    assert!(panel.prompt.is_empty());
}

#[test]
fn the_prompt_sends_ime_text_only_after_it_is_committed() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    type_text(&mut panel, "📬 ", now);
    panel.prompt.mark_input(None, "に", Some(0..1));
    assert_eq!(panel.prompt.text(), "📬 に");
    assert_eq!(press(&mut panel, enter(), now), Outcome::done());
    assert!(panel.session().unwrap().items.is_empty());

    panel.prompt.mark_input(None, "にほん", None);
    panel.prompt.replace_input(None, "日本");
    assert_eq!(panel.prompt.text(), "📬 日本");
    assert_eq!(
        press(&mut panel, enter(), now),
        Outcome::one(Effect::Send {
            text: "📬 日本".into(),
            chips: vec![],
        })
    );
}

#[test]
fn a_key_commit_replaces_preedit_and_escape_cancels_it() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    panel.prompt.mark_input(None, "input", None);
    type_text(&mut panel, "a", now);
    assert_eq!(panel.prompt.text(), "a");
    panel.prompt.mark_input(None, "preedit", None);
    press(&mut panel, Key::Escape, now);
    assert_eq!(panel.prompt.text(), "a");
    assert_eq!(panel.prompt.mode, Mode::Insert);
}

#[test]
fn a_delete_shortcut_cancels_preedit_before_editing_committed_text() {
    let now = Instant::now();
    for (key, after_delete) in [(Key::Ctrl('w'), "Keep "), (Key::Ctrl('u'), "")] {
        let mut panel = ready_panel(now);
        type_text(&mut panel, "Keep this ", now);
        panel.prompt.mark_input(None, "にほん", None);
        assert_eq!(press(&mut panel, key.clone(), now), Outcome::done());
        assert_eq!(panel.prompt.text(), "Keep this ");
        assert_eq!(panel.prompt.marked(), None);
        assert_eq!(press(&mut panel, key, now), Outcome::done());
        assert_eq!(panel.prompt.text(), after_delete);
    }
}

#[test]
fn canceling_preedit_preserves_the_committed_draft_and_its_undo_history() {
    let now = Instant::now();
    for platform_cancel in [false, true] {
        let mut panel = ready_panel(now);
        type_text(&mut panel, "Keep ", now);
        type_text(&mut panel, "this", now);
        if platform_cancel {
            panel.prompt.mark_input(Some(5..9), "仮", None);
            panel.prompt.replace_input(Some(5..6), "");
        } else {
            panel.prompt.mark_input(None, "仮", None);
            assert_eq!(press(&mut panel, Key::Escape, now), Outcome::done());
        }
        assert_eq!(panel.prompt.text(), "Keep this");
        assert_eq!(panel.prompt.marked(), None);
        panel.prompt.normal_mode();
        press(&mut panel, text("u"), now);
        assert_eq!(panel.prompt.text(), "Keep ");
    }
}

#[test]
fn undo_removes_a_committed_composition_in_one_step() {
    let now = Instant::now();
    for unmark in [false, true] {
        let mut panel = ready_panel(now);
        type_text(&mut panel, "Keep ", now);
        panel.prompt.mark_input(None, "に", None);
        panel.prompt.mark_input(None, "にほん", None);
        if unmark {
            panel.prompt.unmark();
            assert_eq!(panel.prompt.text(), "Keep にほん");
        } else {
            panel.prompt.replace_input(None, "日本");
            assert_eq!(panel.prompt.text(), "Keep 日本");
        }
        panel.prompt.normal_mode();
        press(&mut panel, text("u"), now);
        assert_eq!(panel.prompt.text(), "Keep ");
    }
}

#[test]
fn shift_enter_adds_a_line_and_the_chip_rides_along() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    type_text(&mut panel, "a", now);
    press(
        &mut panel,
        Key::Enter {
            shift: true,
            ctrl: false,
        },
        now,
    );
    type_text(&mut panel, "b", now);
    let chip = Chip::Thread {
        id: "t1".into(),
        subject: "Re: Q3".into(),
    };
    let context = Context {
        chip: Some(chip.clone()),
        ..Context::default()
    };
    let Outcome::Handled(effects) = panel.key(enter(), &context, now) else {
        panic!("sent");
    };
    assert_eq!(
        effects,
        [Effect::Send {
            text: "a\nb".into(),
            chips: vec![chip]
        }]
    );
}

#[test]
fn thread_ask_keeps_its_scope_label_after_sending_and_backspace() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    panel.attach_thread_ask("acct".into(), "original".into(), "Lunch plans".into());
    let context = Context {
        chip: Some(Chip::Thread {
            id: "new".into(),
            subject: "New conversation".into(),
        }),
        ..Context::default()
    };
    assert_eq!(panel.cursor, Some(Cursor::Prompt));
    assert_eq!(
        panel.chip_label(&context).as_deref(),
        Some("About: Lunch plans")
    );
    let label = panel.ask_label("acct", "original");
    let session = panel.session_mut().unwrap();
    session.mcp_scope = fell_agent::McpScope::AskThread {
        thread_id: "original".into(),
        panel_default: true,
    };
    session.ask_label = Some(label);
    assert!(!panel.chip_is_removable());
    panel.key(Key::Backspace, &context, now);
    assert_eq!(panel.thread_ask("acct"), Some("original"));
    type_text(&mut panel, "When are we meeting?", now);
    let Outcome::Handled(effects) = panel.key(enter(), &context, now) else {
        panic!("sent Ask prompt");
    };
    assert_eq!(
        effects,
        [Effect::Send {
            text: "When are we meeting?".into(),
            chips: vec![Chip::AskThread {
                account: "acct".into(),
                id: "original".into(),
                subject: "Lunch plans".into(),
            }],
        }]
    );
    panel.key(Key::Backspace, &context, now);
    assert_eq!(
        panel.chip_label(&context).as_deref(),
        Some("Only: Lunch plans")
    );
    assert_eq!(panel.ask_label("acct", "original"), "Only: Lunch plans");
    let session = panel.session_mut().unwrap();
    assert!(matches!(
        session.items.as_slice(),
        [Item::Notice(Notice::AskScope(label)), Item::User { chips, .. }]
        if label == "Only: Lunch plans" && chips.is_empty()
    ));
    session.push_user("Which day?".into(), Vec::new());
    assert_eq!(session.items.len(), 3);
}

#[test]
fn an_ask_queued_while_switching_an_idle_harness_waits_for_the_new_session() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    panel.session_mut().unwrap().waiting_for_harness = true;
    panel.attach_thread_ask("acct".into(), "thread".into(), "Lunch plans".into());
    type_text(&mut panel, "When are we meeting?", now);

    assert_eq!(press(&mut panel, enter(), now), Outcome::Handled(vec![]));
    assert_eq!(panel.thread_ask("acct"), Some("thread"));
    assert_eq!(panel.thread_ask("other"), None);
    assert!(panel.send_now().is_empty());
    assert!(panel.send_queue().is_none());

    panel.begin_session(
        Session::new("acct".into(), "goose".into(), "Goose".into(), never, now),
        now,
    );
    assert!(panel.send_queue().is_none());
    panel.session_mut().unwrap().state = HostState::Ready;
    assert_eq!(
        panel.send_queue(),
        Some(Effect::Send {
            text: "When are we meeting?".into(),
            chips: vec![Chip::AskThread {
                account: "acct".into(),
                id: "thread".into(),
                subject: "Lunch plans".into(),
            }],
        })
    );
}

#[test]
fn later_prompts_wait_for_the_ask_consent_check() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    panel.session_mut().unwrap().checking_ask = true;
    type_text(&mut panel, "And what about Wednesday?", now);
    panel.key(enter(), &Context::default(), now);
    assert!(panel.session().unwrap().queue.is_some());
    assert!(panel.send_queue().is_none());
    let session = panel.session_mut().unwrap();
    session.checking_ask = false;
    session.turn = Some(TurnId(1));
    type_text(&mut panel, "What about Thursday?", now);
    assert_eq!(press(&mut panel, enter(), now), Outcome::done());
    assert!(panel.send_queue().is_none());
    panel.session_mut().unwrap().apply(
        HostEvent::TurnEnded {
            turn: TurnId(1),
            reason: TurnEndReason::Cancelled,
        },
        now,
    );
    type_text(&mut panel, "And Friday?", now);
    assert_eq!(
        press(&mut panel, enter(), now),
        Outcome::one(Effect::Send {
            text: "And what about Wednesday?\n\nWhat about Thursday?\n\nAnd Friday?".into(),
            chips: Vec::new(),
        })
    );
}

#[test]
fn stopping_a_turn_leaves_a_deferred_ask_for_an_explicit_send() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    start_turn(&mut panel, now);
    let session = panel.session_mut().unwrap();
    session.waiting_for_harness = true;
    session.deferred_ask_switch = true;
    session.queue(
        "What about Thursday?",
        vec![Chip::AskThread {
            account: "acct".into(),
            id: "thread".into(),
            subject: "Lunch plans".into(),
        }],
    );
    assert_eq!(panel.send_now(), [Effect::Cancel]);
    assert!(panel.session().unwrap().steering);
    assert_eq!(panel.stop(), [Effect::Cancel]);
    let follow = panel.session_mut().unwrap().apply(
        HostEvent::TurnEnded {
            turn: TurnId(1),
            reason: TurnEndReason::Cancelled,
        },
        now,
    );
    assert!(follow.is_empty());
    assert_eq!(panel.send_now(), [Effect::ResumeAskSwitch]);
    assert_eq!(
        panel.session().unwrap().queue.as_ref().unwrap().text,
        "What about Thursday?"
    );
}

#[test]
fn backspace_on_an_empty_prompt_drops_the_chip_for_one_message() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    let context = Context {
        chip: Some(Chip::Thread {
            id: "t".into(),
            subject: "S".into(),
        }),
        ..Context::default()
    };
    panel.key(Key::Backspace, &context, now);
    assert!(panel.chip_label(&context).is_none());
    panel.key(enter(), &context, now);
    assert!(panel.chip_label(&context).is_none());
    start_turn(&mut panel, now);
    panel.key(enter(), &context, now);
    assert!(panel.session().unwrap().queue.is_none());
    assert!(panel.chip_label(&context).is_none());
    panel.key(text("hi"), &context, now);
    panel.key(enter(), &context, now);
    assert!(
        panel
            .session()
            .unwrap()
            .queue
            .as_ref()
            .unwrap()
            .chips
            .is_empty()
    );
    assert!(panel.chip_label(&context).is_some());
}

#[test]
fn whitespace_send_preserves_chips_recalled_from_the_queue() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    start_turn(&mut panel, now);
    let chips = vec![Chip::Thread {
        id: "original".into(),
        subject: "Original conversation".into(),
    }];
    panel.session_mut().unwrap().queue("first", chips.clone());
    press(&mut panel, Key::Up, now);
    panel.prompt.restore(" ");
    press(&mut panel, enter(), now);
    assert_eq!(panel.chips(&Context::default()), chips);
    assert!(panel.session().unwrap().queue.is_none());
}

#[test]
fn initialize_clears_the_timeout_card_and_disables_retry() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    let session = panel.session_mut().unwrap();
    session.state = HostState::Starting { since: now };
    let late = now + session::START_TIMEOUT;
    assert!(session.tick(late));
    panel.cursor = Some(Cursor::State);
    assert_eq!(
        press(&mut panel, text("r"), late),
        Outcome::one(Effect::Start)
    );
    let session = panel.session_mut().unwrap();
    session.apply(
        HostEvent::Initialized {
            agent_name: None,
            agent_version: None,
            auth_methods: vec![],
        },
        late,
    );
    assert!(!session.tick(late + session::START_TIMEOUT));
    assert!(!session.state.can_retry());
    assert_ne!(
        press(&mut panel, text("r"), late),
        Outcome::one(Effect::Start)
    );
    assert_ne!(panel.cursor, Some(Cursor::State));
}

#[test]
fn a_running_turn_queues_and_ctrl_enter_steers() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    start_turn(&mut panel, now);
    type_text(&mut panel, "also check Ada", now);
    assert_eq!(press(&mut panel, enter(), now), Outcome::done());
    type_text(&mut panel, "and Bo", now);
    press(&mut panel, enter(), now);
    let queued = panel.session().unwrap().queue.clone().unwrap();
    assert_eq!(queued.text, "also check Ada\n\nand Bo");
    // Up in an empty prompt takes the queue back.
    press(&mut panel, Key::Up, now);
    assert_eq!(panel.prompt.text(), "also check Ada\n\nand Bo");
    assert!(panel.session().unwrap().queue.is_none());
    // Ctrl-Enter stops the turn and sends it all when the turn ends.
    let Outcome::Handled(effects) = press(
        &mut panel,
        Key::Enter {
            shift: false,
            ctrl: true,
        },
        now,
    ) else {
        panic!("steered");
    };
    assert_eq!(effects, [Effect::Cancel]);
    let follow = panel.session_mut().unwrap().apply(
        HostEvent::TurnEnded {
            turn: TurnId(1),
            reason: TurnEndReason::Cancelled,
        },
        now,
    );
    assert_eq!(follow, [Follow::SendQueue]);
    assert!(matches!(panel.send_queue(), Some(Effect::Send { text, .. }) if text.contains("Bo")));
}

#[test]
fn ctrl_c_leaves_insert_then_does_nothing_in_the_prompt_but_stops_from_the_transcript() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    start_turn(&mut panel, now);
    panel.session_mut().unwrap().apply(
        HostEvent::MessageChunk {
            turn: TurnId(1),
            text: "Working".into(),
        },
        now,
    );
    assert_eq!(press(&mut panel, Key::Ctrl('c'), now), Outcome::done());
    assert_eq!(panel.prompt.mode, Mode::Normal);
    assert_eq!(press(&mut panel, Key::Ctrl('c'), now), Outcome::done());
    press(&mut panel, text("k"), now);
    assert_eq!(panel.cursor, Some(Cursor::Item(0)));
    assert_eq!(
        press(&mut panel, Key::Ctrl('c'), now),
        Outcome::Handled(vec![Effect::Cancel])
    );
    // A selection copies instead.
    let context = Context {
        selection: Some("Work".into()),
        ..Context::default()
    };
    assert_eq!(
        panel.key(Key::Ctrl('c'), &context, now),
        Outcome::Handled(vec![Effect::Copy("Work".into())])
    );
}

#[test]
fn a_card_takes_keys_only_once_armed_and_always_needs_a_row() {
    let start = Instant::now();
    let mut panel = ready_panel(start);
    shell_card(&mut panel, start);
    // In insert mode, `y` is just text.
    type_text(&mut panel, "y", start);
    assert_eq!(panel.prompt.text(), "y");
    press(&mut panel, Key::Backspace, start);
    // Alt-k goes to the waiting card's header.
    press(&mut panel, Key::Alt('k'), start);
    assert_eq!(panel.cursor, Some(Cursor::Item(0)));
    assert_eq!(press(&mut panel, text("y"), start), Outcome::done());
    assert!(panel.session().unwrap().waiting());
    // Enter on the header does nothing, armed or not.
    let armed = start + ARMING;
    assert_eq!(press(&mut panel, enter(), armed), Outcome::done());
    // Rows: down to "Always allow" and Enter.
    press(&mut panel, text("j"), armed);
    press(&mut panel, text("j"), armed);
    assert_eq!(panel.cursor, Some(Cursor::Choice { item: 0, row: 1 }));
    let Outcome::Handled(effects) = press(&mut panel, enter(), armed) else {
        panic!("answered");
    };
    assert_eq!(
        effects,
        [Effect::Answer {
            id: PermissionId(1),
            option: Some(OptionId("always".into()))
        }]
    );
    assert!(!panel.session().unwrap().waiting());
    assert_eq!(panel.cursor, Some(Cursor::Prompt));
}

#[test]
fn arriving_again_restarts_arming() {
    let start = Instant::now();
    let mut panel = ready_panel(start);
    shell_card(&mut panel, start);
    press(&mut panel, Key::Alt('k'), start);
    let later = start + Duration::from_secs(5);
    press(&mut panel, Key::Alt('j'), later);
    press(&mut panel, Key::Alt('k'), later);
    assert_eq!(press(&mut panel, text("n"), later), Outcome::done());
    assert!(panel.session().unwrap().waiting());
    let Outcome::Handled(effects) = press(&mut panel, text("n"), later + ARMING) else {
        panic!("denied");
    };
    assert_eq!(
        effects,
        [Effect::Answer {
            id: PermissionId(1),
            option: Some(OptionId("no".into()))
        }]
    );
}

#[test]
fn entering_with_a_waiting_card_lands_on_it_in_normal_mode() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    shell_card(&mut panel, now);
    panel.enter(now);
    assert_eq!(panel.cursor, Some(Cursor::Item(0)));
    assert_eq!(panel.prompt.mode, Mode::Normal);
}

#[test]
fn mail_keys_do_nothing_and_window_keys_pass() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    panel
        .session_mut()
        .unwrap()
        .push_user("hi".into(), Vec::new());
    press(&mut panel, Key::Escape, now);
    press(&mut panel, text("k"), now);
    assert_eq!(press(&mut panel, text("e"), now), Outcome::Dropped);
    assert_eq!(press(&mut panel, text("#"), now), Outcome::Dropped);
    assert_eq!(press(&mut panel, text("g"), now), Outcome::Pass);
    assert_eq!(press(&mut panel, text(":"), now), Outcome::Pass);
    assert_eq!(press(&mut panel, Key::Alt('h'), now), Outcome::Pass);
    assert_eq!(
        press(&mut panel, text("u"), now),
        Outcome::Handled(vec![Effect::Undo])
    );
    assert_eq!(
        press(&mut panel, text("h"), now),
        Outcome::Handled(vec![Effect::LeaveLeft])
    );
}

#[test]
fn escape_never_enters_insert_mode() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    panel
        .session_mut()
        .unwrap()
        .push_user("hi".into(), Vec::new());
    press(&mut panel, Key::Escape, now);
    press(&mut panel, text("k"), now);
    press(&mut panel, Key::Escape, now);
    assert_eq!(panel.cursor, Some(Cursor::Prompt));
    assert_eq!(panel.prompt.mode, Mode::Normal);
    press(&mut panel, Key::Escape, now);
    assert_eq!(panel.prompt.mode, Mode::Normal);
    press(&mut panel, text("k"), now);
    press(&mut panel, text("A"), now);
    assert_eq!(panel.cursor, Some(Cursor::Prompt));
    assert_eq!(panel.prompt.mode, Mode::Insert);
}

#[test]
fn scope_rows_answer_at_once_and_the_block_returns_the_cursor() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    panel.toggle_grants(now);
    assert_eq!(panel.cursor, Some(Cursor::Access { item: None, row: 0 }));
    // No arming: a scope toggles the moment you ask, so turning one off
    // mid-session always works.
    assert_eq!(
        press(&mut panel, enter(), now),
        Outcome::Handled(vec![Effect::Grant(Control::Read)])
    );
    press(&mut panel, text("j"), now);
    assert_eq!(
        press(&mut panel, enter(), now),
        Outcome::Handled(vec![Effect::Grant(Control::Triage)])
    );
    // Space is the leader, never a toggle.
    assert_eq!(press(&mut panel, text(" "), now), Outcome::Pass);
    press(&mut panel, Key::Escape, now);
    assert!(!panel.grants_open);
    assert_eq!(panel.cursor, Some(Cursor::Prompt));
}

#[test]
fn a_new_session_keeps_the_old_transcript_above_a_divider() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    panel
        .session_mut()
        .unwrap()
        .push_user("old".into(), Vec::new());
    let session = Session::new(
        "acct".into(),
        "claude-code".into(),
        "Claude Code".into(),
        never,
        now,
    );
    panel.begin_session(session, now);
    assert_eq!(panel.sessions.len(), 1);
    let items = &panel.session().unwrap().items;
    assert_eq!(items.len(), 2);
    assert_eq!(items[1], Item::Notice(Notice::NewSession));
}

#[test]
fn with_no_harness_the_list_takes_the_cursor_and_there_is_no_prompt() {
    let now = Instant::now();
    let mut panel = Panel {
        account: "acct".into(),
        ..Panel::default()
    };
    panel.open_from_closed(now);
    assert_eq!(panel.cursor, Some(Cursor::Harness(0)));
    let context = Context {
        harnesses: 5,
        ..Context::default()
    };
    panel.key(text("j"), &context, now);
    assert_eq!(
        panel.key(enter(), &context, now),
        Outcome::Handled(vec![Effect::ChooseHarness(1)])
    );
    for _ in 0..10 {
        panel.key(text("j"), &context, now);
    }
    assert_eq!(
        panel.key(enter(), &context, now),
        Outcome::Handled(vec![Effect::OpenHarnessSettings])
    );
    // `i` has no prompt to go to.
    assert_eq!(panel.key(text("i"), &context, now), Outcome::Pass);
}

#[test]
fn stopping_keeps_the_queue_and_steering_sends_it() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    start_turn(&mut panel, now);
    type_text(&mut panel, "and Bo", now);
    press(&mut panel, enter(), now);
    // Stop from the transcript: the queue stays.
    press(&mut panel, Key::Escape, now);
    panel
        .session_mut()
        .unwrap()
        .push_user("x".into(), Vec::new());
    press(&mut panel, text("k"), now);
    assert_eq!(
        press(&mut panel, Key::Ctrl('c'), now),
        Outcome::Handled(vec![Effect::Cancel])
    );
    let follow = panel.session_mut().unwrap().apply(
        HostEvent::TurnEnded {
            turn: TurnId(1),
            reason: TurnEndReason::Cancelled,
        },
        now,
    );
    assert!(follow.is_empty());
    assert!(panel.session().unwrap().queue.is_some());
    // A steer (Ctrl-Enter on an empty prompt) sends it once the turn stops.
    start_turn(&mut panel, now);
    press(&mut panel, text("i"), now);
    press(
        &mut panel,
        Key::Enter {
            shift: false,
            ctrl: true,
        },
        now,
    );
    let follow = panel.session_mut().unwrap().apply(
        HostEvent::TurnEnded {
            turn: TurnId(1),
            reason: TurnEndReason::Cancelled,
        },
        now,
    );
    assert_eq!(follow, [Follow::SendQueue]);
}

#[test]
fn coming_back_to_a_card_arms_it_again() {
    let start = Instant::now();
    let mut panel = ready_panel(start);
    shell_card(&mut panel, start);
    press(&mut panel, Key::Alt('k'), start);
    // Leave and come back long after: the card isn't armed on arrival.
    let later = start + Duration::from_secs(10);
    panel.enter(later);
    assert_eq!(panel.cursor, Some(Cursor::Item(0)));
    assert_eq!(press(&mut panel, text("y"), later), Outcome::done());
    assert!(panel.session().unwrap().waiting());
}

#[test]
fn a_cancelled_card_no_longer_waits() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    shell_card(&mut panel, now);
    assert!(panel.waiting());
    panel.session_mut().unwrap().apply(
        HostEvent::Exited {
            status: fell_agent::ExitInfo::Code(1),
            stderr_tail: String::new(),
        },
        now,
    );
    assert!(!panel.waiting());
}

#[test]
fn opening_goes_to_a_state_card_when_one_shows_and_otherwise_the_prompt() {
    let now = Instant::now();
    let mut panel = Panel {
        account: "acct".into(),
        ..Panel::default()
    };
    let session = Session::new(
        "acct".into(),
        "claude-code".into(),
        "Claude Code".into(),
        never,
        now,
    );
    panel.begin_session(session, now);
    // Starting has no card: the prompt, in insert mode, where a message
    // queues.
    panel.open_from_closed(now);
    assert_eq!(panel.cursor, Some(Cursor::Prompt));
    assert_eq!(panel.prompt.mode, prompt::Mode::Insert);
    // Closed, then a card shows: opening lands on it, in normal mode, so
    // its keys work and nothing lands in the prompt.
    panel.open = false;
    panel.session_mut().unwrap().state = HostState::NotInstalled {
        hint: "npm i -g x".into(),
    };
    panel.open_from_closed(now);
    assert_eq!(panel.cursor, Some(Cursor::State));
    assert_eq!(panel.prompt.mode, prompt::Mode::Normal);
    // Never installed: no prompt to queue into for a harness that isn't there.
    assert!(!panel.has_prompt());
    // Once a harness has run, the prompt stays even if it later goes missing.
    panel.session_mut().unwrap().ever_ready = true;
    assert!(panel.has_prompt());
    panel.session_mut().unwrap().ever_ready = false;
    assert_eq!(
        press(&mut panel, enter(), now),
        Outcome::Handled(vec![Effect::ChooseAnother])
    );
}

#[test]
fn send_now_steers_the_queue_and_its_x_drops_it() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    start_turn(&mut panel, now);
    type_text(&mut panel, "and Bo", now);
    press(&mut panel, enter(), now);
    assert!(panel.session().unwrap().queue.is_some());
    // The mouse's steer: stop, and the queue goes once the turn stops.
    assert_eq!(panel.send_now(), vec![Effect::Cancel]);
    let follow = panel.session_mut().unwrap().apply(
        HostEvent::TurnEnded {
            turn: TurnId(1),
            reason: TurnEndReason::Cancelled,
        },
        now,
    );
    assert_eq!(follow, [Follow::SendQueue]);
    // × drops what's queued, and Send now then has nothing to send.
    start_turn(&mut panel, now);
    type_text(&mut panel, "later", now);
    press(&mut panel, enter(), now);
    panel.drop_queue();
    assert!(panel.session().unwrap().queue.is_none());
    assert!(panel.send_now().is_empty());
}

#[test]
fn a_new_session_cancels_the_old_harness_cards() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    shell_card(&mut panel, now);
    assert!(panel.waiting());
    // `+`: the old host's permission IDs restart in the new one, so its
    // card can't stay answerable.
    let session = Session::new(
        "acct".into(),
        "claude-code".into(),
        "Claude Code".into(),
        never,
        now,
    );
    panel.begin_session(session, now);
    assert!(!panel.waiting());
    assert!(panel.session().unwrap().items.iter().any(|item| matches!(
        item,
        Item::Permission(card) if card.outcome == Some(CardOutcome::Cancelled)
    )));
}

#[test]
fn only_the_active_turn_settles_a_steer() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    start_turn(&mut panel, now);
    type_text(&mut panel, "and Bo", now);
    press(&mut panel, enter(), now);
    assert_eq!(panel.send_now(), vec![Effect::Cancel]);
    // A turn the host had queued behind the active one is cancelled first:
    // the steer waits for the active turn.
    let session = panel.session_mut().unwrap();
    let follow = session.apply(
        HostEvent::TurnEnded {
            turn: TurnId(2),
            reason: TurnEndReason::Cancelled,
        },
        now,
    );
    assert!(follow.is_empty());
    let follow = session.apply(
        HostEvent::TurnEnded {
            turn: TurnId(1),
            reason: TurnEndReason::Cancelled,
        },
        now,
    );
    assert_eq!(follow, [Follow::SendQueue]);
}

#[test]
fn stop_and_dropping_the_queue_undo_a_pending_send_now() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    let cancelled = |panel: &mut Panel| {
        panel.session_mut().unwrap().apply(
            HostEvent::TurnEnded {
                turn: TurnId(1),
                reason: TurnEndReason::Cancelled,
            },
            now,
        )
    };
    // Send now, then a plain stop before the turn has stopped: nothing goes.
    start_turn(&mut panel, now);
    type_text(&mut panel, "and Bo", now);
    press(&mut panel, enter(), now);
    panel.send_now();
    assert_eq!(panel.stop(), vec![Effect::Cancel]);
    assert!(cancelled(&mut panel).is_empty());
    assert!(panel.session().unwrap().queue.is_some());
    // Send now, then ×, then fresh text queued: it doesn't inherit the steer.
    start_turn(&mut panel, now);
    panel.send_now();
    panel.drop_queue();
    type_text(&mut panel, "later", now);
    press(&mut panel, enter(), now);
    assert!(cancelled(&mut panel).is_empty());
}

#[test]
fn the_keyboard_reaches_the_first_run_scope_rows() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    panel.session_mut().unwrap().items.insert(0, Item::Access);
    panel
        .session_mut()
        .unwrap()
        .push_user("hi".into(), Vec::new());
    press(&mut panel, Key::Escape, now);
    press(&mut panel, text("k"), now);
    press(&mut panel, text("k"), now);
    assert_eq!(panel.cursor, Some(Cursor::Item(0)));
    press(&mut panel, text("j"), now);
    assert_eq!(
        panel.cursor,
        Some(Cursor::Access {
            item: Some(0),
            row: 0
        })
    );
    assert_eq!(
        press(&mut panel, enter(), now),
        Outcome::Handled(vec![Effect::Grant(Control::Read)])
    );
    press(&mut panel, text("k"), now);
    assert_eq!(panel.cursor, Some(Cursor::Item(0)));
    for _ in 0..4 {
        press(&mut panel, text("j"), now);
    }
    // Past the last row: on to the next item.
    press(&mut panel, text("j"), now);
    assert_eq!(panel.cursor, Some(Cursor::Item(1)));
}

#[test]
fn a_launch_error_before_start_means_it_cant_start() {
    let now = Instant::now();
    let mut panel = Panel {
        account: "acct".into(),
        ..Panel::default()
    };
    let session = Session::new(
        "acct".into(),
        "my-agent".into(),
        "My agent".into(),
        never,
        now,
    );
    panel.begin_session(session, now);
    panel.session_mut().unwrap().apply(
        HostEvent::Error(fell_agent::HostError::Workspace(std::io::Error::other(
            "no such folder",
        ))),
        now,
    );
    assert!(matches!(
        panel.session().unwrap().state,
        HostState::Failed(_)
    ));
}

#[test]
fn up_takes_a_queued_message_back_with_its_chips() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    start_turn(&mut panel, now);
    let ada = Chip::Thread {
        id: "t1".into(),
        subject: "Q3 numbers".into(),
    };
    let on_ada = Context {
        chip: Some(ada.clone()),
        ..Context::default()
    };
    panel.key(text("and Bo"), &on_ada, now);
    panel.key(enter(), &on_ada, now);
    assert!(panel.session().unwrap().queue.is_some());
    // Moved to another thread, then took the message back to edit.
    let on_other = Context {
        chip: Some(Chip::Thread {
            id: "t2".into(),
            subject: "Lunch".into(),
        }),
        ..Context::default()
    };
    panel.key(Key::Up, &on_other, now);
    assert_eq!(panel.prompt.text(), "and Bo");
    assert_eq!(panel.chips(&on_other), [ada]);
}

#[test]
fn an_answered_card_says_what_was_decided() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    shell_card(&mut panel, now);
    press(&mut panel, Key::Escape, now);
    press(&mut panel, text("k"), now);
    let armed = now + ARMING;
    press(&mut panel, text("y"), armed);
    assert!(panel.session().unwrap().items.iter().any(|item| matches!(
        item,
        Item::Permission(card) if matches!(
            &card.outcome,
            Some(CardOutcome::Chosen { kind: PermissionKind::AllowOnce, label })
                if label == "Allowed once"
        )
    )));
}

#[test]
fn a_click_on_an_old_sessions_card_never_answers_the_new_one() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    shell_card(&mut panel, now);
    let old = panel
        .session()
        .unwrap()
        .items
        .iter()
        .position(|item| matches!(item, Item::Permission(_)))
        .unwrap();
    let session = Session::new(
        "acct".into(),
        "claude-code".into(),
        "Claude Code".into(),
        never,
        now,
    );
    panel.begin_session(session, now);
    // The new harness asks with the same request ID.
    shell_card(&mut panel, now);
    let effects = panel.answer_click(old, PermissionId(1), OptionId("once".into()), now);
    assert!(effects.is_empty());
    assert!(panel.waiting());
    // The new card, clicked where it's drawn, answers.
    let new = panel.session().unwrap().items.len() - 1;
    assert_eq!(
        panel.answer_click(new, PermissionId(1), OptionId("no".into()), now),
        vec![Effect::Answer {
            id: PermissionId(1),
            option: Some(OptionId("no".into())),
        }]
    );
    // And it records the new card's decision, not the old card's options.
    assert!(matches!(
        panel.session().unwrap().items.last(),
        Some(Item::Permission(card)) if matches!(
            &card.outcome,
            Some(CardOutcome::Chosen { kind: PermissionKind::RejectOnce, label })
                if label == "Denied"
        )
    ));
}

#[test]
fn a_start_failure_survives_the_exit_that_follows() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    let session = panel.session_mut().unwrap();
    session.state = HostState::Starting { since: now };
    session.apply(
        HostEvent::Error(fell_agent::HostError::Protocol(
            "session/new rejected".into(),
        )),
        now,
    );
    session.apply(
        HostEvent::Exited {
            status: fell_agent::ExitInfo::Code(1),
            stderr_tail: String::new(),
        },
        now,
    );
    assert!(matches!(session.state, HostState::Failed(_)));
}

#[test]
fn up_on_the_queue_drops_a_pending_send_now_and_shows_every_chip() {
    let now = Instant::now();
    let mut panel = ready_panel(now);
    start_turn(&mut panel, now);
    let chip = |id: &str| Chip::Thread {
        id: id.into(),
        subject: id.into(),
    };
    let draft = |subject: &str| Chip::Draft {
        id: "d1".into(),
        subject: subject.into(),
    };
    for next in [
        chip("t1"),
        draft("Draft notes"),
        chip("t2"),
        draft("Quarterly notes"),
    ] {
        let context = Context {
            chip: Some(next),
            ..Context::default()
        };
        panel.key(text("Check this"), &context, now);
        panel.key(enter(), &context, now);
    }
    panel.send_now();
    panel.key(Key::Up, &Context::default(), now);
    assert!(!panel.session().unwrap().steering);
    assert_eq!(
        panel.chip_label(&Context::default()).as_deref(),
        Some("Draft · Quarterly notes · 2 threads")
    );
    assert_eq!(
        panel.chips(&Context::default()),
        [chip("t1"), draft("Quarterly notes"), chip("t2")]
    );
}
