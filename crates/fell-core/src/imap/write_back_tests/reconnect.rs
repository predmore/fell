//! The in-process server drops authentication while Fell is offline. Each
//! case reopens the mailbox file before allowing writes to reach the server.

use super::*;
use crate::imap::session::WriteSession;
use std::path::Path;

fn message(id: &str, subject: &str) -> Vec<u8> {
    raw_message(
        id,
        None,
        subject,
        "Other Client <other@x>",
        "Fixture body",
        "",
    )
}

impl Fixture {
    fn offline_then_restart(mut self, path: &Path) -> Self {
        let pending: Vec<_> = self
            .store
            .outbox(&self.account.id)
            .unwrap()
            .into_iter()
            .filter(|row| row.state == OutboxState::Pending)
            .map(|row| row.id)
            .collect();
        assert!(!pending.is_empty());

        self.clear_commands();
        self.server.writes.lock().unwrap().close_on_login = true;
        let offline = self.account_config().replay_outbox(&self.store);
        assert!(offline.is_err() || offline.is_ok_and(|report| report.interrupted.is_some()));
        let commands = self.commands();
        assert!(
            commands
                .iter()
                .any(|line| matches!(line.as_str(), "LOGIN" | "LOGIN literal")),
            "{commands:?}"
        );
        assert!(self.mutations().is_empty());

        drop(self.store);
        self.store = Store::open(path).unwrap();
        for id in pending {
            assert_eq!(
                self.store.outbox_state(&self.account.id, id).unwrap(),
                Some(OutboxState::Pending)
            );
        }
        self.server.writes.lock().unwrap().close_on_login = false;
        self.make_due();
        self.clear_commands();
        self
    }

    fn edit_from_another_client(&self, edit: impl FnOnce(&mut WriteSession)) {
        let mut client = WriteSession::open(&config(self.server.addr.port())).unwrap();
        edit(&mut client);
        client.logout();
        self.clear_commands();
    }

    fn mutations(&self) -> Vec<String> {
        without_tags(&self.commands())
            .into_iter()
            .filter(|command| {
                [
                    "UID MOVE ",
                    "UID COPY ",
                    "CREATE ",
                    "UID STORE ",
                    "UID EXPUNGE ",
                    "APPEND ",
                ]
                .iter()
                .any(|prefix| command.starts_with(prefix))
            })
            .collect()
    }

    fn check_notice_after_restart(mut self, path: &Path, reason: DropReason) -> Self {
        let mutations = self.mutations();
        let report = self.replay_as_window();
        assert_eq!((report.sent, report.waiting), (0, 0), "{report:?}");
        assert_eq!(report.dropped.len(), 1, "{report:?}");
        assert_eq!(report.dropped[0].reason, reason);
        assert_eq!(self.mutations(), mutations);
        let status = self
            .store
            .write_back_status(&self.account.id, true)
            .unwrap();
        assert_eq!(status.retrying, 0);
        assert_eq!(status.notices.len(), 1);
        assert_eq!(status.notices[0].1, report.dropped[0]);

        drop(self.store);
        self.store = Store::open(path).unwrap();
        self.clear_commands();
        assert_eq!(self.replay_as_window(), Default::default());
        assert!(self.mutations().is_empty());
        assert_eq!(
            self.store
                .write_back_status(&self.account.id, true)
                .unwrap(),
            status
        );
        self
    }
}

#[derive(Clone, Copy, Debug)]
enum Filing {
    Archive,
    Move,
    Trash,
    Spam,
    NotSpam,
}

impl Filing {
    const ALL: [Self; 5] = [
        Self::Archive,
        Self::Move,
        Self::Trash,
        Self::Spam,
        Self::NotSpam,
    ];

    fn source(self) -> &'static str {
        match self {
            Self::NotSpam => "Bulk",
            _ => "INBOX",
        }
    }

    fn destination(self) -> &'static str {
        match self {
            Self::Archive => "Archive",
            Self::Move => "Work",
            Self::Trash => "Deleted Items",
            Self::Spam => "Bulk",
            Self::NotSpam => "INBOX",
        }
    }

    fn fixture(self, path: &Path) -> Fixture {
        let mut state = state();
        state.mailboxes.extend([
            mailbox("Deleted Items", "\\Trash", 50, &[]),
            mailbox("Bulk", "\\Junk", 60, &[]),
        ]);
        if matches!(self, Self::NotSpam) {
            let alpha = state.mailboxes[0].messages.remove(0);
            state.mailboxes[4].messages.push(alpha);
        }
        Fixture::with(Store::open(path).unwrap(), state)
    }

    fn queue(self, fixture: &Fixture, thread: &ThreadId) {
        let store = &fixture.store;
        let account = &fixture.account.id;
        let from = self.source();
        match self {
            Self::Archive => store.archive_thread(account, thread, from).unwrap(),
            Self::Move => store
                .move_thread(account, thread, from, self.destination())
                .unwrap(),
            Self::Trash => store.delete_thread(account, thread, from).unwrap(),
            Self::Spam | Self::NotSpam => store
                .spam_threads(account, std::slice::from_ref(thread), from)
                .unwrap(),
        };
    }
}

#[test]
fn every_filing_route_can_be_undone_before_and_after_an_offline_restart() {
    for filing in Filing::ALL {
        let (_dir, path) = write_back_db("filing-reconnect");
        let fx = filing.fixture(&path);
        let from = filing.source();
        let to = filing.destination();
        let alpha = fx.thread(from, "Alpha");

        filing.queue(&fx, &alpha);
        fx.store.undo(&fx.account.id).unwrap();
        fx.clear_commands();
        assert_eq!(fx.replay_as_window().sent, 0, "{filing:?}");
        assert!(fx.mutations().is_empty(), "{filing:?}");

        filing.queue(&fx, &alpha);
        let fx = fx.offline_then_restart(&path);
        fx.deliver(to, 9, message("concurrent@x", "Concurrent"));
        assert_eq!(fx.replay_as_window().sent, 1, "{filing:?}");
        assert_eq!(fx.replay_as_window().sent, 0, "{filing:?}");
        assert_eq!(fx.mutations(), [format!("UID MOVE 1 \"{to}\"")]);
        assert!(!fx.on_server(from).iter().any(|(_, title)| title == "Alpha"));
        assert_eq!(
            fx.on_server(to)
                .into_iter()
                .filter(|(uid, _)| *uid >= 9)
                .collect::<Vec<_>>(),
            [(9, "Concurrent".into()), (10, "Alpha".into())]
        );

        fx.store.undo(&fx.account.id).unwrap();
        fx.clear_commands();
        assert_eq!(fx.replay_as_window().sent, 1, "{filing:?}");
        assert_eq!(fx.mutations(), [format!("UID MOVE 10 \"{from}\"")]);
        assert!(fx.on_server(from).iter().any(|(_, title)| title == "Alpha"));
        assert_eq!(
            fx.on_server(to)
                .into_iter()
                .filter(|(uid, _)| *uid >= 9)
                .collect::<Vec<_>>(),
            [(9, "Concurrent".into())]
        );
    }
}

#[test]
fn a_reused_source_uid_invalidates_every_filing_route_after_reconnect() {
    for filing in Filing::ALL {
        let (_dir, path) = write_back_db("filing-reset");
        let fx = filing.fixture(&path);
        let from = filing.source();
        filing.queue(&fx, &fx.thread(from, "Alpha"));
        let fx = fx.offline_then_restart(&path);
        {
            let mut server = fx.server.state.lock().unwrap();
            let source = server
                .mailboxes
                .iter_mut()
                .find(|m| m.name == from)
                .unwrap();
            source.uidvalidity += 1;
            source.messages[0].raw = message("replacement@x", "Replacement");
        }
        let fx = fx.check_notice_after_restart(&path, DropReason::FolderReset);
        assert!(fx.mutations().is_empty(), "{filing:?}");
        assert_eq!(fx.on_server(from)[0], (1, "Replacement".into()));
    }
}

#[test]
fn a_move_never_chases_mail_that_another_client_moved_while_fell_was_offline() {
    let (_dir, path) = write_back_db("filing-concurrent-move");
    let fx = Filing::Archive.fixture(&path);
    let alpha = fx.thread("INBOX", "Alpha");
    Filing::Archive.queue(&fx, &alpha);
    let fx = fx.offline_then_restart(&path);
    fx.edit_from_another_client(|client| {
        client.select("INBOX").unwrap();
        client.uid_move(&[1], "Work").unwrap();
    });

    for _ in 1..super::super::write_back::MAX_ATTEMPTS {
        fx.make_due();
        assert_eq!(fx.replay_as_window().waiting, 1);
    }
    fx.make_due();
    assert_eq!(fx.mutations(), ["UID MOVE 1 \"Archive\""]);
    let fx = fx.check_notice_after_restart(&path, DropReason::MoveSourceGone);
    assert_eq!(fx.on_server("INBOX"), [(2, "Bravo".into())]);
    assert!(fx.on_server("Archive").is_empty());
    assert_eq!(fx.on_server("Work"), [(1, "Alpha".into())]);
    fx.store.undo(&fx.account.id).unwrap();
    assert_eq!(fx.replay_as_window().sent, 0);
    assert!(fx.mutations().is_empty());
    assert_eq!(
        fx.store.unconfirmed_server_moves(&fx.account.id).unwrap()[0].reason,
        DropReason::UnconfirmedReverse
    );
}

#[test]
fn read_unread_star_and_unstar_survive_offline_restart_and_undo() {
    for (change, flag, was_set) in [
        (FlagChange::Read, "\\Seen", false),
        (FlagChange::Unread, "\\Seen", true),
        (FlagChange::Star, "\\Flagged", false),
        (FlagChange::Unstar, "\\Flagged", true),
    ] {
        let (_dir, path) = write_back_db("flag-reconnect");
        let mut state = state();
        state.condstore = true;
        let message = &mut state.mailboxes[0].messages[0];
        message.flags.clear();
        if was_set {
            message.flags.push(flag.into());
        }
        // Bridge projects incoming \Flagged onto the local star on sync.
        let fx = Fixture::with_server_for_backend(
            Store::open(&path).unwrap(),
            TestServer::spawn(state),
            BackendKind::Bridge,
        );
        let alpha = fx.thread("INBOX", "Alpha");
        let queue = |fixture: &Fixture| {
            assert!(
                fixture
                    .store
                    .flag_threads(
                        &fixture.account.id,
                        std::slice::from_ref(&alpha),
                        "INBOX",
                        change,
                    )
                    .unwrap()
                    .is_some(),
                "{change:?} with local flags {:?}",
                fixture.local_flags(&alpha)
            );
        };
        queue(&fx);
        fx.store.undo(&fx.account.id).unwrap();
        fx.clear_commands();
        assert!(fx.replay_as_window().dropped.is_empty(), "{change:?}");
        assert_eq!(
            fx.flags("INBOX", 1).contains(&flag.into()),
            was_set,
            "{change:?}"
        );

        queue(&fx);
        let fx = fx.offline_then_restart(&path);
        let (other_kind, other_flag) = if flag == "\\Seen" {
            (OutboxKind::Flagged, "\\Flagged")
        } else {
            (OutboxKind::Seen, "\\Seen")
        };
        fx.edit_from_another_client(|client| {
            client.select("INBOX").unwrap();
            client.uid_store_flag(1, other_kind, true, None).unwrap();
        });
        assert_eq!(fx.replay_as_window().sent, 1, "{change:?}");
        let commands = fx.mutations();
        assert_eq!(fx.replay_as_window().sent, 0, "{change:?}");
        assert_eq!(fx.mutations(), commands);
        let flags = fx.flags("INBOX", 1);
        assert_eq!(flags.contains(&flag.into()), !was_set, "{change:?}");
        assert!(flags.contains(&other_flag.into()));

        fx.store.undo(&fx.account.id).unwrap();
        assert_eq!(fx.replay_as_window().sent, 1, "{change:?}");
        let flags = fx.flags("INBOX", 1);
        assert_eq!(flags.contains(&flag.into()), was_set, "{change:?}");
        assert!(flags.contains(&other_flag.into()));
        assert_eq!(fx.flags("INBOX", 2), ["\\Seen"]);
    }
}

#[test]
fn a_reused_uid_drops_each_system_flag_edit_with_a_durable_notice() {
    for (change, flag, was_set) in [
        (FlagChange::Read, "\\Seen", false),
        (FlagChange::Unread, "\\Seen", true),
        (FlagChange::Star, "\\Flagged", false),
        (FlagChange::Unstar, "\\Flagged", true),
    ] {
        let (_dir, path) = write_back_db("flag-reset");
        let mut state = state();
        let flags = &mut state.mailboxes[0].messages[0].flags;
        flags.clear();
        if was_set {
            flags.push(flag.into());
        }
        let fx = Fixture::with_server_for_backend(
            Store::open(&path).unwrap(),
            TestServer::spawn(state),
            BackendKind::Bridge,
        );
        let alpha = fx.thread("INBOX", "Alpha");
        assert!(
            fx.store
                .flag_threads(&fx.account.id, &[alpha], "INBOX", change)
                .unwrap()
                .is_some(),
            "{change:?}"
        );
        let fx = fx.offline_then_restart(&path);
        {
            let mut server = fx.server.state.lock().unwrap();
            let inbox = &mut server.mailboxes[0];
            inbox.uidvalidity += 1;
            inbox.messages[0].raw = message("replacement@x", "Replacement");
            inbox.messages[0].flags.push("OtherClient".into());
        }
        let fx = fx.check_notice_after_restart(&path, DropReason::FolderReset);
        assert_eq!(fx.on_server("INBOX")[0], (1, "Replacement".into()));
        let flags = fx.flags("INBOX", 1);
        assert_eq!(flags.contains(&flag.into()), was_set, "{change:?}");
        assert!(flags.contains(&"OtherClient".into()));
    }
}

#[test]
fn confirmed_trash_purge_only_expunges_its_uid_after_offline_restart() {
    let (_dir, path) = write_back_db("trash-reconnect");
    let fx = Fixture::with(
        Store::open(&path).unwrap(),
        state_with(vec![
            mailbox("INBOX", "", 7, &[]),
            mailbox(SERVER_TRASH, "\\Trash", 50, &[(11, "Alpha"), (12, "Bravo")]),
        ]),
    );
    let alpha = fx.thread(SERVER_TRASH, "Alpha");
    fx.store
        .purge_confirmed_threads(&fx.account.id, &[alpha], SERVER_TRASH, true)
        .unwrap();
    assert!(fx.store.undo(&fx.account.id).is_err());
    let fx = fx.offline_then_restart(&path);

    fx.edit_from_another_client(|client| {
        client.select(SERVER_TRASH).unwrap();
        client.mark_deleted(12).unwrap();
    });
    assert_eq!(fx.replay_as_window().sent, 1);
    assert_eq!(fx.replay_as_window().sent, 0);
    assert_eq!(
        fx.mutations(),
        ["UID STORE 11 +FLAGS.SILENT (\\Deleted)", "UID EXPUNGE 11"]
    );
    assert_eq!(fx.on_server(SERVER_TRASH), [(12, "Bravo".into())]);
    assert!(fx.flags(SERVER_TRASH, 12).contains(&"\\Deleted".into()));
}

#[test]
fn a_reused_trash_uid_drops_a_confirmed_purge_with_a_durable_notice() {
    let (_dir, path) = write_back_db("trash-reset");
    let fx = Fixture::with(
        Store::open(&path).unwrap(),
        state_with(vec![
            mailbox("INBOX", "", 7, &[]),
            mailbox(SERVER_TRASH, "\\Trash", 50, &[(11, "Alpha"), (12, "Bravo")]),
        ]),
    );
    let alpha = fx.thread(SERVER_TRASH, "Alpha");
    fx.store
        .purge_confirmed_threads(&fx.account.id, &[alpha], SERVER_TRASH, true)
        .unwrap();
    let fx = fx.offline_then_restart(&path);
    {
        let mut server = fx.server.state.lock().unwrap();
        let trash = &mut server.mailboxes[1];
        trash.uidvalidity += 1;
        trash.messages[0].raw = message("replacement@x", "Replacement");
    }
    let fx = fx.check_notice_after_restart(&path, DropReason::FolderReset);
    assert_eq!(
        fx.on_server(SERVER_TRASH),
        [(11, "Replacement".into()), (12, "Bravo".into())]
    );
    assert!(!fx.flags(SERVER_TRASH, 11).contains(&"\\Deleted".into()));
}

#[test]
fn imap_keyword_edits_reconnect_without_clobbering_another_keyword() {
    for add in [true, false] {
        let (_dir, path) = write_back_db("keyword-reconnect");
        let mut state = state();
        if !add {
            state.mailboxes[0].messages[0].flags.push("Review".into());
        }
        let fx = Fixture::with(Store::open(&path).unwrap(), state);
        let alpha = fx.thread("INBOX", "Alpha");
        let edit = if add {
            crate::LabelChange::Add("Review".into())
        } else {
            crate::LabelChange::Remove("Review".into())
        };

        fx.store
            .label_thread(&fx.account.id, &alpha, edit.clone())
            .unwrap();
        fx.store.undo(&fx.account.id).unwrap();
        fx.clear_commands();
        assert!(fx.replay_as_window().dropped.is_empty());
        assert!(fx.mutations().is_empty());

        fx.store.label_thread(&fx.account.id, &alpha, edit).unwrap();
        let fx = fx.offline_then_restart(&path);
        fx.edit_from_another_client(|client| {
            client.select("INBOX").unwrap();
            client.set_keyword(1, "OtherClient", true).unwrap();
        });
        assert!(fx.replay_as_window().dropped.is_empty());
        let writes = fx.mutations();
        assert_eq!(writes.len(), 1);
        assert_eq!(fx.replay_as_window().sent, 0);
        assert_eq!(fx.mutations(), writes);
        assert_eq!(fx.flags("INBOX", 1).contains(&"Review".into()), add);
        assert!(fx.flags("INBOX", 1).contains(&"OtherClient".into()));

        fx.store.undo(&fx.account.id).unwrap();
        assert!(fx.replay_as_window().dropped.is_empty());
        assert_eq!(fx.flags("INBOX", 1).contains(&"Review".into()), !add);
        assert!(fx.flags("INBOX", 1).contains(&"OtherClient".into()));
        assert_eq!(fx.flags("INBOX", 2), ["\\Seen"]);
    }
}

#[test]
fn confirmed_sent_filing_appends_once_after_reconnect() {
    let (_dir, path) = write_back_db("sent-reconnect");
    let fx = Fixture::with(
        Store::open(&path).unwrap(),
        state_with(vec![
            mailbox("INBOX", "", 7, &[(1, "Alpha")]),
            mailbox("Filed mail", "\\Sent", 65, &[]),
        ]),
    );
    record_reply(&fx, true);
    assert!(fx.store.undo(&fx.account.id).is_err());
    let fx = fx.offline_then_restart(&path);

    fx.deliver(
        "Filed mail",
        9,
        message("other-client@x", "Other sent message"),
    );
    assert_eq!(fx.replay_as_window().sent, 1);
    assert_eq!(fx.replay_as_window().sent, 0);
    assert_eq!(fx.mutations(), ["APPEND Filed mail"]);
    assert_eq!(
        fx.on_server("Filed mail"),
        [(9, "Other sent message".into()), (10, "Re: Alpha".into())]
    );
    fx.sync();
    assert_eq!(
        fx.subjects("Filed mail"),
        ["Other sent message", "Re: Alpha"]
    );
}

#[test]
fn bridge_label_edits_reconnect_and_undo_without_touching_other_copies() {
    for add in [true, false] {
        let (_dir, path) = write_back_db("bridge-label-reconnect");
        let mut state = state();
        let existing = if add { &[][..] } else { &[(1, "Alpha")][..] };
        state
            .mailboxes
            .push(mailbox("Labels/Review", "", 80, existing));
        let fx = Fixture::with_server_for_backend(
            Store::open(&path).unwrap(),
            TestServer::spawn(state),
            BackendKind::Bridge,
        );
        let alpha = fx.thread("INBOX", "Alpha");
        let edit = if add {
            crate::LabelChange::Add("Review".into())
        } else {
            crate::LabelChange::Remove("Review".into())
        };

        fx.store
            .label_thread(&fx.account.id, &alpha, edit.clone())
            .unwrap();
        fx.store.undo(&fx.account.id).unwrap();
        fx.clear_commands();
        assert!(fx.replay_as_window().dropped.is_empty());
        assert!(fx.mutations().is_empty());

        fx.store.label_thread(&fx.account.id, &alpha, edit).unwrap();
        let fx = fx.offline_then_restart(&path);
        fx.deliver("Labels/Review", 9, message("another@x", "Concurrent"));
        assert!(fx.replay_as_window().dropped.is_empty());
        let applied = fx.mutations();
        if add {
            assert_eq!(applied, ["UID COPY 1 \"Labels/Review\""]);
        } else {
            assert_eq!(
                applied,
                ["UID STORE 1 +FLAGS.SILENT (\\Deleted)", "UID EXPUNGE 1"]
            );
        }
        assert!(fx.replay_as_window().dropped.is_empty());
        assert_eq!(fx.mutations(), applied);
        assert_eq!(
            fx.on_server("Labels/Review")
                .iter()
                .any(|(_, title)| title == "Alpha"),
            add
        );

        fx.store.undo(&fx.account.id).unwrap();
        assert!(fx.replay_as_window().dropped.is_empty());
        let labels = fx.on_server("Labels/Review");
        assert_eq!(labels.iter().any(|(_, title)| title == "Alpha"), !add);
        assert!(labels.contains(&(9, "Concurrent".into())));
        assert_eq!(
            fx.on_server("INBOX"),
            [(1, "Alpha".into()), (2, "Bravo".into())]
        );
    }
}

#[test]
fn bridge_label_removal_waits_for_its_add_across_restart() {
    let (_dir, path) = write_back_db("bridge-label-dependent-remove");
    let mut state = state();
    state.mailboxes.push(mailbox("Labels/Review", "", 80, &[]));
    let fx = Fixture::with_server_for_backend(
        Store::open(&path).unwrap(),
        TestServer::spawn(state),
        BackendKind::Bridge,
    );
    let account = &fx.account.id;
    let alpha = fx.thread("INBOX", "Alpha");
    for edit in [
        crate::LabelChange::Add("Review".into()),
        crate::LabelChange::Remove("Review".into()),
    ] {
        fx.store.label_thread(account, &alpha, edit).unwrap();
    }
    fx.server.writes.lock().unwrap().refuse_select_mailbox = Some("INBOX".into());
    fx.clear_commands();
    let report = fx.replay_as_window();
    assert_eq!((report.sent, report.waiting), (0, 2));
    assert!(report.dropped.is_empty());
    let rows = fx.store.outbox(account).unwrap();
    assert_eq!(rows[1].reverses, Some(rows[0].id));
    assert_eq!((rows[1].state, rows[1].attempts), (OutboxState::Pending, 0));
    assert!(fx.mutations().is_empty());
    assert!(fx.on_server("Labels/Review").is_empty());

    let fx = fx.offline_then_restart(&path);
    fx.server.writes.lock().unwrap().refuse_select_mailbox = None;
    let report = fx.replay_as_window();
    assert_eq!(report.waiting, 0);
    assert!(report.dropped.is_empty());
    assert!(
        fx.store
            .outbox(&fx.account.id)
            .unwrap()
            .iter()
            .all(|row| row.state == OutboxState::Done)
    );
    assert_eq!(
        fx.mutations(),
        [
            "UID COPY 1 \"Labels/Review\"",
            "UID STORE 1 +FLAGS.SILENT (\\Deleted)",
            "UID EXPUNGE 1",
        ]
    );
    assert!(fx.on_server("Labels/Review").is_empty());
    assert_eq!(
        fx.on_server("INBOX"),
        [(1, "Alpha".into()), (2, "Bravo".into())]
    );
}

#[test]
fn undo_of_a_discarded_unsent_draft_restores_the_local_body() {
    let (dir, path) = write_back_db("draft-undo-before-first-save");
    let fx = draft_fixture(Store::open(&path).unwrap());
    {
        let hub = draft_hub(&dir.path().join("drafts"), &fx);
        queue_draft_body(&hub, "Local draft");
    }
    let fx = fx.offline_then_restart(&path);
    fx.store
        .discard_compose_drafts(&fx.account.id, &["draft-test".into()])
        .unwrap();
    assert!(fx.store.load_compose("draft-test").unwrap().is_none());
    assert_eq!(fx.replay_as_window(), Default::default());
    assert!(fx.mutations().is_empty());

    fx.store.undo(&fx.account.id).unwrap();
    assert_eq!(
        fx.store.load_compose("draft-test").unwrap().unwrap().body,
        "Local draft"
    );
    assert!(fx.on_server(SERVER_DRAFTS).is_empty());
}

#[test]
fn draft_save_replace_and_discard_reconnect_without_touching_other_drafts() {
    use crate::compose::{DraftHub, DraftSession};

    let (dir, path) = write_back_db("draft-reconnect");
    let home = dir.path().join("drafts");
    let fx = draft_fixture(Store::open(&path).unwrap());
    {
        let hub = draft_hub(&home, &fx);
        queue_draft_body(&hub, "Initial draft");
    }

    let fx = fx.offline_then_restart(&path);
    fx.deliver(SERVER_DRAFTS, 9, message("another@x", "Concurrent draft"));
    assert_eq!(fx.replay_as_window().sent, 1);
    assert_eq!(fx.replay_as_window().sent, 0);
    assert_eq!(fx.mutations(), [format!("APPEND {SERVER_DRAFTS}")]);

    {
        let mut draft = DraftSession::open_with_store(
            &home.join("draft-test"),
            fx.account.id.clone(),
            &fx.store,
        )
        .unwrap();
        draft.bind_store(&path);
        let hub = DraftHub::new();
        hub.on_server_draft_queued(fx.account.id.clone(), || {});
        hub.insert(draft);
        queue_draft_body(&hub, "Revised draft");
    }

    let fx = fx.offline_then_restart(&path);
    assert_eq!(fx.replay_as_window().sent, 1);
    assert_eq!(fx.replay_as_window().sent, 0);
    assert_eq!(
        fx.mutations(),
        [
            format!("APPEND {SERVER_DRAFTS}"),
            "UID STORE 10 +FLAGS.SILENT (\\Deleted)".into(),
            "UID EXPUNGE 10".into(),
        ]
    );
    {
        let state = fx.server.state.lock().unwrap();
        let replaced = &state.mailboxes[1].messages[1];
        assert_eq!(replaced.uid, 11);
        assert!(String::from_utf8_lossy(&replaced.raw).contains("Revised draft"));
    }
    assert_eq!(
        fx.on_server(SERVER_DRAFTS),
        [(9, "Concurrent draft".into()), (11, "Weekly notes".into())]
    );

    fx.store
        .discard_compose_drafts(&fx.account.id, &["draft-test".into()])
        .unwrap();
    let fx = fx.offline_then_restart(&path);
    assert_eq!(fx.replay_as_window().sent, 1);
    assert_eq!(fx.replay_as_window().sent, 0);
    assert_eq!(
        fx.mutations(),
        ["UID STORE 11 +FLAGS.SILENT (\\Deleted)", "UID EXPUNGE 11"]
    );
    assert_eq!(
        fx.on_server(SERVER_DRAFTS),
        [(9, "Concurrent draft".into())]
    );
}

#[test]
fn bridge_label_remove_after_restart_keeps_a_new_epochs_copy_even_after_sync() {
    let (_dir, path) = write_back_db("bridge-label-reset");
    let mut state = state();
    state
        .mailboxes
        .push(mailbox("Labels/Review", "", 80, &[(1, "Alpha")]));
    let fx = Fixture::with_server_for_backend(
        Store::open(&path).unwrap(),
        TestServer::spawn(state),
        BackendKind::Bridge,
    );
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store
        .label_thread(
            &fx.account.id,
            &alpha,
            crate::LabelChange::Remove("Review".into()),
        )
        .unwrap();

    let fx = fx.offline_then_restart(&path);
    {
        let mut state = fx.server.state.lock().unwrap();
        let label = state.mailboxes.last_mut().unwrap();
        label.uidvalidity += 1;
        label.messages.clear();
        label.uidnext = Some(1);
    }
    fx.edit_from_another_client(|client| {
        client.select("INBOX").unwrap();
        client.uid_copy(1, "Labels/Review").unwrap();
    });
    // A fetch may record the replacement copy before the pending remove
    // is replayed. Its UID now names a copy from a different epoch.
    fx.sync();
    fx.clear_commands();
    let fx = fx.check_notice_after_restart(&path, DropReason::FolderReset);
    assert_eq!(fx.on_server("Labels/Review"), [(1, "Alpha".into())]);
    assert_eq!(
        fx.on_server("INBOX"),
        [(1, "Alpha".into()), (2, "Bravo".into())]
    );
}

#[test]
fn bridge_label_add_drops_when_its_source_uid_is_reused() {
    let (_dir, path) = write_back_db("bridge-label-add-reset");
    let mut state = state();
    state.mailboxes.push(mailbox("Labels/Review", "", 80, &[]));
    let fx = Fixture::with_server_for_backend(
        Store::open(&path).unwrap(),
        TestServer::spawn(state),
        BackendKind::Bridge,
    );
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store
        .label_thread(
            &fx.account.id,
            &alpha,
            crate::LabelChange::Add("Review".into()),
        )
        .unwrap();

    let fx = fx.offline_then_restart(&path);
    {
        let mut state = fx.server.state.lock().unwrap();
        let inbox = &mut state.mailboxes[0];
        inbox.uidvalidity += 1;
        inbox.messages[0].raw = message("replacement@x", "Replacement");
    }
    let fx = fx.check_notice_after_restart(&path, DropReason::FolderReset);
    assert_eq!(fx.on_server("INBOX")[0], (1, "Replacement".into()));
    assert!(fx.on_server("Labels/Review").is_empty());
}

#[test]
fn bridge_label_copy_with_a_lost_reply_does_not_retry_after_a_destination_reset() {
    let (_dir, path) = write_back_db("bridge-label-copy-reset");
    let mut state = state();
    state.mailboxes.push(mailbox("Labels/Review", "", 80, &[]));
    let fx = Fixture::with_server_for_backend(
        Store::open(&path).unwrap(),
        TestServer::spawn(state),
        BackendKind::Bridge,
    );
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store
        .label_thread(
            &fx.account.id,
            &alpha,
            crate::LabelChange::Add("Review".into()),
        )
        .unwrap();
    let mut fx = fx.offline_then_restart(&path);
    fx.server.writes.lock().unwrap().lose_reply_to = Some("COPY");
    assert!(fx.replay_as_window().interrupted.is_some());
    assert_eq!(fx.mutations(), ["UID COPY 1 \"Labels/Review\""]);
    assert_eq!(fx.on_server("Labels/Review"), [(1, "Alpha".into())]);

    {
        let mut server = fx.server.state.lock().unwrap();
        let label = server.mailboxes.last_mut().unwrap();
        label.uidvalidity += 1;
        label.messages[0].raw = message("replacement@x", "Replacement");
    }
    drop(fx.store);
    fx.store = Store::open(&path).unwrap();
    fx.make_due();
    let fx = fx.check_notice_after_restart(&path, DropReason::NotFound);
    assert_eq!(fx.on_server("Labels/Review"), [(1, "Replacement".into())]);
    assert_eq!(
        fx.on_server("INBOX"),
        [(1, "Alpha".into()), (2, "Bravo".into())]
    );
}

#[test]
fn imap_keyword_edits_drop_after_offline_uid_reuse() {
    for add in [true, false] {
        let (_dir, path) = write_back_db("keyword-reset");
        let mut state = state();
        let edit = if add {
            crate::LabelChange::Add("Review".into())
        } else {
            state.mailboxes[0].messages[0].flags.push("Review".into());
            crate::LabelChange::Remove("Review".into())
        };
        let fx = Fixture::with(Store::open(&path).unwrap(), state);
        let alpha = fx.thread("INBOX", "Alpha");
        fx.store.label_thread(&fx.account.id, &alpha, edit).unwrap();

        let fx = fx.offline_then_restart(&path);
        {
            let mut state = fx.server.state.lock().unwrap();
            let inbox = &mut state.mailboxes[0];
            inbox.uidvalidity += 1;
            inbox.messages[0].raw = message("replacement@x", "Replacement");
        }
        let fx = fx.check_notice_after_restart(&path, DropReason::FolderReset);
        assert_eq!(fx.on_server("INBOX")[0], (1, "Replacement".into()));
        assert_eq!(fx.flags("INBOX", 1).contains(&"Review".into()), !add);
    }
}

#[test]
fn draft_upload_and_send_cannot_overlap() {
    let (dir, path) = write_back_db("send-and-draft-upload");
    let fx = draft_fixture(Store::open(&path).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    let id = crate::MessageId::new("send-and-draft-upload@x");
    queue_draft_body(&hub, "Waiting for upload");
    hub.with_session("draft-test", |session| session.begin_send(&id))
        .unwrap()
        .unwrap();

    fx.clear_commands();
    assert_eq!(fx.replay().waiting, 1);
    assert_eq!(draft_appends(&fx), 0);
    hub.with_session("draft-test", |session| {
        session.end_send(Some(crate::compose::SendLock::MaybeSent));
    })
    .unwrap();
    // The live lock is gone. The durable claim still prevents uploading.
    assert_eq!(fx.replay().waiting, 1);
    assert_eq!(draft_appends(&fx), 0);
    hub.with_session("draft-test", |session| session.release_maybe_sent())
        .unwrap()
        .unwrap();

    let report = crate::imap::write_back::replay_with(
        &fx.backend.config,
        &fx.account.id,
        &fx.store,
        true,
        true,
        &|| {
            hub.with_session("draft-test", |session| {
                let busy = session.begin_send(&id).unwrap_err();
                assert_eq!(busy, "Draft is busy. Try again.");
            })
            .unwrap();
        },
    )
    .unwrap();
    assert_eq!(report.sent, 1, "{report:?}");
    assert_eq!(draft_appends(&fx), 1);
    hub.with_session("draft-test", |session| {
        session.begin_send(&id).unwrap();
        session.end_send(None);
    })
    .unwrap();
}

#[test]
fn discard_can_cancel_an_upload_before_dispatch() {
    let (dir, path) = write_back_db("discard-during-upload");
    let fx = draft_fixture(Store::open(&path).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    queue_draft_body(&hub, "Waiting for upload");

    crate::imap::write_back::replay_with(
        &fx.backend.config,
        &fx.account.id,
        &fx.store,
        true,
        true,
        &|| {
            hub.discard(&fx.store, &fx.account.id, &["draft-test".into()])
                .unwrap();
        },
    )
    .unwrap();
    assert_eq!(draft_appends(&fx), 0);
    assert!(
        fx.store
            .unsent_compose_drafts(&fx.account.id)
            .unwrap()
            .is_empty()
    );
    assert_eq!(fx.replay(), Default::default());
}

#[test]
fn discard_recovers_an_uncertain_upload_even_when_send_is_uncertain() {
    let (dir, path) = write_back_db("discard-after-uncertain-send");
    let fx = draft_fixture(Store::open(&path).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    queue_draft_body(&hub, "Waiting for upload");
    fx.server.writes.lock().unwrap().lose_reply_to = Some("APPEND");
    assert!(fx.replay().interrupted.is_some());
    assert_eq!(fx.on_server(SERVER_DRAFTS), [(1, "Weekly notes".into())]);

    hub.with_session("draft-test", |session| {
        session
            .begin_send(&crate::MessageId::new("uncertain-send@x"))
            .unwrap();
        session.end_send(Some(crate::compose::SendLock::MaybeSent));
    })
    .unwrap();
    hub.discard(&fx.store, &fx.account.id, &["draft-test".into()])
        .unwrap();
    fx.make_due();
    fx.clear_commands();

    let report = fx.replay();
    assert_eq!((report.sent, report.waiting), (2, 0), "{report:?}");
    assert_eq!(
        fx.mutations(),
        ["UID STORE 1 +FLAGS.SILENT (\\Deleted)", "UID EXPUNGE 1"]
    );
    assert!(fx.on_server(SERVER_DRAFTS).is_empty());
}

#[test]
fn a_confirmed_bridge_send_keeps_its_local_copy_if_sent_vanishes_during_drafts_cleanup() {
    for stale_draft in [false, true] {
        let (dir, path) = write_back_db("bridge-send-drafts-cleanup");
        let server = TestServer::spawn(state_with(vec![
            mailbox("INBOX", "", 7, &[]),
            mailbox(SERVER_DRAFTS, "\\Drafts", 64, &[]),
            mailbox("Filed mail", "\\Sent", 65, &[]),
        ]));
        let mut fx = Fixture::with_server_for_backend(
            Store::open(&path).unwrap(),
            server,
            BackendKind::Bridge,
        );
        let config = fx.account_config();
        assert!(!config.append_sent());
        let account = &fx.account.id;
        let hub = draft_hub(&dir.path().join("drafts"), &fx);
        queue_draft_body(&hub, "Original draft");
        assert_eq!(fx.replay_as_window().sent, 1);
        queue_draft_body(&hub, "Reviewed revision before Send");
        assert_eq!(fx.replay_as_window().sent, 1);
        assert_eq!(fx.on_server(SERVER_DRAFTS), [(2, "Weekly notes".into())]);

        let outgoing = hub
            .with_session("draft-test", |session| {
                assert!(
                    session
                        .prepare_send()
                        .unwrap_err()
                        .contains("on screen before send")
                );
                session.mark_seen();
                let outgoing = session.prepare_send().unwrap();
                session.begin_send(&outgoing.message_id).unwrap();
                outgoing
            })
            .unwrap();
        crate::smtp::tests::confirm_fixture_delivery(&fx.backend.config, account, &outgoing.mime)
            .unwrap();
        fx.store
            .record_sent_message(
                account,
                "draft-test",
                &outgoing.message_id,
                &[],
                &outgoing.mime,
                config.append_sent(),
            )
            .unwrap();
        drop(hub);

        // Bridge owns Sent filing. An ordinary edit before Send does not
        // make Fell upload a second copy or delete anything in Sent.
        fx.deliver("Filed mail", 1, outgoing.mime.clone());
        fx.sync();
        assert!(fx.copy_recorded("Filed mail", 1));
        fx.server
            .writes
            .lock()
            .unwrap()
            .acknowledge_expunge_without_removing = stale_draft;
        fx.clear_commands();
        let report = fx.replay_as_window();
        assert_eq!(report.sent, usize::from(!stale_draft), "{report:?}");
        assert_eq!(report.waiting, usize::from(stale_draft), "{report:?}");
        assert_eq!(
            fx.mutations(),
            ["UID STORE 2 +FLAGS.SILENT (\\Deleted)", "UID EXPUNGE 2"]
        );
        if !stale_draft {
            assert!(fx.on_server(SERVER_DRAFTS).is_empty());
            assert_eq!(fx.on_server("Filed mail"), [(1, "Weekly notes".into())]);
            fx.edit_from_another_client(|client| {
                client.select("Filed mail").unwrap();
                client.mark_deleted(1).unwrap();
                client.expunge_uid(1).unwrap();
            });
            fx.sync();
            assert!(fx.subjects("Filed mail").is_empty());
            assert_eq!(
                fx.store
                    .write_back_status(account, config.append_sent())
                    .unwrap(),
                Default::default()
            );
            continue;
        }

        assert_eq!(fx.on_server(SERVER_DRAFTS), [(2, "Weekly notes".into())]);
        fx.server
            .writes
            .lock()
            .unwrap()
            .acknowledge_expunge_without_removing = false;
        fx.edit_from_another_client(|client| {
            client.select("Filed mail").unwrap();
            client.mark_deleted(1).unwrap();
            client.expunge_uid(1).unwrap();
        });
        fx.sync();
        assert!(fx.on_server("Filed mail").is_empty());
        assert!(fx.mutations().is_empty());
        assert_eq!(fx.subjects("Filed mail"), ["Weekly notes"]);
        drop(fx.store);
        fx.store = Store::open(&path).unwrap();
        let status = fx
            .store
            .write_back_status(account, config.append_sent())
            .unwrap();
        assert_eq!(status.notices.len(), 1);
        assert_eq!(status.notices[0].1.reason, DropReason::UnconfirmedAppend);
        assert_eq!(status.notices[0].1.kind, OutboxKind::AppendSent);
        assert_eq!(
            fx.store
                .claim_compose_send(account, "draft-test", Some(outgoing.message_id.as_str()))
                .unwrap(),
            Some(crate::compose::SendLock::Sent)
        );

        fx.make_due();
        assert_eq!(fx.replay_as_window().sent, 1);
        assert_eq!(fx.replay_as_window(), Default::default());
        assert!(fx.on_server(SERVER_DRAFTS).is_empty());
        fx.sync();
        assert_eq!(fx.subjects("Filed mail"), ["Weekly notes"]);
        assert_eq!(
            fx.mutations(),
            ["UID STORE 2 +FLAGS.SILENT (\\Deleted)", "UID EXPUNGE 2"]
        );
    }
}

#[test]
fn sent_append_with_a_lost_reply_is_not_recreated_after_another_client_expunge() {
    let (_dir, path) = write_back_db("sent-client-expunge");
    let fx = Fixture::with(
        Store::open(&path).unwrap(),
        state_with(vec![
            mailbox("INBOX", "", 7, &[(1, "Alpha")]),
            mailbox("Filed mail", "\\Sent", 65, &[]),
        ]),
    );
    record_reply(&fx, true);
    let mut fx = fx.offline_then_restart(&path);
    fx.server.writes.lock().unwrap().lose_reply_to = Some("APPEND");
    assert!(fx.replay_as_window().interrupted.is_some());
    assert_eq!(fx.on_server("Filed mail"), [(1, "Re: Alpha".into())]);
    assert_eq!(fx.mutations(), ["APPEND Filed mail"]);

    drop(fx.store);
    fx.store = Store::open(&path).unwrap();
    let other = message("other-client@x", "Other client's mail");
    fx.edit_from_another_client(|client| {
        assert_eq!(client.select("Filed mail").unwrap(), 65);
        assert_eq!(
            client.append(r#""Filed mail""#, &other, false).unwrap(),
            Some((65, 2))
        );
        client.mark_deleted(1).unwrap();
        client.expunge_uid(1).unwrap();
    });
    for _ in 0..super::super::write_back::MAX_APPEND_CHECKS {
        fx.make_due();
        let report = fx.replay_as_window();
        assert_eq!(report.sent, 0);
        assert!(fx.mutations().is_empty());
        if let Some(outcome) = report.dropped.first() {
            assert_eq!(outcome.reason, DropReason::UnconfirmedAppend);
            assert_eq!(
                fx.on_server("Filed mail"),
                [(2, "Other client's mail".into())]
            );
            let account = &fx.account.id;
            let status = fx.store.write_back_status(account, true).unwrap();
            assert_eq!(status.retrying, 0);
            assert_eq!(status.notices.len(), 1);
            assert_eq!(&status.notices[0].1, outcome);
            drop(fx.store);
            fx.store = Store::open(&path).unwrap();
            assert_eq!(fx.store.write_back_status(account, true).unwrap(), status);
            fx.store
                .acknowledge_write_back(account, &[status.notices[0].0])
                .unwrap();
            assert_eq!(
                fx.store.write_back_status(account, true).unwrap(),
                Default::default()
            );
            return;
        }
    }
    panic!("uncertain Sent copy did not settle with a visible outcome");
}

#[test]
fn a_draft_replaced_by_another_client_offline_keeps_both_edits() {
    let (dir, path) = write_back_db("draft-client-edit");
    let fx = draft_fixture(Store::open(&path).unwrap());
    {
        let hub = draft_hub(&dir.path().join("drafts"), &fx);
        queue_draft_body(&hub, "Starting revision");
        assert_eq!(fx.replay_as_window().sent, 1);
        queue_draft_body(&hub, "Fell revision");
    }
    let mut fx = fx.offline_then_restart(&path);
    let original = {
        let server = fx.server.state.lock().unwrap();
        String::from_utf8(server.mailboxes[1].messages[0].raw.clone()).unwrap()
    };
    let other = original.replace("Starting revision", "Other client revision");
    assert_ne!(original, other);
    fx.edit_from_another_client(|client| {
        assert_eq!(client.select(SERVER_DRAFTS).unwrap(), 64);
        assert_eq!(
            client
                .append(&format!("{SERVER_DRAFTS:?}"), other.as_bytes(), true)
                .unwrap(),
            Some((64, 2))
        );
        client.mark_deleted(1).unwrap();
        client.expunge_uid(1).unwrap();
    });

    fx.server.writes.lock().unwrap().lose_reply_to = Some("APPEND");
    assert!(fx.replay_as_window().interrupted.is_some());
    assert_eq!(fx.mutations(), ["APPEND Work in progress"]);
    fx.sync();
    drop(fx.store);
    fx.store = Store::open(&path).unwrap();
    let account = &fx.account.id;
    assert!(
        fx.store
            .write_back_status(account, true)
            .unwrap()
            .notices
            .is_empty()
    );
    assert!(!fx.store.unsent_compose_drafts(account).unwrap()[0].conflicted_copy);

    fx.make_due();
    assert_eq!(fx.replay_as_window().sent, 1);
    assert_eq!(fx.replay_as_window().sent, 0);
    fx.sync();
    assert_eq!(fx.mutations(), ["APPEND Work in progress"]);
    let thread = fx.thread(SERVER_DRAFTS, "Weekly notes");
    let mut previews = fx
        .store
        .synced_draft_previews(account, SERVER_DRAFTS, std::slice::from_ref(&thread))
        .unwrap();
    let preview = previews.remove(&thread).unwrap();
    assert!(
        preview.body.contains("Other client revision"),
        "{}",
        preview.body
    );
    assert_eq!(
        preview.source,
        Some(crate::RemoteId("imap:64:2:Work in progress".into()))
    );
    assert!(!fx.copy_recorded(SERVER_DRAFTS, 3));
    let drafts = fx.store.unsent_compose_drafts(account).unwrap();
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].body.trim(), "Fell revision");
    assert!(drafts[0].conflicted_copy);
    assert!(!drafts[0].not_on_server);
    let status = fx.store.write_back_status(account, true).unwrap();
    assert_eq!(status.retrying, 0);
    assert_eq!(status.notices.len(), 1);
    assert_eq!(status.notices[0].1.reason, DropReason::DraftConflict);
    assert_eq!(status.notices[0].1.kind, OutboxKind::AppendDraft);
    assert_eq!(
        fx.on_server(SERVER_DRAFTS),
        [(2, "Weekly notes".into()), (3, "Weekly notes".into())]
    );
    {
        let server = fx.server.state.lock().unwrap();
        assert!(
            String::from_utf8_lossy(&server.mailboxes[1].messages[1].raw).contains("Fell revision")
        );
    }

    drop(fx.store);
    fx.store = Store::open(&path).unwrap();
    assert_eq!(fx.store.unsent_compose_drafts(account).unwrap(), drafts);
    assert_eq!(fx.store.write_back_status(account, true).unwrap(), status);
    fx.store
        .acknowledge_write_back(account, &[status.notices[0].0])
        .unwrap();

    let folder = dir.path().join("drafts/draft-test");
    fx.store
        .restore_compose_folder("draft-test", &folder)
        .unwrap()
        .unwrap();
    let mut session =
        crate::compose::DraftSession::open_with_store(&folder, account.clone(), &fx.store).unwrap();
    session.bind_store(&path);
    let hub = crate::compose::DraftHub::new();
    hub.on_server_draft_queued(account.clone(), || {});
    hub.insert(session);
    queue_draft_body(&hub, "Another Fell revision");
    fx.clear_commands();
    assert_eq!(fx.replay_as_window().sent, 1);
    assert_eq!(
        fx.mutations(),
        [
            "APPEND Work in progress",
            "UID STORE 3 +FLAGS.SILENT (\\Deleted)",
            "UID EXPUNGE 3",
        ]
    );
    drop(hub);
    drop(fx.store);
    fx.store = Store::open(&path).unwrap();
    assert!(fx.store.unsent_compose_drafts(account).unwrap()[0].conflicted_copy);
    assert_eq!(
        fx.store.write_back_status(account, true).unwrap(),
        Default::default()
    );
    let server = fx.server.state.lock().unwrap();
    let drafts = &server.mailboxes[1].messages;
    assert_eq!(drafts.len(), 2);
    assert_eq!((drafts[0].uid, drafts[1].uid), (2, 4));
    assert_eq!(drafts[0].raw, other.as_bytes());
    assert!(!drafts[0].flags.iter().any(|flag| flag == "\\Deleted"));
    assert!(String::from_utf8_lossy(&drafts[1].raw).contains("Another Fell revision"));
}

#[test]
fn a_deleted_draft_uid_can_have_a_surviving_conflicting_revision() {
    let (dir, path) = write_back_db("draft-conflict-old-uid-marked-deleted");
    let fx = draft_fixture(Store::open(&path).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    queue_draft_body(&hub, "Starting revision");
    assert_eq!(fx.replay_as_window().sent, 1);
    queue_draft_body(&hub, "Fell revision");
    let original = fx.server.state.lock().unwrap().mailboxes[1].messages[0]
        .raw
        .clone();
    let other = String::from_utf8(original)
        .unwrap()
        .replace("Starting revision", "Other client revision");
    fx.edit_from_another_client(|client| {
        assert_eq!(client.select(SERVER_DRAFTS).unwrap(), 64);
        assert_eq!(
            client
                .append(&format!("{SERVER_DRAFTS:?}"), other.as_bytes(), true)
                .unwrap(),
            Some((64, 2))
        );
        client.mark_deleted(1).unwrap();
    });

    assert_eq!(fx.replay_as_window().sent, 1);
    assert_eq!(
        fx.mutations(),
        [
            "APPEND Work in progress",
            "UID STORE 1 +FLAGS.SILENT (\\Deleted)",
            "UID EXPUNGE 1",
        ]
    );
    assert_eq!(
        fx.on_server(SERVER_DRAFTS),
        [(2, "Weekly notes".into()), (3, "Weekly notes".into())]
    );
    assert!(fx.store.unsent_compose_drafts(&fx.account.id).unwrap()[0].conflicted_copy);
    let status = fx.store.write_back_status(&fx.account.id, true).unwrap();
    assert_eq!(status.notices.len(), 1);
    assert_eq!(status.notices[0].1.reason, DropReason::DraftConflict);
}

#[test]
fn a_missing_server_draft_needs_a_live_related_copy_to_be_a_conflict() {
    for (deliver, same_origin, deleted, refuse_search) in [
        (false, false, false, false),
        (true, false, false, false),
        (true, true, true, false),
        (true, true, false, true),
    ] {
        let (dir, path) = write_back_db("draft-without-conflict");
        let fx = draft_fixture(Store::open(&path).unwrap());
        let hub = draft_hub(&dir.path().join("drafts"), &fx);
        queue_draft_body(&hub, "Starting revision");
        assert_eq!(fx.replay_as_window().sent, 1);
        queue_draft_body(&hub, "Fell revision");
        let other = if same_origin {
            fx.server.state.lock().unwrap().mailboxes[1].messages[0]
                .raw
                .clone()
        } else {
            message("unrelated@x", "Weekly notes")
        };
        fx.edit_from_another_client(|client| {
            assert_eq!(client.select(SERVER_DRAFTS).unwrap(), 64);
            if deliver {
                assert_eq!(
                    client
                        .append(&format!("{SERVER_DRAFTS:?}"), &other, true)
                        .unwrap(),
                    Some((64, 2))
                );
            }
            client.mark_deleted(1).unwrap();
            client.expunge_uid(1).unwrap();
            if deleted {
                client.mark_deleted(2).unwrap();
            }
        });
        fx.server.writes.lock().unwrap().refuse_search = refuse_search;
        assert_eq!(fx.replay_as_window().sent, 1);
        fx.sync();
        assert_eq!(fx.mutations(), ["APPEND Work in progress"]);
        assert!(!fx.store.unsent_compose_drafts(&fx.account.id).unwrap()[0].conflicted_copy);
        assert_eq!(
            fx.store.write_back_status(&fx.account.id, true).unwrap(),
            Default::default()
        );
    }
}

#[test]
fn a_draft_mailbox_reset_does_not_establish_a_conflict() {
    let (dir, path) = write_back_db("draft-mailbox-reset");
    let fx = draft_fixture(Store::open(&path).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    queue_draft_body(&hub, "Starting revision");
    assert_eq!(fx.replay_as_window().sent, 1);
    queue_draft_body(&hub, "Fell revision");
    let original = {
        let mut server = fx.server.state.lock().unwrap();
        let drafts = &mut server.mailboxes[1];
        drafts.uidvalidity += 1;
        drafts.messages.pop().unwrap().raw
    };
    fx.deliver(SERVER_DRAFTS, 1, message("unrelated@x", "Reused UID"));
    fx.deliver(SERVER_DRAFTS, 9, original);
    fx.clear_commands();

    let report = fx.replay_as_window();
    assert_eq!(report.dropped[0].reason, DropReason::DraftCleanup);
    assert_eq!(fx.mutations(), ["APPEND Work in progress"]);
    assert_eq!(
        fx.on_server(SERVER_DRAFTS),
        [
            (1, "Reused UID".into()),
            (9, "Weekly notes".into()),
            (10, "Weekly notes".into())
        ]
    );
    assert!(!fx.store.unsent_compose_drafts(&fx.account.id).unwrap()[0].conflicted_copy);
}

#[test]
fn loopback_sessions_keep_their_own_selected_mailbox() {
    let server = TestServer::spawn_parallel(
        state_with(vec![
            mailbox("INBOX", "", 7, &[(1, "Alpha")]),
            mailbox("Work", "", 40, &[(1, "Bravo")]),
        ]),
        Default::default(),
    );
    server.use_patient_reads();
    let config = config(server.addr.port());
    let mut first = WriteSession::open(&config).unwrap();
    let mut second = WriteSession::open(&config).unwrap();

    assert_eq!(first.select("INBOX").unwrap(), 7);
    assert_eq!(second.select("Work").unwrap(), 40);
    first
        .uid_store_flag(1, OutboxKind::Flagged, true, None)
        .unwrap();
    assert_eq!(first.keyword(1, "\\Flagged").unwrap(), Some(true));
    assert_eq!(second.keyword(1, "\\Flagged").unwrap(), Some(false));
}
