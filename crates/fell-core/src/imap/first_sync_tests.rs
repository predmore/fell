//! A first sync reads each mailbox newest first, headers before bodies, and
//! resumes below what it already read.

use std::time::{Duration, Instant};

use crate::Error;
use crate::account::BackendKind;
use crate::backend::{ImapBackend, MailBackend, MailboxDelta, SyncCursor, SyncProgress};
use crate::store::Store;
use crate::sync::{fetch_message_bodies, sync_once, sync_with_progress};

use super::sync_tests::{
    account, body_fetches, commands, config, empty_mailbox, sample_state, stored, unused_smtp,
};
use super::test_server::{BodyForm, FixtureMailbox, FixtureMessage, TestServer, TestState};
use super::{MailboxCheckpoint, Windows, decode_cursor, set_windows};

/// `count` messages, UIDs from 1, each a minute newer than the last, so the
/// highest UID is the newest. Subjects are `{prefix} {uid}`.
fn numbered(prefix: &str, count: u32) -> Vec<FixtureMessage> {
    (1..=count)
        .map(|uid| {
            let minutes = uid;
            let day = 1 + minutes / 1440;
            let hour = (minutes % 1440) / 60;
            let minute = minutes % 60;
            let raw = format!(
                "From: Ann <ann@x>\r\nSubject: {prefix} {uid}\r\nMessage-ID: <{prefix}{uid}@x>\r\n\
                 Date: {day} Jan 2026 {hour:02}:{minute:02}:00 +0000\r\n\
                 MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n\
                 body of {prefix} {uid}\r\n"
            );
            FixtureMessage {
                uid,
                flags: Vec::new(),
                modseq: 1,
                body_form: BodyForm::Literal,
                raw: raw.into_bytes(),
            }
        })
        .collect()
}

fn folder(name: &str, flags: &str, uidvalidity: u32, prefix: &str, count: u32) -> FixtureMailbox {
    FixtureMailbox {
        list_flags: flags.into(),
        uidnext: Some(count + 1),
        messages: numbered(prefix, count),
        ..empty_mailbox(name, uidvalidity)
    }
}

fn state_with(mailboxes: Vec<FixtureMailbox>) -> TestState {
    let mut state = sample_state();
    state.mailboxes = mailboxes;
    state
}

const SMALL: Windows = Windows {
    first: 10,
    window: 50,
    inbox_head: 60,
    sent_head: 20,
    other_head: 20,
};

/// What one delta carried, in the order sync persisted them.
#[derive(Debug)]
struct Seen {
    /// Subject, and whether the row had only its headers.
    rows: Vec<(String, bool)>,
    progress: Option<SyncProgress>,
}

fn headers_only(message: &crate::Message) -> bool {
    message.parts.is_none() && message.body_text.is_none() && message.snippet.is_empty()
}

/// Run one pass, applying each delta to `store`, and return what each
/// delta carried. `stop` ends the pass with an error after a delta it
/// accepts is applied, as a crash after a commit would.
fn run_pass(
    backend: &ImapBackend,
    store: &Store,
    stop: &mut dyn FnMut(&MailboxDelta) -> bool,
) -> (Vec<Seen>, Result<(), Error>) {
    let acct = account("a1", BackendKind::Imap);
    store.upsert_account(&acct).unwrap();
    let cursor = store.sync_cursor(&acct.id).unwrap();
    let known = |mailbox: &str, uidvalidity: u32, range: (u32, u32)| {
        store.stored_uids(&acct.id, mailbox, uidvalidity, range)
    };
    let mut seen = Vec::new();
    let result = backend.sync_changes(cursor.as_ref(), &known, &mut |delta| {
        store.apply_delta(&acct.id, &delta)?;
        seen.push(Seen {
            rows: delta
                .messages
                .iter()
                .map(|message| (message.headers.subject.clone(), headers_only(message)))
                .collect(),
            progress: delta.progress.clone(),
        });
        if stop(&delta) {
            return Err(Error::Backend("stopped by the test".into()));
        }
        Ok(())
    });
    (seen, result)
}

fn backend_for(server: &TestServer) -> ImapBackend {
    ImapBackend {
        account_id: account("a1", BackendKind::Imap).id,
        config: config(server.addr.port()),
        smtp: unused_smtp(),
    }
}

fn uid_of(subject: &str) -> u32 {
    subject.rsplit(' ').next().unwrap().parse().unwrap()
}

#[test]
fn a_first_sync_shows_the_newest_inbox_rows_before_any_body() {
    let _sizes = set_windows(SMALL);
    let server = TestServer::spawn(state_with(vec![
        folder("INBOX", "", 3, "In", 200),
        folder("Sent", "\\Sent", 4, "Out", 100),
        folder("Archive", "\\Archive", 5, "Old", 100),
    ]));
    let backend = backend_for(&server);
    let store = Store::open_in_memory().unwrap();
    let (seen, result) = run_pass(&backend, &store, &mut |_| false);
    result.unwrap();

    // The first rows are the newest window of the Inbox, headers only.
    let first = seen
        .iter()
        .find(|delta| !delta.rows.is_empty())
        .expect("rows were stored");
    let mut subjects: Vec<u32> = first
        .rows
        .iter()
        .map(|(subject, _)| uid_of(subject))
        .collect();
    subjects.sort_unstable();
    assert_eq!(subjects, (191..=200).collect::<Vec<_>>());
    assert!(
        first
            .rows
            .iter()
            .all(|(subject, bare)| subject.starts_with("In ") && *bare)
    );
    assert_eq!(
        first.progress,
        Some(SyncProgress {
            folder: "Inbox".into(),
            done: 0,
            total: 200,
        })
    );

    // The newest window's bodies came before any row of the next window,
    // and bodies came newest first throughout.
    let bodies: Vec<(String, u32)> = seen
        .iter()
        .flat_map(|delta| delta.rows.iter())
        .filter(|(_, bare)| !bare)
        .map(|(subject, _)| {
            let (prefix, _) = subject.split_once(' ').unwrap();
            (prefix.to_string(), uid_of(subject))
        })
        .collect();
    let inbox: Vec<u32> = bodies
        .iter()
        .filter(|(prefix, _)| prefix == "In")
        .map(|(_, uid)| *uid)
        .collect();
    assert_eq!(inbox.len(), 200);
    assert!(inbox[..10].iter().all(|uid| *uid > 190), "{inbox:?}");
    // Windows of 10, then 50: 191..=200, 141..=190, 91..=140, 41..=90, 1..=40.
    let window = |uid: u32| match uid {
        191.. => 0,
        141.. => 1,
        91.. => 2,
        41.. => 3,
        _ => 4,
    };
    let windows: Vec<u32> = inbox.iter().map(|uid| window(*uid)).collect();
    assert!(
        windows.windows(2).all(|pair| pair[0] <= pair[1]),
        "{inbox:?}"
    );

    // Inbox head, then the newest Sent, then the rest of the Inbox, then
    // the newest of other folders, then older history.
    let examined: Vec<String> = commands(&server)
        .iter()
        .filter_map(|line| {
            line.split_once(" EXAMINE \"")
                .map(|(_, rest)| rest.to_string())
        })
        .map(|rest| rest.split('"').next().unwrap().to_string())
        .collect();
    assert_eq!(
        examined,
        vec!["INBOX", "Sent", "INBOX", "Archive", "Sent", "Archive"]
    );
    let order: Vec<String> =
        bodies
            .iter()
            .map(|(prefix, _)| prefix.clone())
            .fold(Vec::new(), |mut runs, prefix| {
                if runs.last() != Some(&prefix) {
                    runs.push(prefix);
                }
                runs
            });
    assert_eq!(order, vec!["In", "Out", "In", "Old", "Out", "Old"]);

    // Progress counts up to the whole folder.
    let inbox_progress: Vec<u32> = seen
        .iter()
        .filter_map(|delta| delta.progress.as_ref())
        .filter(|progress| progress.folder == "Inbox")
        .map(|progress| progress.done)
        .collect();
    assert!(inbox_progress.windows(2).all(|pair| pair[0] <= pair[1]));
    assert_eq!(inbox_progress.last(), Some(&200));
    assert!(
        seen.iter()
            .filter_map(|delta| delta.progress.as_ref())
            .any(|progress| progress.folder == "Sent" && progress.total == 100)
    );

    // Every message ended with its body, once.
    let acct = account("a1", BackendKind::Imap);
    assert_eq!(store.list_threads(&acct.id).unwrap().len(), 400);
    for id in ["In1@x", "In200@x", "Out1@x", "Old100@x"] {
        let message = stored(&store, &acct, id).unwrap();
        assert!(!message.snippet.is_empty(), "{id}");
    }
    let cursor = store.sync_cursor(&acct.id).unwrap();
    for (name, checkpoint) in decode_cursor(cursor.as_ref()) {
        assert_eq!(checkpoint.floor, None, "{name} is read to the oldest");
    }
}

#[test]
fn a_restart_resumes_below_the_windows_already_read() {
    let _sizes = set_windows(Windows {
        inbox_head: 1_000,
        ..SMALL
    });
    let server = TestServer::spawn(state_with(vec![folder("INBOX", "", 3, "In", 120)]));
    let backend = backend_for(&server);
    let store = Store::open_in_memory().unwrap();
    // Windows: 111..=120, 61..=110, 11..=60, 1..=10. Stop once the second
    // is stored, as a crash after that commit would.
    let (_, result) = run_pass(&backend, &store, &mut |delta| {
        let checkpoints = decode_cursor(delta.cursor.as_ref());
        checkpoints
            .iter()
            .any(|(_, checkpoint)| checkpoint.floor == Some(61))
    });
    assert!(result.is_err());
    server.state.lock().expect("state").commands.clear();

    let acct = account("a1", BackendKind::Imap);
    let report = sync_once(&acct, &backend, &store).unwrap();
    assert!(report.changed);
    assert_eq!(report.new_messages, None);
    let logged = commands(&server);
    let headers: Vec<&String> = logged
        .iter()
        .filter(|line| line.contains("BODY.PEEK[HEADER]"))
        .collect();
    assert!(!headers.is_empty());
    for line in &headers {
        let range = line
            .split("UID FETCH ")
            .nth(1)
            .unwrap()
            .split(' ')
            .next()
            .unwrap();
        let high: u32 = range.split(':').next_back().unwrap().parse().unwrap();
        assert!(
            high <= 60,
            "a window already read is not read again: {line}"
        );
    }
    for line in body_fetches(&server) {
        let set = line
            .split("UID FETCH ")
            .nth(1)
            .unwrap()
            .split(' ')
            .next()
            .unwrap();
        for part in set.split(',') {
            let high: u32 = part.split(':').next_back().unwrap().parse().unwrap();
            assert!(
                high <= 60,
                "a body already stored is not fetched again: {line}"
            );
        }
    }
    assert_eq!(store.list_threads(&acct.id).unwrap().len(), 120);
    assert!(!stored(&store, &acct, "In1@x").unwrap().snippet.is_empty());
}

#[test]
fn a_large_sparse_inbox_resumes_after_two_partial_window_fetches() {
    let _sizes = set_windows(Windows {
        first: 10,
        window: 40,
        inbox_head: 2_000,
        ..SMALL
    });
    const COUNT: u32 = 1_024;
    const UID_STEP: u32 = 100;
    let mut inbox = folder("INBOX", "", 3, "In", COUNT);
    for message in &mut inbox.messages {
        message.uid *= UID_STEP;
    }
    inbox.uidnext = Some(COUNT * UID_STEP + 1);
    let server = TestServer::spawn(state_with(vec![inbox]));
    let backend = backend_for(&server);
    let acct = account("a1", BackendKind::Imap);
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("mail.db");
    let uids = || (1..=COUNT).map(|uid| uid * UID_STEP);
    let known = |store: &Store| {
        store
            .stored_uids(&acct.id, "INBOX", 3, (1, COUNT * UID_STEP))
            .unwrap()
    };

    let mut already_stored = Vec::new();
    for committed in [10, 50] {
        // Flush both complete literals before the fixture drops the socket.
        let _batch = super::limit_fetch_batch(2);
        let store = Store::open(&path).unwrap();
        let floor = (COUNT - committed + 1) * UID_STEP;
        let mut dropped = false;
        let (_, result) = run_pass(&backend, &store, &mut |delta| {
            if !dropped
                && inbox_checkpoint(delta.cursor.as_ref()).and_then(|saved| saved.floor)
                    == Some(floor)
            {
                server.state.lock().unwrap().close_after_body_fetches = Some(2);
                dropped = true;
            }
            false
        });
        assert!(dropped);
        assert!(result.is_err());
        let cursor = store.sync_cursor(&acct.id).unwrap();
        assert_eq!(
            inbox_checkpoint(cursor.as_ref()).unwrap().floor,
            Some(floor)
        );
        // The test server returns the bottom two bodies of the next window
        // before disconnecting. It sent all of that window's headers first.
        let expected: Vec<_> = uids()
            .skip((COUNT - committed - 40) as usize)
            .take(2)
            .chain(uids().skip((COUNT - committed) as usize))
            .collect();
        assert_eq!(known(&store), expected);
        assert_eq!(
            store.list_threads(&acct.id).unwrap().len(),
            (committed + 40) as usize
        );
        assert_body_fetches_exclude(&server, &already_stored);
        already_stored = expected;
        let mut state = server.state.lock().unwrap();
        state.close_after_body_fetches = None;
        state.commands.clear();
    }

    let store = Store::open(&path).unwrap();
    let report = sync_once(&acct, &backend, &store).unwrap();
    assert_eq!(report.new_messages, None);
    assert_body_fetches_exclude(&server, &already_stored);
    assert_eq!(known(&store), uids().collect::<Vec<_>>());
    assert_eq!(store.list_threads(&acct.id).unwrap().len(), COUNT as usize);
    let cursor = store.sync_cursor(&acct.id).unwrap();
    assert_eq!(inbox_checkpoint(cursor.as_ref()).unwrap().floor, None);
}

fn inbox_checkpoint(cursor: Option<&SyncCursor>) -> Option<MailboxCheckpoint> {
    decode_cursor(cursor)
        .into_iter()
        .find_map(|(name, checkpoint)| (name == "INBOX").then_some(checkpoint))
}

fn assert_body_fetches_exclude(server: &TestServer, stored_uids: &[u32]) {
    for line in body_fetches(server) {
        let (_, fetch) = line.split_once("UID FETCH ").unwrap();
        let (set, _) = fetch.split_once(' ').unwrap();
        for span in set.split(',') {
            let (first, last) = span.split_once(':').unwrap_or((span, span));
            let range = first.parse::<u32>().unwrap()..=last.parse().unwrap();
            assert!(
                !stored_uids.iter().any(|uid| range.contains(uid)),
                "a body committed before the restart was requested again: {line}"
            );
        }
    }
}

#[test]
fn a_uidvalidity_change_after_restart_discards_the_saved_floor() {
    let _sizes = set_windows(Windows {
        inbox_head: 1_000,
        ..SMALL
    });
    let server = TestServer::spawn(state_with(vec![folder("INBOX", "", 3, "In", 120)]));
    let backend = backend_for(&server);
    let acct = account("a1", BackendKind::Imap);
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("mail.db");
    {
        let store = Store::open(&path).unwrap();
        let (_, result) = run_pass(&backend, &store, &mut |delta| {
            inbox_checkpoint(delta.cursor.as_ref()).and_then(|saved| saved.floor) == Some(61)
        });
        assert!(result.is_err());
        assert!(stored(&store, &acct, "In60@x").is_none());
        let survivor = stored(&store, &acct, "In119@x").unwrap();
        store
            .label_thread(
                &acct.id,
                &survivor.thread_id,
                crate::LabelChange::Add("keep".into()),
            )
            .unwrap();
    }
    {
        let mut state = server.state.lock().unwrap();
        let inbox = &mut state.mailboxes[0];
        inbox.uidvalidity = 7;
        // Two surviving IDs trade UIDs. The old highest UID disappears and
        // a different message is added at the end of the new generation.
        inbox.messages.swap(117, 118);
        inbox.messages[117].uid = 118;
        inbox.messages[118].uid = 119;
        let replacement = numbered("New", 1).pop().unwrap();
        inbox.messages[119] = FixtureMessage {
            uid: 121,
            ..replacement
        };
        inbox.uidnext = Some(122);
    }

    let store = Store::open(&path).unwrap();
    sync_once(&acct, &backend, &store).unwrap();
    let cursor = store.sync_cursor(&acct.id).unwrap();
    let checkpoint = inbox_checkpoint(cursor.as_ref()).unwrap();
    assert_eq!(checkpoint.uidvalidity, 7);
    assert_eq!(checkpoint.floor, None);
    assert!(
        store
            .stored_uids(&acct.id, "INBOX", 3, (1, 120))
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store.stored_uids(&acct.id, "INBOX", 7, (1, 121)).unwrap(),
        (1..=119).chain([121]).collect::<Vec<_>>()
    );
    assert_eq!(store.list_threads(&acct.id).unwrap().len(), 120);
    assert!(stored(&store, &acct, "In120@x").is_none());
    assert_eq!(
        stored(&store, &acct, "New1@x").unwrap().snippet,
        "body of New 1"
    );
    let survivor = stored(&store, &acct, "In119@x").unwrap();
    assert_eq!(survivor.labels, ["keep"]);
    assert_eq!(survivor.remote_id.0, "imap:7:118:INBOX");
}

#[test]
fn an_omitted_header_does_not_advance_the_floor_past_its_uid() {
    let _sizes = set_windows(SMALL);
    let mut inbox = folder("INBOX", "", 3, "In", 70);
    inbox.messages.retain(|message| message.uid != 44);
    inbox.messages[44].body_form = BodyForm::Omitted;
    assert_eq!(inbox.messages[44].uid, 46);
    let server = TestServer::spawn(state_with(vec![inbox]));
    let backend = backend_for(&server);
    let store = Store::open_in_memory().unwrap();
    let acct = account("a1", BackendKind::Imap);

    sync_once(&acct, &backend, &store).unwrap();
    let cursor = store.sync_cursor(&acct.id).unwrap();
    let checkpoints = decode_cursor(cursor.as_ref());
    assert_eq!(checkpoints[0].1.floor, Some(61));
    assert_eq!(store.list_threads(&acct.id).unwrap().len(), 10);
    server.state.lock().unwrap().mailboxes[0].messages[44].body_form = BodyForm::Literal;

    sync_once(&acct, &backend, &store).unwrap();
    assert_eq!(store.list_threads(&acct.id).unwrap().len(), 69);
    assert!(!stored(&store, &acct, "In46@x").unwrap().snippet.is_empty());
    let cursor = store.sync_cursor(&acct.id).unwrap();
    assert_eq!(decode_cursor(cursor.as_ref())[0].1.floor, None);
}

#[test]
fn progress_reaches_the_report_while_a_first_sync_runs() {
    let _sizes = set_windows(SMALL);
    let server = TestServer::spawn(state_with(vec![folder("INBOX", "", 3, "In", 80)]));
    let backend = backend_for(&server);
    let store = Store::open_in_memory().unwrap();
    let acct = account("a1", BackendKind::Imap);
    let mut reports = Vec::new();
    let report = sync_with_progress(&acct, &backend, &store, &mut |report| {
        reports.push(report.clone());
    })
    .unwrap();
    assert_eq!(report.new_messages, None);
    let first = reports
        .iter()
        .find_map(|report| report.progress.clone())
        .expect("progress was reported");
    assert_eq!(
        first,
        SyncProgress {
            folder: "Inbox".into(),
            done: 0,
            total: 80,
        }
    );
    // Header rows are visible immediately. Folder progress advances with bodies.
    assert!(reports[0].changed);
    assert!(reports.iter().all(|report| report.new_messages.is_none()));
    assert!(reports.iter().any(|report| {
        report
            .progress
            .as_ref()
            .is_some_and(|progress| progress.done == 10)
    }));
    assert_eq!(report.progress.unwrap().done, 80);
}

#[test]
fn a_folder_walk_keeps_confirmed_arrivals_before_and_after_it() {
    let _sizes = set_windows(SMALL);
    for inbox_arrival in [false, true] {
        let server = TestServer::spawn(state_with(vec![
            folder("INBOX", "", 3, "In", 1),
            folder("All Mail", "\\All", 4, "All", 1),
        ]));
        let backend = backend_for(&server);
        let store = Store::open_in_memory().unwrap();
        let acct = account("a1", BackendKind::Imap);
        sync_once(&acct, &backend, &store).unwrap();
        {
            let mut state = server.state.lock().unwrap();
            if inbox_arrival {
                state.mailboxes[0] = folder("INBOX", "", 3, "In", 2);
            }
            state.mailboxes[1] = folder("All Mail", "\\All", 4, "All", 2);
            state
                .mailboxes
                .push(folder("Archive", "\\Archive", 5, "Old", 2));
        }

        let mut reports = Vec::new();
        let result = sync_with_progress(&acct, &backend, &store, &mut |report| {
            reports.push(report.clone());
        })
        .unwrap();
        let from_walk = reports
            .iter()
            .skip_while(|report| report.progress.is_none())
            .collect::<Vec<_>>();
        assert_eq!(from_walk[0].new_messages, inbox_arrival.then_some(1));
        assert!(from_walk.iter().all(|report| report.progress.is_some()));
        let complete = SyncProgress {
            folder: "Archive".into(),
            done: 2,
            total: 2,
        };
        let count = 1 + usize::from(inbox_arrival);
        assert_eq!(from_walk.last().unwrap().new_messages, Some(count));
        assert_eq!(from_walk.last().unwrap().progress, Some(complete.clone()));
        assert_eq!(result.new_messages, Some(count));
        assert_eq!(result.progress, Some(complete));
        assert!(stored(&store, &acct, "Old2@x").is_some());
        assert!(stored(&store, &acct, "All2@x").is_some());
    }
}

#[test]
fn a_progressless_body_retry_for_a_staged_row_reports_zero_new() {
    let _sizes = set_windows(SMALL);
    let mut inbox = folder("INBOX", "", 3, "In", 2);
    inbox.messages[0].body_form = BodyForm::HeadersOnly;
    let server = TestServer::spawn(state_with(vec![inbox]));
    let backend = backend_for(&server);
    let store = Store::open_in_memory().unwrap();
    let acct = account("a1", BackendKind::Imap);
    let initial = sync_once(&acct, &backend, &store).unwrap();
    assert_eq!(initial.new_messages, None);
    assert!(initial.progress.is_some());
    assert!(headers_only(&stored(&store, &acct, "In1@x").unwrap()));

    server.state.lock().unwrap().mailboxes[0].messages[0].body_form = BodyForm::Literal;
    let mut reports = Vec::new();
    let retry = sync_with_progress(&acct, &backend, &store, &mut |report| {
        reports.push(report.clone());
    })
    .unwrap();
    assert!(!reports.is_empty());
    assert!(
        reports
            .iter()
            .all(|report| { report.progress.is_none() && report.new_messages == Some(0) })
    );
    assert_eq!(retry.progress, None);
    assert_eq!(retry.new_messages, Some(0));
    assert!(retry.changed);
    assert!(!headers_only(&stored(&store, &acct, "In1@x").unwrap()));
}

#[test]
fn on_demand_body_fetch_during_first_sync_does_not_report_new_mail() {
    let _sizes = set_windows(SMALL);
    let inbox = folder("INBOX", "", 3, "In", 2);
    let copied = numbered("In", 1).pop().unwrap();
    let server = TestServer::spawn(state_with(vec![inbox, empty_mailbox("All Mail", 4)]));
    let backend = backend_for(&server);
    let store = Store::open_in_memory().unwrap();
    let acct = account("a1", BackendKind::Imap);
    let (_, stopped) = run_pass(&backend, &store, &mut |delta| {
        delta.messages.iter().any(headers_only)
    });
    assert!(stopped.is_err());
    assert!(stored(&store, &acct, "In1@x").unwrap().body_text.is_none());

    let ids = [
        crate::MessageId::new("In1@x"),
        crate::MessageId::new("In2@x"),
    ];
    let fetched = fetch_message_bodies(&acct.id, &backend, &store, &ids).unwrap();
    assert!(
        fetched
            .iter()
            .all(|parts| parts.as_ref().is_some_and(|parts| parts.plain.is_some()))
    );
    let mut reports = Vec::new();
    let resumed = sync_with_progress(&acct, &backend, &store, &mut |report| {
        reports.push(report.clone());
    })
    .unwrap();
    assert_eq!(resumed.new_messages, None);
    assert!(reports.iter().all(|report| report.new_messages.is_none()));
    assert!(
        reports
            .iter()
            .filter_map(|report| report.progress.as_ref())
            .any(|progress| {
                progress.folder == "Inbox" && progress.done == 2 && progress.total == 2
            })
    );

    server.state.lock().unwrap().mailboxes[1]
        .messages
        .push(copied);
    let copy_pass = sync_once(&acct, &backend, &store).unwrap();
    assert_eq!(copy_pass.new_messages, Some(0));
    assert_eq!(
        stored(&store, &acct, "In1@x").unwrap().folders,
        vec!["INBOX", "All Mail"]
    );
    assert_eq!(store.list_threads(&acct.id).unwrap().len(), 2);
}

#[test]
fn a_second_pass_after_a_first_sync_fetches_no_body_again() {
    let _sizes = set_windows(SMALL);
    let mut state = state_with(vec![folder("INBOX", "", 3, "In", 70)]);
    state.condstore = true;
    let server = TestServer::spawn(state);
    let backend = backend_for(&server);
    let store = Store::open_in_memory().unwrap();
    let acct = account("a1", BackendKind::Imap);
    sync_once(&acct, &backend, &store).unwrap();
    server.state.lock().expect("state").commands.clear();
    let report = sync_once(&acct, &backend, &store).unwrap();
    assert_eq!(report.new_messages, Some(0));
    assert!(body_fetches(&server).is_empty(), "{:?}", commands(&server));
    assert!(
        commands(&server)
            .iter()
            .all(|line| !line.contains("BODY.PEEK[HEADER]"))
    );
}

/// The acceptance check for a first sync: on loopback, the newest 50
/// INBOX threads of a 30,000-message mailbox are in the store within 3 s
/// of login. Run it with `cargo test -p fell-core -- --ignored
/// newest_inbox_threads`; it prints the time.
#[test]
#[ignore = "builds a 30,000-message mailbox; run by hand to measure"]
fn newest_inbox_threads_of_a_large_mailbox_arrive_quickly() {
    let server = TestServer::spawn(state_with(vec![
        folder("INBOX", "", 3, "In", 30_000),
        folder("Sent", "\\Sent", 4, "Out", 2_000),
    ]));
    let backend = backend_for(&server);
    let store = Store::open_in_memory().unwrap();
    let acct = account("a1", BackendKind::Imap);
    let started = Instant::now();
    let mut visible_at: Option<Duration> = None;
    let (_, _) = run_pass(&backend, &store, &mut |_| {
        let threads = store.list_threads(&acct.id).unwrap();
        if threads.len() >= 50 {
            visible_at = Some(started.elapsed());
            return true;
        }
        false
    });
    let elapsed = visible_at.expect("50 threads arrived");
    let threads = store.list_threads(&acct.id).unwrap();
    let newest: Vec<u32> = threads
        .iter()
        .take(50)
        .map(|thread| uid_of(&thread.subject))
        .collect();
    assert_eq!(newest, (29_951..=30_000).rev().collect::<Vec<_>>());
    eprintln!("newest 50 INBOX threads stored {elapsed:?} after login began");
    assert!(elapsed <= Duration::from_secs(3), "{elapsed:?}");
}

#[test]
fn a_body_too_large_to_keep_is_marked_and_not_asked_for_again() {
    let _sizes = set_windows(SMALL);
    let mut inbox = folder("INBOX", "", 3, "In", 30);
    let big = inbox
        .messages
        .iter_mut()
        .find(|message| message.uid == 25)
        .unwrap();
    big.raw.extend(std::iter::repeat_n(b'Q', 4_000));
    big.raw.extend_from_slice(b"\r\n");
    let _limit = super::session::limit_literals_to(2_000);
    let server = TestServer::spawn(state_with(vec![inbox]));
    let backend = backend_for(&server);
    let store = Store::open_in_memory().unwrap();
    let acct = account("a1", BackendKind::Imap);
    sync_once(&acct, &backend, &store).unwrap();

    // The row keeps its headers and says why it has no body.
    let ids = [
        crate::MessageId::new("In25@x"),
        crate::MessageId::new("In24@x"),
    ];
    let row = stored(&store, &acct, "In25@x").expect("the row stays");
    assert_eq!(row.headers.subject, "In 25");
    assert_eq!(
        store.body_states(&acct.id, &ids).unwrap(),
        vec![crate::BodyState::TooLarge, crate::BodyState::Stored]
    );
    let cursor = store.sync_cursor(&acct.id).unwrap();
    for (name, checkpoint) in decode_cursor(cursor.as_ref()) {
        assert_eq!(checkpoint.floor, None, "{name} is read to the oldest");
    }

    // Later passes count it as read and never download it again.
    server.state.lock().expect("state").commands.clear();
    let again = sync_once(&acct, &backend, &store).unwrap();
    assert_eq!(again.new_messages, Some(0));
    assert!(body_fetches(&server).is_empty(), "{:?}", commands(&server));
    assert!(store.missing_bodies(&acct.id, 100).unwrap().is_empty());
}

#[test]
fn a_pending_row_can_be_marked_read_before_its_body_arrives() {
    let _sizes = set_windows(SMALL);
    let server = TestServer::spawn(state_with(vec![folder("INBOX", "", 3, "In", 30)]));
    let backend = backend_for(&server);
    let store = Store::open_in_memory().unwrap();
    // Stop once the newest window's headers are stored, before its bodies.
    let (_, result) = run_pass(&backend, &store, &mut |delta| {
        !delta.messages.is_empty() && delta.messages.iter().all(headers_only)
    });
    assert!(result.is_err());
    let acct = account("a1", BackendKind::Imap);
    assert_eq!(
        store
            .body_states(&acct.id, &[crate::MessageId::new("In30@x")])
            .unwrap(),
        vec![crate::BodyState::Pending]
    );
    let pending = stored(&store, &acct, "In30@x").unwrap();
    assert!(pending.unread);
    store
        .flag_threads(
            &acct.id,
            &[pending.thread_id],
            "INBOX",
            crate::FlagChange::Read,
        )
        .unwrap()
        .unwrap();
    sync_once(&acct, &backend, &store).unwrap();
    assert_eq!(
        store
            .body_states(&acct.id, &[crate::MessageId::new("In30@x")])
            .unwrap(),
        vec![crate::BodyState::Stored]
    );
    assert!(!stored(&store, &acct, "In30@x").unwrap().unread);
}

#[test]
fn a_header_only_copy_supplies_the_revision_for_flag_write_back() {
    let _sizes = set_windows(SMALL);
    let mut inbox = folder("INBOX", "", 3, "In", 1);
    inbox.messages[0].modseq = 7;
    let mut state = state_with(vec![inbox]);
    state.condstore = true;
    let server = TestServer::spawn(state);
    let store = Store::open_in_memory().unwrap();
    let (_, result) = run_pass(&backend_for(&server), &store, &mut |delta| {
        !delta.messages.is_empty() && delta.messages.iter().all(headers_only)
    });
    assert!(result.is_err());

    let acct = account("a1", BackendKind::Imap);
    store.set_write_back(&acct.id, true).unwrap();
    let pending = stored(&store, &acct, "In1@x").unwrap();
    store
        .flag_threads(
            &acct.id,
            &[pending.thread_id],
            "INBOX",
            crate::FlagChange::Read,
        )
        .unwrap()
        .unwrap();
    let outbox = store.outbox(&acct.id).unwrap();
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].flag_modseq, Some(7));
    assert_eq!(outbox[0].flag_base, Some(false));
}

#[test]
fn a_uidvalidity_change_between_visits_starts_the_mailbox_over() {
    let _sizes = set_windows(SMALL);
    let server = TestServer::spawn(state_with(vec![
        folder("INBOX", "", 3, "In", 200),
        folder("Sent", "\\Sent", 4, "Out", 30),
    ]));
    let backend = backend_for(&server);
    let store = Store::open_in_memory().unwrap();
    // While Sent is read, the server renumbers the Inbox.
    let state = server.state.clone();
    let mut renumbered = false;
    let (_, result) = run_pass(&backend, &store, &mut |delta| {
        if !renumbered
            && delta
                .progress
                .as_ref()
                .is_some_and(|progress| progress.folder == "Sent")
        {
            renumbered = true;
            let mut state = state.lock().expect("state");
            let inbox = state
                .mailboxes
                .iter_mut()
                .find(|mailbox| mailbox.name == "INBOX")
                .unwrap();
            inbox.uidvalidity = 7;
        }
        false
    });
    result.unwrap();
    assert!(renumbered);

    let acct = account("a1", BackendKind::Imap);
    let cursor = store.sync_cursor(&acct.id).unwrap();
    let inbox = decode_cursor(cursor.as_ref())
        .into_iter()
        .find(|(name, _)| name == "INBOX")
        .map(|(_, checkpoint)| checkpoint)
        .unwrap();
    assert_eq!(inbox.uidvalidity, 7, "the walk went on under the new UIDs");
    assert_eq!(inbox.floor, None);
    // Every Inbox message is stored under the new UIDVALIDITY, with its body.
    assert_eq!(
        store.stored_uids(&acct.id, "INBOX", 7, (1, 200)).unwrap(),
        (1..=200).collect::<Vec<_>>()
    );
    assert!(
        store
            .stored_uids(&acct.id, "INBOX", 3, (1, 200))
            .unwrap()
            .is_empty(),
        "no copy is left under the old UIDVALIDITY"
    );
}

#[test]
fn without_condstore_a_flag_changed_during_the_walk_is_applied_at_its_end() {
    let _sizes = set_windows(SMALL);
    let server = TestServer::spawn(state_with(vec![
        folder("INBOX", "", 3, "In", 200),
        folder("Sent", "\\Sent", 4, "Out", 30),
    ]));
    let backend = backend_for(&server);
    let store = Store::open_in_memory().unwrap();
    // The newest Inbox message is read on another device while Sent is
    // read, after its window was stored as unread.
    let state = server.state.clone();
    let mut read_elsewhere = false;
    let (_, result) = run_pass(&backend, &store, &mut |delta| {
        if !read_elsewhere
            && delta
                .progress
                .as_ref()
                .is_some_and(|progress| progress.folder == "Sent")
        {
            read_elsewhere = true;
            let mut state = state.lock().expect("state");
            let inbox = state
                .mailboxes
                .iter_mut()
                .find(|mailbox| mailbox.name == "INBOX")
                .unwrap();
            let newest = inbox
                .messages
                .iter_mut()
                .find(|message| message.uid == 200)
                .unwrap();
            newest.flags.push("\\Seen".into());
        }
        false
    });
    result.unwrap();
    assert!(read_elsewhere);
    let acct = account("a1", BackendKind::Imap);
    let newest = stored(&store, &acct, "In200@x").unwrap();
    assert!(!newest.unread, "the change made during the walk landed");
    assert!(stored(&store, &acct, "In199@x").unwrap().unread);
}

#[test]
fn a_refused_final_flag_sweep_retries_in_pages_without_fetching_bodies() {
    let _sizes = set_windows(SMALL);
    // The mailbox exceeds the reply cap, but each flag batch fits.
    let _limit = super::session::limit_untagged_to(275);
    let server = TestServer::spawn(state_with(vec![folder("INBOX", "", 3, "In", 300)]));
    let backend = backend_for(&server);
    let store = Store::open_in_memory().unwrap();
    let acct = account("a1", BackendKind::Imap);
    let (_, result) = run_pass(&backend, &store, &mut |delta| {
        if decode_cursor(delta.cursor.as_ref())
            .iter()
            .any(|(_, checkpoint)| checkpoint.floor == Some(1))
        {
            let mut state = server.state.lock().unwrap();
            let inbox = &mut state.mailboxes[0];
            inbox.messages.last_mut().unwrap().flags = vec!["\\Seen".into()];
            inbox.reject_fetch = true;
        }
        false
    });
    result.unwrap();
    assert!(stored(&store, &acct, "In300@x").unwrap().unread);
    let cursor = store.sync_cursor(&acct.id).unwrap();
    assert_eq!(decode_cursor(cursor.as_ref())[0].1.floor, Some(1));

    {
        let mut state = server.state.lock().unwrap();
        state.mailboxes[0].reject_fetch = false;
        state.commands.clear();
    }
    sync_once(&acct, &backend, &store).unwrap();
    assert!(!stored(&store, &acct, "In300@x").unwrap().unread);
    let cursor = store.sync_cursor(&acct.id).unwrap();
    assert_eq!(decode_cursor(cursor.as_ref())[0].1.floor, None);
    assert!(body_fetches(&server).is_empty());
}

#[test]
fn with_no_sent_role_the_sent_folder_by_name_is_read_early() {
    let _sizes = set_windows(SMALL);
    // The server marks Trash but not Sent, so no folder has the Sent role.
    let server = TestServer::spawn(state_with(vec![
        folder("INBOX", "", 3, "In", 200),
        folder("Sent", "", 4, "Out", 100),
        folder("Trash", "\\Trash", 5, "Bin", 100),
    ]));
    let backend = backend_for(&server);
    let store = Store::open_in_memory().unwrap();
    let (_, result) = run_pass(&backend, &store, &mut |_| false);
    result.unwrap();
    let examined: Vec<String> = commands(&server)
        .iter()
        .filter_map(|line| {
            line.split_once(" EXAMINE \"")
                .map(|(_, rest)| rest.split('"').next().unwrap().to_string())
        })
        .collect();
    assert_eq!(
        examined,
        vec!["INBOX", "Sent", "INBOX", "Trash", "Sent", "Trash"]
    );
}
