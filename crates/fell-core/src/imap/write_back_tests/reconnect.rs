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
        let report = fx.replay_as_window();
        assert_eq!(report.sent, 0, "{filing:?}");
        assert_eq!(report.dropped.len(), 1, "{filing:?}");
        assert_eq!(
            report.dropped[0].reason,
            DropReason::FolderReset,
            "{filing:?}"
        );
        assert!(fx.mutations().is_empty(), "{filing:?}");
        assert_eq!(fx.on_server(from)[0], (1, "Replacement".into()));
    }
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
    let report = fx.replay_as_window();
    assert_eq!(report.sent, 0);
    assert_eq!(report.dropped.len(), 1);
    assert_eq!(report.dropped[0].reason, DropReason::FolderReset);
    assert!(fx.mutations().is_empty());
    assert_eq!(fx.on_server("Labels/Review"), [(1, "Alpha".into())]);
    assert_eq!(
        fx.on_server("INBOX"),
        [(1, "Alpha".into()), (2, "Bravo".into())]
    );
}

#[test]
fn imap_keyword_removal_drops_after_offline_uid_reuse() {
    let (_dir, path) = write_back_db("keyword-reset");
    let mut state = state();
    state.mailboxes[0].messages[0].flags.push("Review".into());
    let fx = Fixture::with(Store::open(&path).unwrap(), state);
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
        let inbox = &mut state.mailboxes[0];
        inbox.uidvalidity += 1;
        inbox.messages[0].raw = message("replacement@x", "Replacement");
    }
    let report = fx.replay_as_window();
    assert_eq!(report.sent, 0);
    assert_eq!(report.dropped.len(), 1);
    assert_eq!(report.dropped[0].reason, DropReason::FolderReset);
    assert!(fx.mutations().is_empty());
    assert_eq!(fx.on_server("INBOX")[0], (1, "Replacement".into()));
    assert!(fx.flags("INBOX", 1).contains(&"Review".into()));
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
        if let Some(drop) = report.dropped.first() {
            assert_eq!(drop.reason, DropReason::UnconfirmedAppend);
            assert_eq!(
                fx.on_server("Filed mail"),
                [(2, "Other client's mail".into())]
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
    let fx = fx.offline_then_restart(&path);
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

    assert_eq!(fx.replay_as_window().sent, 1);
    let commands = fx.mutations();
    assert_eq!(fx.replay_as_window().sent, 0);
    assert_eq!(fx.mutations(), commands);
    assert_eq!(
        commands
            .iter()
            .filter(|cmd| cmd.starts_with("APPEND "))
            .count(),
        1
    );
    assert_eq!(
        fx.on_server(SERVER_DRAFTS),
        [(2, "Weekly notes".into()), (3, "Weekly notes".into())]
    );
    let server = fx.server.state.lock().unwrap();
    let drafts = &server.mailboxes[1].messages;
    assert_eq!(drafts[0].raw, other.as_bytes());
    assert!(!drafts[0].flags.iter().any(|flag| flag == "\\Deleted"));
    assert!(String::from_utf8_lossy(&drafts[1].raw).contains("Fell revision"));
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
