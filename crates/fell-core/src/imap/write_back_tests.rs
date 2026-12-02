//! Write-back against the in-process IMAP server, including durable replay
//! and undo of the local actions that create outbox rows.

mod reconnect;

use crate::FlagChange;
use crate::account::{Account, AccountId, BackendKind};
use crate::backend::{ImapBackend, MailBackend};
use crate::outbox::{DropReason, OutboxKind, OutboxState};
use crate::store::Store;
use crate::sync::sync_once;
use crate::threading::ThreadId;

use super::sync_tests::unused_smtp;
use super::test_server::{
    BodyForm, FixtureMailbox, FixtureMessage, TestServer, TestState, raw_message,
};
use super::{ImapConfig, ImapSecurity, replay_outbox};

#[test]
fn write_session_logs_only_redacted_mutation_attempts() {
    use super::session::{WriteError, WriteSession};

    let fx = Fixture::new();
    let dir = tempfile::tempdir().unwrap();
    let label = "Labels/Private-project";
    let keyword = "private-keyword";
    let mime = raw_message(
        "private-message-id@x",
        None,
        "Private subject",
        "Private sender <private-sender@x>",
        "Private message body",
        "",
    );
    let log = crate::diagnostics::capture_log(dir.path(), || {
        let mut session = WriteSession::open(&fx.backend.config).unwrap();
        session.select("INBOX").unwrap();
        session.create_label_mailbox(label).unwrap();
        assert!(matches!(
            session.create_label_mailbox(label),
            Err(WriteError::Refused(_))
        ));
        session.uid_copy(1, label).unwrap();
        session.set_keyword(1, keyword, true).unwrap();
        session
            .uid_store_flag(1, OutboxKind::Seen, false, None)
            .unwrap();
        session
            .uid_store_flag(1, OutboxKind::Flagged, true, None)
            .unwrap();
        session.uid_move(&[1], "Archive").unwrap();
        session.mark_deleted(2).unwrap();
        session.expunge_uid(2).unwrap();
        session.append(r#""Archive""#, &mime, true).unwrap();
        session.logout();
    });
    let commands: Vec<_> = log
        .lines()
        .map(|line| line.split_once(" IMAP ").unwrap().1)
        .collect();
    assert_eq!(
        commands,
        [
            "CREATE dispatched",
            "CREATE dispatched",
            "UID COPY dispatched",
            "UID STORE keyword dispatched set=true conditional=false",
            "UID STORE Seen dispatched set=false conditional=false",
            "UID STORE Flagged dispatched set=true conditional=false",
            "UID MOVE dispatched copies=1",
            "UID STORE Deleted dispatched set=true conditional=false",
            "UID EXPUNGE dispatched",
            "APPEND dispatched draft=true",
        ],
    );
}

fn mailbox(name: &str, flags: &str, uidvalidity: u32, messages: &[(u32, &str)]) -> FixtureMailbox {
    FixtureMailbox {
        name: name.into(),
        list_flags: flags.into(),
        uidvalidity,
        uidnext: None,
        omit_uidnext: false,
        reject_examine: false,
        reject_fetch: false,
        vanished: Vec::new(),
        messages: messages
            .iter()
            .map(|(uid, subject)| FixtureMessage {
                uid: *uid,
                flags: vec!["\\Seen".into()],
                modseq: 1,
                body_form: BodyForm::Literal,
                raw: raw_message(
                    &format!("{}@x", subject.to_ascii_lowercase()),
                    None,
                    subject,
                    "Ann <ann@x>",
                    &format!("{subject} body"),
                    "",
                ),
            })
            .collect(),
    }
}

/// INBOX with Alpha (UID 1) and Bravo (UID 2); Archive and Work are empty.
fn state() -> TestState {
    state_with(vec![
        mailbox("INBOX", "", 7, &[(1, "Alpha"), (2, "Bravo")]),
        mailbox("Archive", "\\Archive", 30, &[]),
        mailbox("Work", "", 40, &[]),
    ])
}

fn state_with(mailboxes: Vec<FixtureMailbox>) -> TestState {
    TestState {
        username: "caleb".into(),
        password: "secret".into(),
        condstore: false,
        close_after_starttls: false,
        close_during_uid_fetch: false,
        utf8_accept: false,
        require_utf8_for_login: false,
        close_after_body_fetches: None,
        commands: Vec::new(),
        idle: false,
        idle_push: false,
        idle_news_first: false,
        idle_bad: false,
        qresync: false,
        expunge_during_search: false,
        vanished_reply: None,
        special_use: true,
        reject_list_return: false,
        part_write_delay: None,
        part_ignores_window: false,
        mailboxes,
    }
}

struct Fixture {
    server: TestServer,
    account: Account,
    backend: ImapBackend,
    store: Store,
}

impl Fixture {
    /// Synced once, with write-back on and a server that offers MOVE and
    /// UIDPLUS.
    fn new() -> Self {
        Self::with_store(Store::open_in_memory().unwrap())
    }

    fn with_store(store: Store) -> Self {
        Self::with(store, state())
    }

    fn with(store: Store, state: TestState) -> Self {
        Self::with_server(store, TestServer::spawn(state))
    }

    fn with_server(store: Store, server: TestServer) -> Self {
        Self::with_server_for_backend(store, server, BackendKind::Imap)
    }

    fn with_server_for_backend(
        store: Store,
        server: TestServer,
        backend_kind: BackendKind,
    ) -> Self {
        server.use_patient_reads();
        {
            let mut writes = server.writes.lock().unwrap();
            writes.moves = true;
            writes.uidplus = true;
        }
        let account = Account {
            id: AccountId("acct".into()),
            display_name: "Caleb".into(),
            email: "c@x".into(),
            backend_kind,
        };
        let backend = ImapBackend {
            account_id: account.id.clone(),
            config: config(server.addr.port()),
            smtp: unused_smtp(),
        };
        let fixture = Self {
            server,
            account,
            backend,
            store,
        };
        let mut config = fixture.account_config();
        config.name.clone_from(&fixture.account.display_name);
        fixture.store.configure_connection(&config).unwrap();
        crate::sync_connection_until(&config, &fixture.store, &mut |_| {}, None, &|| false)
            .unwrap();
        fixture
    }

    fn thread(&self, folder: &str, subject: &str) -> ThreadId {
        self.store
            .threads_in_folder(&self.account.id, folder)
            .unwrap()
            .into_iter()
            .find(|thread| thread.subject == subject)
            .unwrap_or_else(|| panic!("{subject} is not in {folder}"))
            .thread_id
    }

    fn subjects(&self, folder: &str) -> Vec<String> {
        let mut subjects: Vec<String> = self
            .store
            .threads_in_folder(&self.account.id, folder)
            .unwrap()
            .into_iter()
            .map(|thread| thread.subject)
            .collect();
        subjects.sort();
        subjects
    }

    fn replay(&self) -> crate::outbox::ReplayReport {
        replay_outbox(
            &self.backend.config,
            &self.account.id,
            &self.store,
            true,
            true,
        )
        .unwrap()
    }

    fn account_config(&self) -> crate::AccountConfig {
        let mut config = crate::AccountConfig::bridge(
            "c@x",
            "caleb",
            crate::PasswordSource::Inline("secret".into()),
        );
        config.id = self.account.id.as_str().into();
        config.backend = self.account.backend_kind;
        config.port = self.server.addr.port();
        config.security = ImapSecurity::Plain;
        config.write_back = true;
        config
    }

    /// Replay as the sync thread does. This is what the status line sees.
    fn replay_as_window(&self) -> crate::outbox::ReplayReport {
        self.account_config().replay_outbox(&self.store).unwrap()
    }

    fn sync(&self) {
        sync_once(&self.account, &self.backend, &self.store).unwrap();
    }

    /// `(uid, subject)` of each message in a server mailbox.
    fn on_server(&self, name: &str) -> Vec<(u32, String)> {
        let state = self.server.state.lock().unwrap();
        let mailbox = state.mailboxes.iter().find(|m| m.name == name).unwrap();
        mailbox
            .messages
            .iter()
            .map(|message| {
                let raw = String::from_utf8_lossy(&message.raw).into_owned();
                let subject = raw
                    .lines()
                    .find_map(|line| line.strip_prefix("Subject: "))
                    .unwrap_or("")
                    .to_string();
                (message.uid, subject)
            })
            .collect()
    }

    fn commands(&self) -> Vec<String> {
        self.server.state.lock().unwrap().commands.clone()
    }

    fn clear_commands(&self) {
        self.server.state.lock().unwrap().commands.clear();
    }

    /// Commands that change the server, or could.
    fn writes(&self) -> Vec<String> {
        self.commands()
            .into_iter()
            .filter(|command| {
                let upper = command.to_ascii_uppercase();
                [
                    " SELECT ", " MOVE ", " COPY ", " STORE ", " EXPUNGE", " CLOSE",
                ]
                .iter()
                .any(|verb| upper.contains(verb))
            })
            .collect()
    }

    /// Flags of the message at `uid` in a server mailbox.
    fn flags(&self, name: &str, uid: u32) -> Vec<String> {
        let state = self.server.state.lock().unwrap();
        let mailbox = state.mailboxes.iter().find(|m| m.name == name).unwrap();
        mailbox
            .messages
            .iter()
            .find(|message| message.uid == uid)
            .map(|message| message.flags.clone())
            .unwrap_or_default()
    }

    /// Add a message to a server mailbox, as another client would.
    fn deliver(&self, name: &str, uid: u32, raw: Vec<u8>) {
        let mut state = self.server.state.lock().unwrap();
        let mailbox = state.mailboxes.iter_mut().find(|m| m.name == name).unwrap();
        if let Some(next) = &mut mailbox.uidnext {
            *next = (*next).max(uid + 1);
        }
        mailbox.messages.push(FixtureMessage {
            uid,
            flags: Vec::new(),
            modseq: 9,
            body_form: BodyForm::Literal,
            raw,
        });
    }

    /// Whether `message_copies` still has the copy at `uid` in `mailbox`.
    fn copy_recorded(&self, mailbox: &str, uid: u32) -> bool {
        self.store
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM message_copies
                 WHERE account_id = ?1 AND mailbox = ?2 AND uid = ?3",
                rusqlite::params![self.account.id.as_str(), mailbox, uid],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
            > 0
    }

    /// Replay until the rows are dropped, as many tries as it takes.
    fn replay_until_dropped(&self) -> Vec<crate::outbox::DroppedWrite> {
        let mut dropped = Vec::new();
        for _ in 0..super::write_back::MAX_ATTEMPTS {
            self.make_due();
            dropped.extend(self.replay().dropped);
        }
        dropped
    }

    /// Make every waiting row due now.
    fn make_due(&self) {
        self.store
            .connection()
            .execute("UPDATE server_outbox SET retry_unix = 0", [])
            .unwrap();
    }
}

fn config(port: u16) -> ImapConfig {
    ImapConfig {
        host: "127.0.0.1".into(),
        port,
        username: "caleb".into(),
        password: "secret".into(),
        security: ImapSecurity::Plain,
        accept_invalid_certs: false,
        folder_overrides: Vec::new(),
        trust_verified_sender_header: false,
    }
}

fn without_tags(commands: &[String]) -> Vec<String> {
    commands
        .iter()
        .map(|command| {
            command
                .split_once(' ')
                .map_or(command.as_str(), |(_, rest)| rest)
                .to_string()
        })
        .collect()
}

#[test]
fn archiving_a_withheld_message_rechecks_provisional_parts_and_can_save_them() {
    use crate::parts::{PartCache, fetch_part};
    use crate::{BodyState, CancelBodyFetch, MessageId, ReaderBodyFetcher, ReaderParts, RemoteId};

    let id = MessageId::new("provisional@x");
    let message = super::mime_fixtures::mixed_two_attachments(id.as_str());
    let parts = super::parts_from_raw(&message.raw).mime_parts;
    let structure = format!(
        concat!(
            "((\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 19 1 NIL NIL)",
            "(\"APPLICATION\" \"PDF\" NIL NIL NIL \"BASE64\" {} NIL (\"ATTACHMENT\" (\"FILENAME\" \"report.pdf\")))",
            "(\"TEXT\" \"CSV\" NIL NIL NIL \"QUOTED-PRINTABLE\" {} 2 NIL (\"ATTACHMENT\" (\"FILENAME\" \"totals.csv\")))",
            " \"MIXED\")"
        ),
        parts[0].encoded_size, parts[1].encoded_size
    );
    let mut initial = state();
    initial.mailboxes[0].messages.clear();
    let server =
        TestServer::spawn_parallel(initial, [(1, structure.clone()), (2, structure)].into());
    let fx = Fixture::with_server(Store::open_in_memory().unwrap(), server);
    fx.server.state.lock().unwrap().mailboxes[0]
        .messages
        .push(FixtureMessage {
            uid: 2,
            flags: Vec::new(),
            modseq: 1,
            body_form: BodyForm::Literal,
            raw: message.raw.clone(),
        });
    let account = &fx.account.id;
    let mut header = super::to_message(account, "INBOX", "INBOX", 7, 2, &[], &message.raw);
    header.parts = None;
    header.body_text = None;
    header.snippet.clear();
    header.has_attachment = false;
    header.attachment_names.clear();
    fx.store
        .apply_delta(
            account,
            &crate::MailboxDelta {
                messages: vec![header],
                too_large: vec![id.clone()],
                ..Default::default()
            },
        )
        .unwrap();
    let mut reader = ReaderBodyFetcher::default();
    let config = fx.account_config();
    let cancel = CancelBodyFetch::default();
    let open = |reader: &mut ReaderBodyFetcher| {
        assert!(
            reader
                .fetch(
                    &config,
                    &fx.store,
                    std::slice::from_ref(&id),
                    &cancel,
                    || {}
                )
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fx.store
                .body_states(account, std::slice::from_ref(&id))
                .unwrap(),
            [BodyState::TooLarge]
        );
    };
    open(&mut reader);
    let request = |section| {
        fx.store
            .part_request(account, &id, section)
            .unwrap()
            .unwrap()
    };
    let old = request("3");
    assert_eq!(old.copies, [RemoteId("imap:7:2:INBOX".into())]);
    assert!(!old.decoded_size_known);
    let tmp = tempfile::tempdir().unwrap();
    let cache = PartCache::open(tmp.path().join("parts"), 64 * 1024).unwrap();
    let saved = fetch_part(&fx.backend, &cache, &fx.store, &old, &mut |_| {}).unwrap();
    assert_ne!(saved.size, old.part.size);

    fx.store
        .archive_thread(account, &fx.thread("INBOX", "Two files"), "INBOX")
        .unwrap();
    assert_eq!(fx.replay().sent, 1);
    assert_eq!(
        fx.store.reader_parts(account, id.as_str()).unwrap(),
        ReaderParts::Unknown
    );
    let stale = request("3");
    assert!(stale.copies.is_empty(), "old sections are cache-only");
    assert!(!stale.decoded_size_known);
    fx.clear_commands();
    let hit = fetch_part(&fx.backend, &cache, &fx.store, &stale, &mut |_| {}).unwrap();
    assert_eq!(hit.path, saved.path);
    assert!(fx.commands().is_empty());

    open(&mut reader);
    let moved = request("2");
    assert_eq!(moved.copies, [RemoteId("imap:30:1:Archive".into())]);
    assert!(!moved.decoded_size_known);
    assert!(
        fx.commands()
            .iter()
            .any(|command| command.contains("BODYSTRUCTURE"))
    );
    assert!(
        fx.commands()
            .iter()
            .all(|command| !command.contains("BODY.PEEK[]"))
    );
    let mut part = fetch_part(&fx.backend, &cache, &fx.store, &moved, &mut |_| {}).unwrap();
    let path = tmp.path().join("report.pdf");
    std::io::copy(&mut part.file, &mut std::fs::File::create(&path).unwrap()).unwrap();
    assert_eq!(std::fs::read(path).unwrap(), message.bytes[0].1);
    fx.clear_commands();
    let hit = fetch_part(&fx.backend, &cache, &fx.store, &request("3"), &mut |_| {}).unwrap();
    assert_eq!(hit.path, saved.path);
    assert!(
        fx.commands().is_empty(),
        "verified cache hit survived the move"
    );
}

#[test]
fn reconnecting_with_a_different_greeting_keeps_the_cursor_and_writes() {
    let fx = Fixture::new();
    let config = fx.account_config();
    let account = &fx.account.id;
    let cursor = fx.store.sync_cursor(account).unwrap().unwrap();
    fx.store
        .archive_thread(account, &fx.thread("INBOX", "Alpha"), "INBOX")
        .unwrap();
    let queued = fx.store.outbox(account).unwrap();
    let bytes_before = fx.server.sent.load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        bytes_before > 0,
        "the fixture includes this count in its greeting"
    );
    fx.clear_commands();
    crate::sync_connection_until(&config, &fx.store, &mut |_| {}, None, &|| false).unwrap();
    assert_eq!(
        fx.store.sync_cursor(account).unwrap().unwrap().token,
        cursor.token
    );
    assert_eq!(fx.store.outbox(account).unwrap(), queued);
    assert_eq!(fx.store.held_write_count(account).unwrap(), 0);
    assert!(
        fx.commands()
            .iter()
            .all(|command| !command.contains("BODY.PEEK[]")),
        "a new greeting must not trigger a full fetch"
    );
    assert_eq!(fx.replay_as_window().sent, 1);
}

#[test]
fn endpoint_change_releases_resends_or_discards_held_moves() {
    for action in ["restore", "resend", "discard", "reset"] {
        let mut source = state();
        if action == "restore" {
            let raw = &mut source.mailboxes[0].messages[0].raw;
            *raw = String::from_utf8_lossy(raw)
                .split_inclusive('\n')
                .filter(|line| !line.starts_with("Message-ID:"))
                .collect::<String>()
                .into_bytes();
        }
        let fx = Fixture::with(Store::open_in_memory().unwrap(), source);
        let store = &fx.store;
        let account = &fx.account.id;
        let original = fx.account_config();
        let next_server = TestServer::spawn(state_with(vec![
            mailbox(
                "INBOX",
                "",
                7,
                &[(1, "Unrelated"), (91, "Alpha"), (92, "Bravo")],
            ),
            mailbox("Archive", "\\Archive", 30, &[]),
        ]));
        next_server.use_patient_reads();
        {
            let mut writes = next_server.writes.lock().unwrap();
            writes.moves = true;
            writes.uidplus = true;
        }
        let next = crate::AccountConfig {
            port: next_server.addr.port(),
            ..original.clone()
        };
        let subject = fx.thread("INBOX", "Alpha");
        store.archive_thread(account, &subject, "INBOX").unwrap();
        let original_id = store.outbox(account).unwrap()[0].message_id.clone();
        store.configure_connection(&next).unwrap();
        let sync = |config| {
            crate::sync_connection_until(config, store, &mut |_| {}, None, &|| false).unwrap()
        };
        sync(&next);
        assert_eq!(store.held_write_count(account).unwrap(), 1);
        assert_eq!(next.replay_outbox(store).unwrap().sent, 0);
        assert_eq!(fx.subjects("Archive"), ["Alpha"]);
        match action {
            "discard" => {
                assert_eq!(store.discard_held_writes(account).unwrap(), 1);
                assert!(fx.subjects("Archive").is_empty());
                assert!(fx.subjects("INBOX").contains(&"Alpha".into()));
            }
            "resend" => {
                assert_eq!(next.resend_held_writes(store).unwrap(), 1);
                assert_eq!(next.replay_outbox(store).unwrap().sent, 1);
                let state = next_server.state.lock().unwrap();
                assert_eq!(
                    state.mailboxes[0]
                        .messages
                        .iter()
                        .map(|message| message.uid)
                        .collect::<Vec<_>>(),
                    [1, 92]
                );
                assert_eq!(state.mailboxes[1].messages.len(), 1);
            }
            "restore" | "reset" => {
                if action == "reset" {
                    fx.server.state.lock().unwrap().mailboxes[0].uidvalidity += 1;
                }
                store.configure_connection(&original).unwrap();
                assert_eq!(
                    original.replay_outbox(store).unwrap().sent,
                    usize::from(action == "restore")
                );
                assert_eq!(
                    store.held_write_count(account).unwrap(),
                    usize::from(action == "reset")
                );
                if action == "restore" {
                    assert!(super::rfc822::is_synthetic_message_id(&original_id));
                    let restored: String = store.connection().query_row(
                        "SELECT message_id FROM message_copies WHERE account_id = ?1 AND folder = 'Archive'",
                        [account.as_str()], |row| row.get(0),
                    ).unwrap();
                    assert_eq!(restored, original_id);
                }
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn replay_logs_out_of_resume_session_when_pending_writes_are_in_backoff() {
    let fx = Fixture::new();
    let store = &fx.store;
    let account = &fx.account.id;
    let original = fx.account_config();
    store
        .archive_thread(account, &fx.thread("INBOX", "Alpha"), "INBOX")
        .unwrap();
    store
        .configure_connection(&crate::AccountConfig {
            port: 1,
            ..original.clone()
        })
        .unwrap();
    store.configure_connection(&original).unwrap();
    crate::sync_connection_until(&original, store, &mut |_| {}, None, &|| false).unwrap();
    store
        .archive_thread(account, &fx.thread("INBOX", "Bravo"), "INBOX")
        .unwrap();
    store
        .connection()
        .execute(
            "UPDATE server_outbox SET retry_unix = ?1 WHERE state = 'pending'",
            [i64::MAX],
        )
        .unwrap();
    fx.server.writes.lock().unwrap().refuse_select_mailbox = Some("INBOX".into());

    fx.clear_commands();
    for _ in 0..2 {
        let report = fx.replay_as_window();
        assert_eq!(report.waiting, 1);
        assert_eq!(report.sent, 0);
        assert!(report.interrupted.is_none());
        assert_eq!(store.held_write_count(account).unwrap(), 1);
    }
    assert_eq!(
        without_tags(&fx.writes()),
        [
            r#"SELECT "INBOX""#,
            r#"SELECT "Archive""#,
            r#"SELECT "INBOX""#,
            r#"SELECT "Archive""#,
        ]
    );
    let commands = without_tags(&fx.commands());
    assert_eq!(commands.iter().filter(|line| *line == "LOGOUT").count(), 2);
}

#[test]
fn resending_verifies_the_original_move_and_skips_an_unidentified_reverse() {
    let fx = Fixture::with_store(Store::open_in_memory().unwrap());
    let store = &fx.store;
    let account = &fx.account.id;
    store
        .archive_thread(account, &fx.thread("INBOX", "Alpha"), "INBOX")
        .unwrap();
    let keeper: String = store
        .connection()
        .query_row(
            "SELECT message_id FROM messages WHERE account_id = ?1 AND subject = 'Bravo'",
            [account.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    // A folded move still carries the original Message-ID for the server.
    store
        .connection()
        .execute(
            "UPDATE server_outbox SET message_id = ?2 WHERE account_id = ?1 AND kind = 'move'",
            rusqlite::params![account.as_str(), keeper],
        )
        .unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO server_outbox (account_id, kind, state, message_id,
               source_folder, target_folder, error, created_unix, generation)
             SELECT account_id, kind, state, message_id, source_folder,
                    target_folder, ?2, created_unix, generation
             FROM server_outbox WHERE account_id = ?1 AND kind = 'move'",
            rusqlite::params![account.as_str(), crate::outbox::UNIDENTIFIED_SPLIT_MOVE],
        )
        .unwrap();
    let legacy = store.connection().last_insert_rowid();
    let next_server = TestServer::spawn(state_with(vec![
        mailbox("INBOX", "", 7, &[(91, "Alpha"), (92, "Bravo")]),
        mailbox("Archive", "\\Archive", 30, &[]),
    ]));
    next_server.use_patient_reads();
    {
        let mut writes = next_server.writes.lock().unwrap();
        writes.moves = true;
        writes.uidplus = true;
    }
    let next = crate::AccountConfig {
        port: next_server.addr.port(),
        ..fx.account_config()
    };
    store.configure_connection(&next).unwrap();
    assert_eq!(store.held_write_count(account).unwrap(), 2);
    assert_eq!(next.resend_held_writes(store).unwrap(), 1);
    assert_eq!(
        store.outbox_state(account, legacy).unwrap(),
        Some(OutboxState::Held)
    );
    assert_eq!(next.replay_outbox(store).unwrap().sent, 1);
    let inbox_uids: Vec<_> = next_server.state.lock().unwrap().mailboxes[0]
        .messages
        .iter()
        .map(|message| message.uid)
        .collect();
    assert_eq!(inbox_uids, [92]);

    let folders = |folder| fx.subjects(folder);
    let before = (folders("INBOX"), folders("Archive"));
    assert_eq!(store.discard_held_writes(account).unwrap(), 1);
    assert_eq!((folders("INBOX"), folders("Archive")), before);
}

#[test]
fn resending_uses_the_listed_folder_and_the_current_archive_destination() {
    let fx = Fixture::with(
        Store::open_in_memory().unwrap(),
        state_with(vec![
            mailbox("INBOX", "", 7, &[(1, "Alpha"), (2, "Bravo")]),
            mailbox("Old Archive", "\\Archive", 30, &[]),
            mailbox("Junk", "\\Junk", 31, &[]),
            mailbox("Spam", "", 32, &[]),
        ]),
    );
    let account = &fx.account.id;
    fx.store
        .move_thread(account, &fx.thread("INBOX", "Alpha"), "INBOX", "Spam")
        .unwrap();
    fx.store
        .archive_thread(account, &fx.thread("INBOX", "Bravo"), "INBOX")
        .unwrap();
    let next_server = TestServer::spawn(state_with(vec![
        mailbox("INBOX", "", 40, &[(91, "Alpha"), (92, "Bravo")]),
        mailbox("Everything", "\\All", 41, &[]),
        mailbox("Junk", "\\Junk", 42, &[]),
        mailbox("Spam", "", 43, &[]),
    ]));
    next_server.use_patient_reads();
    {
        let mut writes = next_server.writes.lock().unwrap();
        writes.moves = true;
        writes.uidplus = true;
    }
    let (alpha, bravo) = {
        let state = next_server.state.lock().unwrap();
        let inbox = &state.mailboxes[0].messages;
        (inbox[0].raw.clone(), inbox[1].raw.clone())
    };
    let next = crate::AccountConfig {
        port: next_server.addr.port(),
        ..fx.account_config()
    };
    fx.store.configure_connection(&next).unwrap();
    assert_eq!(fx.store.held_write_count(account).unwrap(), 2);
    let resending = next.requeue_held_writes(&fx.store).unwrap();
    assert_eq!(resending.len(), 2);
    for &id in &resending {
        assert_eq!(
            fx.store.outbox_state(account, id).unwrap(),
            Some(OutboxState::Pending)
        );
    }
    assert_eq!(next.replay_outbox(&fx.store).unwrap().sent, 2);
    for id in resending {
        assert_eq!(
            fx.store.outbox_state(account, id).unwrap(),
            Some(OutboxState::Done)
        );
    }
    let state = next_server.state.lock().unwrap();
    assert!(state.mailboxes[0].messages.is_empty());
    assert_eq!(state.mailboxes[1].messages[0].raw, bravo);
    assert!(state.mailboxes[2].messages.is_empty());
    assert_eq!(state.mailboxes[3].messages[0].raw, alpha);
}

#[test]
fn resending_a_held_follow_on_uses_only_its_parents_placement() {
    for uidplus in [true, false] {
        let fx = Fixture::new();
        let account = &fx.account.id;
        let alpha = fx.thread("INBOX", "Alpha");
        fx.store.archive_thread(account, &alpha, "INBOX").unwrap();
        fx.store
            .move_thread(account, &alpha, "Archive", "Work")
            .unwrap();
        let rows = fx.store.outbox(account).unwrap();
        assert_eq!(rows[1].follows_move, Some(rows[0].id));

        let next_server = TestServer::spawn(state_with(vec![
            mailbox("INBOX", "", 41, &[(91, "Alpha")]),
            mailbox("New Archive", "\\Archive", 42, &[(70, "Alpha")]),
            mailbox("Work", "", 43, &[]),
        ]));
        next_server.use_patient_reads();
        {
            let mut writes = next_server.writes.lock().unwrap();
            writes.moves = true;
            writes.uidplus = uidplus;
        }
        let next = crate::AccountConfig {
            port: next_server.addr.port(),
            ..fx.account_config()
        };
        fx.store.configure_connection(&next).unwrap();
        assert_eq!(fx.store.held_write_count(account).unwrap(), 2);
        assert_eq!(
            next.requeue_held_writes(&fx.store).unwrap(),
            [rows[0].id, rows[1].id]
        );
        assert_eq!(fx.store.held_write_count(account).unwrap(), 0);

        let report = next.replay_outbox(&fx.store).unwrap();
        assert_eq!(report.sent, if uidplus { 2 } else { 1 });
        assert!(report.dropped.is_empty());
        if !uidplus {
            let notice = fx.store.unconfirmed_server_moves(account).unwrap();
            assert_eq!(notice.len(), 1);
            assert_eq!(notice[0].id, rows[1].id);
            assert_eq!(notice[0].reason, DropReason::UnconfirmedMove);
        }
        let state = next_server.state.lock().unwrap();
        let moves: Vec<_> = state
            .commands
            .iter()
            .filter(|cmd| cmd.contains(" UID MOVE "))
            .filter_map(|cmd| cmd.split_once(' ').map(|(_, body)| body))
            .collect();
        if uidplus {
            assert_eq!(
                moves,
                [r#"UID MOVE 91 "New Archive""#, r#"UID MOVE 71 "Work""#]
            );
            assert_eq!(state.mailboxes[2].messages.len(), 1);
        } else {
            assert_eq!(moves, [r#"UID MOVE 91 "New Archive""#]);
            assert!(state.mailboxes[2].messages.is_empty());
        }
        assert_eq!(state.mailboxes[1].messages[0].uid, 70);
    }
}

#[test]
fn resending_a_follow_on_can_wait_for_its_parent_or_destination() {
    for missing_destination in [false, true] {
        let fx = Fixture::new();
        let account = &fx.account.id;
        let alpha = fx.thread("INBOX", "Alpha");
        fx.store.archive_thread(account, &alpha, "INBOX").unwrap();
        fx.store
            .move_thread(account, &alpha, "Archive", "Work")
            .unwrap();
        let rows = fx.store.outbox(account).unwrap();
        let (parent, child) = (rows[0].id, rows[1].id);
        assert_eq!(rows[1].follows_move, Some(parent));

        let inbox = [(91, "Alpha")];
        let mut mailboxes = vec![
            mailbox(
                "INBOX",
                "",
                41,
                if missing_destination { &inbox } else { &[] },
            ),
            mailbox("Archive", "\\Archive", 42, &[(70, "Other")]),
        ];
        if !missing_destination {
            mailboxes.push(mailbox("Work", "", 43, &[]));
        }
        let server = TestServer::spawn(state_with(mailboxes));
        server.use_patient_reads();
        {
            let mut writes = server.writes.lock().unwrap();
            writes.moves = true;
            writes.uidplus = true;
        }
        let next = crate::AccountConfig {
            port: server.addr.port(),
            ..fx.account_config()
        };
        fx.store.configure_connection(&next).unwrap();

        let first = next.resend_held_writes_with_outcomes(&fx.store).unwrap();
        assert_eq!(first.unconfirmed, 0);
        assert_eq!(
            fx.store.outbox_state(account, child).unwrap(),
            Some(OutboxState::Held)
        );
        let expected = if missing_destination {
            assert_eq!(first.queued, [parent]);
            assert_eq!(next.replay_outbox(&fx.store).unwrap().sent, 1);
            server
                .state
                .lock()
                .unwrap()
                .mailboxes
                .push(mailbox("Work", "", 43, &[]));
            vec![child]
        } else {
            assert!(first.queued.is_empty());
            assert_eq!(fx.store.held_write_count(account).unwrap(), 2);
            server.state.lock().unwrap().mailboxes[0].messages =
                mailbox("INBOX", "", 41, &inbox).messages;
            vec![parent, child]
        };

        let second = next.resend_held_writes_with_outcomes(&fx.store).unwrap();
        assert_eq!(second.unconfirmed, 0);
        assert_eq!(second.queued, expected);
        assert_eq!(next.replay_outbox(&fx.store).unwrap().sent, expected.len());
        assert!(
            fx.store
                .unconfirmed_server_moves(account)
                .unwrap()
                .is_empty()
        );
        let state = server.state.lock().unwrap();
        assert_eq!(state.mailboxes[1].messages[0].uid, 70);
        assert_eq!(state.mailboxes[1].messages.len(), 1);
        assert_eq!(state.mailboxes[2].messages.len(), 1);
        let moves: Vec<_> = state
            .commands
            .iter()
            .filter_map(|command| {
                let (_, body) = command.split_once(' ')?;
                body.starts_with("UID MOVE ").then_some(body)
            })
            .collect();
        assert_eq!(moves, [r#"UID MOVE 91 "Archive""#, r#"UID MOVE 71 "Work""#]);
    }
}

#[test]
fn resending_an_unverifiable_follow_on_drops_it_without_using_an_old_uid() {
    for sent in [false, true] {
        let fx = Fixture::new();
        let account = &fx.account.id;
        let alpha = fx.thread("INBOX", "Alpha");
        fx.store.archive_thread(account, &alpha, "INBOX").unwrap();
        fx.store
            .move_thread(account, &alpha, "Archive", "Work")
            .unwrap();
        let rows = fx.store.outbox(account).unwrap();
        let child = rows[1].id;
        assert_eq!(rows[1].follows_move, Some(rows[0].id));
        // Stop before the second dispatch, then cover both a queued child
        // and a process that recorded attempting that child before restart.
        fx.store
            .connection()
            .execute(
                "UPDATE server_outbox SET retry_unix = ?2 WHERE id = ?1",
                rusqlite::params![child, i64::MAX],
            )
            .unwrap();
        assert_eq!(fx.replay_as_window().sent, 1);
        let parent = &fx.store.outbox(account).unwrap()[0];
        assert_eq!(parent.state, OutboxState::Done);
        let old_uid = parent.placed_uid.unwrap();
        if sent {
            fx.store
                .connection()
                .execute(
                    "UPDATE server_outbox
                 SET sent = 1, source_mailbox = 'Archive', uid = ?2, uidvalidity = ?3
                 WHERE id = ?1",
                    rusqlite::params![child, old_uid, parent.placed_uidvalidity],
                )
                .unwrap();
        }

        let next_server = TestServer::spawn(state_with(vec![
            mailbox("INBOX", "", 7, &[]),
            mailbox(
                "Archive",
                "\\Archive",
                30,
                &[(old_uid, "Other"), (70, "Alpha")],
            ),
            mailbox("Work", "", 43, &[]),
        ]));
        next_server.use_patient_reads();
        next_server.writes.lock().unwrap().moves = true;
        let next = crate::AccountConfig {
            port: next_server.addr.port(),
            ..fx.account_config()
        };
        fx.store.configure_connection(&next).unwrap();
        assert_eq!(fx.store.held_write_count(account).unwrap(), 1);
        let result = next.resend_held_writes_with_outcomes(&fx.store).unwrap();
        assert_eq!(result.unconfirmed, 1);
        assert!(result.queued.is_empty());
        assert_eq!(fx.store.held_write_count(account).unwrap(), 0);
        assert_eq!(
            fx.store.outbox_state(account, child).unwrap(),
            Some(OutboxState::Dropped)
        );
        assert_eq!(next.replay_outbox(&fx.store).unwrap().sent, 0);
        assert_eq!(
            fx.store.unconfirmed_server_moves(account).unwrap(),
            [crate::UnconfirmedServerMove {
                id: child,
                subject: Some("Alpha".into()),
                source_folder: "Archive".into(),
                target_folder: "Work".into(),
                reason: DropReason::UnconfirmedMove,
            }]
        );
        let state = next_server.state.lock().unwrap();
        assert!(
            !state
                .commands
                .iter()
                .any(|command| command.contains(" UID MOVE "))
        );
        assert_eq!(state.mailboxes[1].messages.len(), 2);
        assert!(state.mailboxes[2].messages.is_empty());
    }
}

#[test]
fn resending_a_held_undo_does_not_move_a_copy_on_a_different_endpoint() {
    let fx = Fixture::new();
    let account = &fx.account.id;
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store.archive_thread(account, &alpha, "INBOX").unwrap();
    assert_eq!(fx.replay_as_window().sent, 1);
    fx.store.undo(account).unwrap();
    let rows = fx.store.outbox(account).unwrap();
    let undo = &rows[1];
    assert_eq!(undo.reverses, Some(rows[0].id));
    let old_uid = undo.uid.unwrap();

    let next_server = TestServer::spawn(state_with(vec![
        mailbox("INBOX", "", 7, &[]),
        mailbox(
            "Archive",
            "\\Archive",
            30,
            &[(old_uid, "Other"), (70, "Alpha")],
        ),
    ]));
    next_server.use_patient_reads();
    next_server.writes.lock().unwrap().moves = true;
    let next = crate::AccountConfig {
        port: next_server.addr.port(),
        ..fx.account_config()
    };
    fx.store.configure_connection(&next).unwrap();
    assert_eq!(fx.store.held_write_count(account).unwrap(), 1);
    let result = next.resend_held_writes_with_outcomes(&fx.store).unwrap();
    assert_eq!(result.unconfirmed, 1);
    assert!(result.queued.is_empty());
    assert_eq!(fx.store.held_write_count(account).unwrap(), 0);
    assert_eq!(
        fx.store.outbox_state(account, undo.id).unwrap(),
        Some(OutboxState::Dropped)
    );
    assert_eq!(next.replay_outbox(&fx.store).unwrap().sent, 0);
    assert_eq!(
        fx.store.unconfirmed_server_moves(account).unwrap(),
        [crate::UnconfirmedServerMove {
            id: undo.id,
            subject: Some("Alpha".into()),
            source_folder: "Archive".into(),
            target_folder: "INBOX".into(),
            reason: DropReason::UnconfirmedReverse,
        }]
    );
    let state = next_server.state.lock().unwrap();
    assert!(
        !state
            .commands
            .iter()
            .any(|command| command.contains(" UID MOVE "))
    );
    assert_eq!(state.mailboxes[1].messages.len(), 2);
    assert!(state.mailboxes[0].messages.is_empty());
}

#[test]
fn resending_never_reapplies_a_move_already_undone_locally() {
    let fx = Fixture::new();
    let store = &fx.store;
    let account = &fx.account.id;
    let original = fx.account_config();
    store
        .archive_thread(account, &fx.thread("INBOX", "Alpha"), "INBOX")
        .unwrap();
    fx.server.writes.lock().unwrap().lose_before_move = true;
    assert!(fx.replay_as_window().interrupted.is_some());
    assert!(store.outbox(account).unwrap()[0].sent);
    store.undo(account).unwrap();
    let rows = store.outbox(account).unwrap();
    assert_eq!(rows[1].reverses, Some(rows[0].id));

    let server = TestServer::spawn(state_with(vec![
        mailbox("INBOX", "", 7, &[(91, "Alpha")]),
        mailbox("Archive", "\\Archive", 30, &[]),
    ]));
    server.use_patient_reads();
    server.writes.lock().unwrap().moves = true;
    let next = crate::AccountConfig {
        port: server.addr.port(),
        ..original.clone()
    };
    store.configure_connection(&next).unwrap();
    assert_eq!(store.held_write_count(account).unwrap(), 2);

    let resend = next.resend_held_writes_with_outcomes(store).unwrap();
    assert!(resend.queued.is_empty());
    assert_eq!(resend.unconfirmed, 1);
    assert_eq!(store.held_write_count(account).unwrap(), 0);
    for row in &rows {
        assert_eq!(
            store.outbox_state(account, row.id).unwrap(),
            Some(OutboxState::Dropped)
        );
    }
    let notices = store.unconfirmed_server_moves(account).unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].id, rows[1].id);
    assert_eq!(notices[0].reason, DropReason::UnconfirmedReverse);
    store
        .dismiss_unconfirmed_server_move(account, rows[1].id)
        .unwrap();
    assert_eq!(next.replay_outbox(store).unwrap().sent, 0);
    assert_eq!(next.resend_held_writes(store).unwrap(), 0);
    {
        let state = server.state.lock().unwrap();
        assert_eq!(state.mailboxes[0].messages[0].uid, 91);
        assert!(state.mailboxes[1].messages.is_empty());
        assert!(!state.commands.iter().any(|cmd| cmd.contains(" UID MOVE ")));
    }

    store.configure_connection(&original).unwrap();
    fx.clear_commands();
    assert_eq!(original.replay_outbox(store).unwrap().sent, 0);
    assert!(fx.writes().is_empty());
    assert_eq!(
        fx.on_server("INBOX"),
        [(1, "Alpha".into()), (2, "Bravo".into())]
    );
    assert!(fx.on_server("Archive").is_empty());
}

#[test]
fn archive_moves_the_right_uid_and_undo_moves_it_back() {
    let fx = Fixture::new();
    let bravo = fx.thread("INBOX", "Bravo");
    fx.store
        .archive_thread(&fx.account.id, &bravo, "INBOX")
        .unwrap();
    assert_eq!(fx.subjects("INBOX"), vec!["Alpha"]);

    let queued = fx.store.outbox(&fx.account.id).unwrap();
    assert_eq!(queued.len(), 1);
    let row = &queued[0];
    assert_eq!(row.state, OutboxState::Pending);
    assert_eq!(row.source_mailbox.as_deref(), Some("INBOX"));
    assert_eq!((row.uidvalidity, row.uid), (Some(7), Some(2)));
    assert_eq!(row.target_folder, "Archive");
    assert_eq!(row.target_mailbox.as_deref(), Some("Archive"));

    fx.clear_commands();
    let report = fx.replay();
    assert_eq!((report.sent, report.waiting), (1, 0));
    assert!(report.dropped.is_empty());
    assert_eq!(
        without_tags(&fx.writes()),
        vec!["SELECT \"INBOX\"", "UID MOVE 2 \"Archive\""]
    );
    assert_eq!(fx.on_server("INBOX"), vec![(1, "Alpha".to_string())]);
    assert_eq!(fx.on_server("Archive"), vec![(1, "Bravo".to_string())]);
    let sent = &fx.store.outbox(&fx.account.id).unwrap()[0];
    assert_eq!(sent.state, OutboxState::Done);
    assert_eq!(
        (sent.placed_uidvalidity, sent.placed_uid),
        (Some(30), Some(1))
    );

    // A sync pass after the move keeps the row archived.
    fx.sync();
    assert_eq!(fx.subjects("INBOX"), vec!["Alpha"]);
    assert_eq!(fx.subjects("Archive"), vec!["Bravo"]);

    // Undo puts it back locally at once and queues the reverse move.
    fx.store.undo(&fx.account.id).unwrap();
    assert_eq!(fx.subjects("INBOX"), vec!["Alpha", "Bravo"]);
    let rows = fx.store.outbox(&fx.account.id).unwrap();
    assert_eq!(rows.len(), 2);
    let reverse = &rows[1];
    assert_eq!(reverse.action_id, None);
    assert_eq!(reverse.source_mailbox.as_deref(), Some("Archive"));
    assert_eq!((reverse.uidvalidity, reverse.uid), (Some(30), Some(1)));
    assert_eq!(reverse.target_mailbox.as_deref(), Some("INBOX"));

    fx.clear_commands();
    assert_eq!(fx.replay().sent, 1);
    assert_eq!(
        without_tags(&fx.writes()),
        vec!["SELECT \"Archive\"", "UID MOVE 1 \"INBOX\""]
    );
    assert_eq!(
        fx.on_server("INBOX"),
        vec![(1, "Alpha".to_string()), (3, "Bravo".to_string())]
    );
    assert!(fx.on_server("Archive").is_empty());
    fx.sync();
    assert_eq!(fx.subjects("INBOX"), vec!["Alpha", "Bravo"]);
    assert!(fx.subjects("Archive").is_empty());

    // Archiving it again finds the copy where the reverse move put it.
    let bravo = fx.thread("INBOX", "Bravo");
    fx.store
        .archive_thread(&fx.account.id, &bravo, "INBOX")
        .unwrap();
    let again = fx.store.outbox(&fx.account.id).unwrap().pop().unwrap();
    assert_eq!((again.uidvalidity, again.uid), (Some(7), Some(3)));
}

#[test]
fn batch_move_and_undo_replay_moves_for_each_source_folder() {
    let fx = Fixture::with(
        Store::open_in_memory().unwrap(),
        state_with(vec![
            mailbox("INBOX", "", 7, &[(1, "Alpha"), (2, "Unselected")]),
            mailbox("Work", "", 40, &[(1, "Bravo")]),
            mailbox("Sent", "\\Sent", 50, &[(1, "Alpha")]),
            mailbox("Archive", "\\Archive", 30, &[]),
        ]),
    );
    let alpha = fx.thread("INBOX", "Alpha");
    let bravo = fx.thread("Work", "Bravo");
    let (action, count) = fx
        .store
        .move_scoped_threads(
            &fx.account.id,
            &[
                (alpha.clone(), "INBOX".into()),
                (bravo.clone(), "Work".into()),
            ],
            "Archive",
        )
        .unwrap();
    assert_eq!(action.kind, crate::ActionKind::Move);
    assert_eq!(count, 2);
    assert_eq!(fx.subjects("Archive"), ["Alpha", "Bravo"]);
    assert_eq!(fx.subjects("INBOX"), ["Unselected"]);
    assert!(fx.subjects("Work").is_empty());
    assert_eq!(fx.subjects("Sent"), ["Alpha"]);

    let queued = fx.store.outbox(&fx.account.id).unwrap();
    assert_eq!(queued.len(), 2);
    for (row, source) in queued.iter().zip(["INBOX", "Work"]) {
        assert_eq!(row.action_id, Some(action.id));
        assert_eq!(row.source_mailbox.as_deref(), Some(source));
        assert_eq!(row.target_mailbox.as_deref(), Some("Archive"));
    }
    assert_eq!(fx.replay().sent, 2);
    assert_eq!(fx.on_server("Archive").len(), 2);
    assert_eq!(fx.on_server("Sent"), [(1, "Alpha".into())]);

    let (undone, restored) = fx.store.undo_with_threads(&fx.account.id).unwrap();
    assert_eq!(undone, action);
    assert_eq!(restored.len(), 2);
    assert!(restored.contains(&alpha) && restored.contains(&bravo));
    assert!(fx.store.undo(&fx.account.id).is_err());
    assert_eq!(fx.replay().sent, 2);
    assert!(fx.on_server("Archive").is_empty());
    assert_eq!(fx.on_server("INBOX").len(), 2);
    assert_eq!(fx.on_server("Work").len(), 1);
    assert_eq!(fx.on_server("Sent"), [(1, "Alpha".into())]);
    assert_eq!(fx.subjects("INBOX"), ["Alpha", "Unselected"]);
    assert_eq!(fx.subjects("Work"), ["Bravo"]);
    assert!(fx.subjects("Archive").is_empty());
}

#[test]
fn undo_before_replay_sends_nothing() {
    let fx = Fixture::new();
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store
        .archive_thread(&fx.account.id, &alpha, "INBOX")
        .unwrap();
    assert_eq!(fx.store.outbox(&fx.account.id).unwrap().len(), 1);
    fx.store.undo(&fx.account.id).unwrap();
    assert!(fx.store.outbox(&fx.account.id).unwrap().is_empty());

    fx.clear_commands();
    let report = fx.replay();
    assert_eq!((report.sent, report.waiting), (0, 0));
    assert!(fx.commands().is_empty(), "{:?}", fx.commands());
    assert_eq!(fx.on_server("INBOX").len(), 2);
}

#[test]
fn a_restart_mid_queue_replays_each_move_once() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("fell-outbox.db");
    let fx = Fixture::with_store(Store::open(&path).unwrap());
    let alpha = fx.thread("INBOX", "Alpha");
    let bravo = fx.thread("INBOX", "Bravo");
    fx.store
        .archive_thread(&fx.account.id, &alpha, "INBOX")
        .unwrap();
    fx.store
        .move_thread(&fx.account.id, &bravo, "INBOX", "Work")
        .unwrap();

    // The connection drops right after the first move.
    fx.server.writes.lock().unwrap().close_after_moves = Some(1);
    fx.clear_commands();
    let report = fx.replay();
    assert_eq!(report.sent, 1);
    assert_eq!(report.waiting, 1);
    assert!(report.interrupted.is_some());

    // A new process opens the same mailbox file and replays what is left.
    let Fixture {
        server,
        account,
        backend,
        store,
    } = fx;
    drop(store);
    let store = Store::open(&path).unwrap();
    let fx = Fixture {
        server,
        account,
        backend,
        store,
    };
    assert_eq!(fx.replay().sent, 1);
    assert_eq!(fx.replay().sent, 0);

    let moves: Vec<String> = without_tags(&fx.commands())
        .into_iter()
        .filter(|command| command.starts_with("UID MOVE"))
        .collect();
    assert_eq!(moves, vec!["UID MOVE 1 \"Archive\"", "UID MOVE 2 \"Work\""]);
    assert!(fx.on_server("INBOX").is_empty());
    assert_eq!(fx.on_server("Archive"), vec![(1, "Alpha".to_string())]);
    assert_eq!(fx.on_server("Work"), vec![(1, "Bravo".to_string())]);
    drop(fx);
}

#[test]
fn a_uidvalidity_change_drops_the_move() {
    let fx = Fixture::new();
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store
        .archive_thread(&fx.account.id, &alpha, "INBOX")
        .unwrap();
    {
        // The server rebuilt INBOX: UID 1 is another message now.
        let mut state = fx.server.state.lock().unwrap();
        let inbox = state
            .mailboxes
            .iter_mut()
            .find(|m| m.name == "INBOX")
            .unwrap();
        inbox.uidvalidity = 8;
        inbox.messages.swap(0, 1);
        inbox.messages[0].uid = 1;
        inbox.messages[1].uid = 2;
    }
    fx.clear_commands();
    let report = fx.replay_as_window();
    assert_eq!(report.sent, 0);
    assert_eq!(report.dropped.len(), 1);
    assert_eq!(report.dropped[0].reason, DropReason::FolderReset);
    assert_eq!(report.dropped[0].source_folder, "INBOX");
    assert_eq!(without_tags(&fx.writes()), vec!["SELECT \"INBOX\""]);
    assert_eq!(fx.on_server("INBOX").len(), 2);
    let row = &fx.store.outbox(&fx.account.id).unwrap()[0];
    assert_eq!(row.state, OutboxState::Dropped);
    // The local archive stays; nothing is sent again.
    assert_eq!(fx.subjects("Archive"), vec!["Alpha"]);
    fx.clear_commands();
    assert_eq!(fx.replay_as_window(), Default::default());
    assert!(fx.commands().is_empty());
}

#[test]
fn a_refused_move_backs_off_then_drops() {
    let fx = Fixture::new();
    fx.server.writes.lock().unwrap().refuse = Some("[CANNOT] not now".into());
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store
        .archive_thread(&fx.account.id, &alpha, "INBOX")
        .unwrap();

    let report = fx.replay();
    assert_eq!((report.sent, report.waiting), (0, 1));
    let row = &fx.store.outbox(&fx.account.id).unwrap()[0];
    assert_eq!((row.state, row.attempts), (OutboxState::Pending, 1));
    assert!(row.retry_unix > crate::outbox::now_unix());
    assert!(row.error.contains("not now"), "{}", row.error);
    // The server said NO, so it did not move it: the next try is a first send.
    assert!(!row.sent);

    // Not due yet: no connection at all.
    fx.clear_commands();
    assert_eq!(fx.replay().waiting, 1);
    assert!(fx.commands().is_empty());

    let mut dropped = Vec::new();
    for _ in 1..super::write_back::MAX_ATTEMPTS {
        fx.make_due();
        dropped = fx.replay().dropped;
    }
    assert_eq!(dropped.len(), 1);
    assert_eq!(dropped[0].reason, DropReason::MoveRestored);
    let row = &fx.store.outbox(&fx.account.id).unwrap()[0];
    assert_eq!(row.state, OutboxState::Dropped);
    assert_eq!(fx.on_server("INBOX").len(), 2);
    assert_eq!(fx.subjects("INBOX"), ["Alpha", "Bravo"]);
    assert!(fx.subjects("Archive").is_empty());
}

#[test]
fn a_second_move_before_the_first_was_sent_follows_it() {
    let fx = Fixture::new();
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store
        .archive_thread(&fx.account.id, &alpha, "INBOX")
        .unwrap();
    fx.store
        .move_thread(&fx.account.id, &alpha, "Archive", "Work")
        .unwrap();
    let rows = fx.store.outbox(&fx.account.id).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].uid, None, "the Archive copy does not exist yet");

    fx.clear_commands();
    assert_eq!(fx.replay().sent, 2);
    assert_eq!(
        without_tags(&fx.writes()),
        vec![
            "SELECT \"INBOX\"",
            "UID MOVE 1 \"Archive\"",
            "SELECT \"Archive\"",
            "UID MOVE 1 \"Work\"",
        ]
    );
    assert_eq!(fx.on_server("Work"), vec![(1, "Alpha".to_string())]);
    assert!(fx.on_server("Archive").is_empty());

    // Undo the second move only: the message goes back to Archive.
    fx.store.undo(&fx.account.id).unwrap();
    fx.clear_commands();
    assert_eq!(fx.replay().sent, 1);
    assert_eq!(
        without_tags(&fx.writes()),
        vec!["SELECT \"Work\"", "UID MOVE 1 \"Archive\""]
    );
    assert_eq!(fx.on_server("Archive"), vec![(2, "Alpha".to_string())]);
}

#[test]
fn write_back_off_queues_nothing_and_turning_it_off_clears_the_queue() {
    let fx = Fixture::new();
    fx.store.set_write_back(&fx.account.id, false).unwrap();
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store
        .archive_thread(&fx.account.id, &alpha, "INBOX")
        .unwrap();
    assert!(fx.store.outbox(&fx.account.id).unwrap().is_empty());

    fx.store.set_write_back(&fx.account.id, true).unwrap();
    let bravo = fx.thread("INBOX", "Bravo");
    fx.store
        .archive_thread(&fx.account.id, &bravo, "INBOX")
        .unwrap();
    assert_eq!(fx.store.outbox(&fx.account.id).unwrap().len(), 1);
    fx.store.set_write_back(&fx.account.id, false).unwrap();
    assert!(fx.store.outbox(&fx.account.id).unwrap().is_empty());
    fx.clear_commands();
    assert_eq!(fx.replay(), Default::default());
    assert!(fx.commands().is_empty());
}

#[test]
fn labels_stay_local_with_write_back_off() {
    let fx = Fixture::new();
    fx.store.set_write_back(&fx.account.id, false).unwrap();
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store
        .label_thread(
            &fx.account.id,
            &alpha,
            crate::LabelChange::Add("work".into()),
        )
        .unwrap();
    assert!(fx.store.outbox(&fx.account.id).unwrap().is_empty());
    fx.store.set_write_back(&fx.account.id, true).unwrap();
    assert!(fx.store.outbox(&fx.account.id).unwrap().is_empty());
    fx.clear_commands();
    assert_eq!(fx.replay(), Default::default());
    assert!(fx.commands().is_empty());
    assert!(
        fx.store.thread_messages(&fx.account.id, &alpha).unwrap()[0]
            .labels
            .contains(&"work".into())
    );
    fx.store.undo(&fx.account.id).unwrap();
    assert!(fx.store.outbox(&fx.account.id).unwrap().is_empty());
}

#[test]
fn keyword_undo_survives_a_fetch_after_an_interrupted_store() {
    let mut state = state();
    state.condstore = true;
    let fx = Fixture::with(Store::open_in_memory().unwrap(), state);
    let account = &fx.account.id;
    let alpha = fx.thread("INBOX", "Alpha");
    let action = fx
        .store
        .label_thread(account, &alpha, crate::LabelChange::Add("Review".into()))
        .unwrap();
    fx.server.writes.lock().unwrap().lose_reply_to = Some("STORE");
    assert!(fx.replay().interrupted.is_some());
    assert!(fx.flags("INBOX", 1).contains(&"Review".into()));

    assert_eq!(fx.store.undo(account).unwrap().id, action.id);
    fx.clear_commands();
    fx.sync();
    assert!(
        fx.commands()
            .iter()
            .any(|command| command.contains("CHANGEDSINCE"))
    );
    assert!(
        fx.store.thread_messages(account, &alpha).unwrap()[0]
            .labels
            .is_empty()
    );

    assert_eq!(fx.replay().waiting, 0);
    assert!(!fx.flags("INBOX", 1).contains(&"Review".into()));
    fx.sync();
    assert!(
        fx.store.thread_messages(account, &alpha).unwrap()[0]
            .labels
            .is_empty()
    );
}

#[test]
fn keyword_undone_during_the_last_attempt_retires_quietly() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.db");
    let fx = Fixture::with_store(Store::open(&path).unwrap());
    let account = &fx.account.id;
    let alpha = fx.thread("INBOX", "Alpha");
    let action = fx
        .store
        .label_thread(account, &alpha, crate::LabelChange::Add("Review".into()))
        .unwrap();
    let rows = fx.store.outbox(account).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, OutboxKind::Keyword);
    fx.store
        .connection()
        .execute(
            "UPDATE server_outbox SET attempts = ?1 WHERE id = ?2",
            rusqlite::params![super::write_back::MAX_ATTEMPTS - 1, rows[0].id],
        )
        .unwrap();

    // SELECT is in flight, but the label STORE has not been sent yet.
    let undo_account = account.clone();
    fx.server.writes.lock().unwrap().before_refusing_select = Some(Box::new(move || {
        let store = Store::open(path).unwrap();
        assert_eq!(store.undo(&undo_account).unwrap().id, action.id);
        assert!(store.outbox(&undo_account).unwrap().is_empty());
    }));
    fx.clear_commands();
    let report = fx.replay_as_window();
    assert!(
        fx.writes()
            .iter()
            .any(|command| command.contains(" SELECT "))
    );
    assert!(fx.stores().is_empty());
    assert!(
        fx.store.thread_messages(account, &alpha).unwrap()[0]
            .labels
            .is_empty()
    );
    assert_eq!(report, Default::default());
}

#[test]
fn keyword_labels_preserve_reserved_flags_and_undo_per_copy() {
    let mut state = flag_state(false);
    state.mailboxes[0].messages[0]
        .flags
        .push("$Forwarded".into());
    state.mailboxes[1].messages[0].flags.push("Review".into());
    let fx = Fixture::with(Store::open_in_memory().unwrap(), state);
    let account = &fx.account.id;
    let alpha = fx.thread("INBOX", "Alpha");
    let initial = fx.store.thread_messages(account, &alpha).unwrap()[0]
        .labels
        .clone();
    assert_eq!(initial, ["Review"]);
    // Save a local removal first, leaving the server copies' flags as they were.
    fx.store.set_write_back(account, false).unwrap();
    fx.store
        .label_thread(account, &alpha, crate::LabelChange::Remove("Review".into()))
        .unwrap();
    fx.store.set_write_back(account, true).unwrap();
    let action = fx
        .store
        .label_thread(account, &alpha, crate::LabelChange::Add("Review".into()))
        .unwrap();
    assert_eq!(
        fx.store
            .outbox(account)
            .unwrap()
            .iter()
            .filter(|row| row.kind == OutboxKind::Keyword)
            .count(),
        3
    );
    fx.clear_commands();
    assert!(fx.replay().dropped.is_empty());
    assert!(fx.flags("INBOX", 4).contains(&"$Forwarded".into()));
    assert!(fx.flags("INBOX", 4).contains(&"Review".into()));
    assert!(fx.flags(ESCAPED_FOLDER, 12).contains(&"Review".into()));
    assert_eq!(
        fx.stores(),
        [
            "UID STORE 4 +FLAGS.SILENT (Review)",
            "UID STORE 12 +FLAGS.SILENT (Review)"
        ]
    );

    assert_eq!(fx.store.undo(account).unwrap().id, action.id);
    fx.clear_commands();
    assert!(fx.replay().dropped.is_empty());
    assert!(fx.flags("INBOX", 4).contains(&"$Forwarded".into()));
    assert!(!fx.flags("INBOX", 4).contains(&"Review".into()));
    assert!(fx.flags(ESCAPED_FOLDER, 9).contains(&"Review".into()));
    assert_eq!(
        fx.stores(),
        [
            "UID STORE 4 -FLAGS.SILENT (Review)",
            "UID STORE 12 -FLAGS.SILENT (Review)"
        ]
    );
}

#[test]
fn names_outside_the_imap_keyword_grammar_stay_local() {
    let fx = Fixture::new();
    let account = &fx.account.id;
    let thread = fx.thread("INBOX", "Alpha");
    let names = ["a\\Deleted", "x \\Seen", "foo)", "tag]", "Café"];
    for name in names {
        fx.store
            .label_thread(account, &thread, crate::LabelChange::Add(name.into()))
            .unwrap();
    }
    assert!(fx.store.outbox(account).unwrap().is_empty());
    assert_eq!(
        fx.store.thread_messages(account, &thread).unwrap()[0].labels,
        names
    );
    fx.clear_commands();
    assert_eq!(fx.replay(), Default::default());
    assert!(fx.commands().is_empty());
    assert_eq!(fx.flags("INBOX", 1), ["\\Seen"]);
}

#[test]
fn early_keyword_edit_replays_and_undoes_for_every_copy_in_order() {
    let fx = Fixture::with(Store::open_in_memory().unwrap(), flag_state(false));
    let account = &fx.account.id;
    let thread = fx.thread("INBOX", "Alpha");
    let copies = [("INBOX", 4), (ESCAPED_FOLDER, 12), (ESCAPED_FOLDER, 9)];
    let server_has_label = |value| {
        for (folder, uid) in copies {
            assert_eq!(fx.flags(folder, uid).contains(&"Review".into()), value);
        }
    };
    let mut message = fx
        .store
        .thread_messages(account, &thread)
        .unwrap()
        .remove(0);
    message.remote_id = crate::RemoteId("local-preview".into());
    let store = Store::open_in_memory().unwrap();
    store.upsert_account(&fx.account).unwrap();
    store.upsert_message(&message).unwrap();
    store.set_write_back(account, true).unwrap();
    let added = store
        .label_thread(account, &thread, crate::LabelChange::Add("Review".into()))
        .unwrap();
    let outbox = store.outbox(account).unwrap();
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].uid, None);

    let replay = || replay_outbox(&fx.backend.config, account, &store, true, false).unwrap();
    assert_eq!(replay().waiting, 1);
    server_has_label(false);
    sync_once(&fx.account, &fx.backend, &store).unwrap();
    // A later edit must wait for the earlier write on all three copies,
    // including those whose rows are only inserted when replay starts.
    let removed = store
        .label_thread(
            account,
            &thread,
            crate::LabelChange::Remove("Review".into()),
        )
        .unwrap();
    fx.clear_commands();
    assert_eq!(replay().waiting, 0);
    let expected: Vec<_> = ['+', '-']
        .into_iter()
        .flat_map(|sign| {
            copies
                .into_iter()
                .map(move |(_, uid)| format!("UID STORE {uid} {sign}FLAGS.SILENT (Review)"))
        })
        .collect();
    assert_eq!(fx.stores(), expected);
    let early_rows: Vec<_> = store
        .outbox(account)
        .unwrap()
        .into_iter()
        .filter(|row| row.action_id == Some(added.id))
        .collect();
    assert_eq!(early_rows.len(), copies.len());
    assert!(
        early_rows
            .iter()
            .all(|row| row.state == OutboxState::Done && row.sent)
    );
    server_has_label(false);

    assert_eq!(store.undo(account).unwrap().id, removed.id);
    assert_eq!(replay().waiting, 0);
    server_has_label(true);
    assert_eq!(store.undo(account).unwrap().id, added.id);
    assert_eq!(replay().waiting, 0);
    server_has_label(false);
}

#[test]
fn agent_keyword_labels_use_the_same_outbox_and_undo() {
    let fx = Fixture::new();
    let account = &fx.account.id;
    let alpha = fx.thread("INBOX", "Alpha");
    let action = fx
        .store
        .add_thread_label(account, &alpha, "Review", "test-agent")
        .unwrap()
        .unwrap();
    assert!(fx.replay().dropped.is_empty());
    assert!(fx.flags("INBOX", 1).contains(&"Review".into()));
    assert_eq!(
        fx.store.undo_actor(account, "test-agent").unwrap().id,
        action.id
    );
    assert!(fx.replay().dropped.is_empty());
    assert!(!fx.flags("INBOX", 1).contains(&"Review".into()));
}

#[test]
fn bridge_labels_create_copy_and_remove_only_the_label_copy() {
    let server = TestServer::spawn(state());
    {
        let mut writes = server.writes.lock().unwrap();
        writes.uidplus = true;
        writes.moves = true;
    }
    let account = super::sync_tests::account("bridge", BackendKind::Bridge);
    let store = Store::open_in_memory().unwrap();
    let backend = crate::backend::BridgeBackend {
        account_id: account.id.clone(),
        imap: config(server.addr.port()),
        ..Default::default()
    };
    sync_once(&account, &backend, &store).unwrap();
    store.set_write_back(&account.id, true).unwrap();
    let threads: Vec<_> = store
        .threads_in_folder(&account.id, "INBOX")
        .unwrap()
        .into_iter()
        .map(|row| row.thread_id)
        .collect();
    let label = r#"Café & "travel\plan""#;
    let raw = r#"Labels/Caf&AOk- &- "travel\plan""#;
    let action = store
        .label_threads(&account.id, &threads, crate::LabelChange::Add(label.into()))
        .unwrap();
    let replay = || replay_outbox(&backend.imap, &account.id, &store, true, false).unwrap();
    assert_eq!(replay().waiting, 0);
    let page = store
        .label_page(
            &account.id,
            label,
            &crate::FolderSpan::Top { rows: 2 },
            None,
        )
        .unwrap()
        .0;
    assert_eq!(page.threads.len(), 2);
    {
        let state = server.state.lock().unwrap();
        let destination = state.mailboxes.iter().find(|m| m.name == raw).unwrap();
        assert_eq!(destination.messages.len(), 2);
        assert_eq!(
            state
                .commands
                .iter()
                .filter(|cmd| cmd.contains(" UID COPY "))
                .count(),
            2
        );
        assert_eq!(state.mailboxes[0].messages.len(), 2);
    }
    assert_eq!(store.undo(&account.id).unwrap().id, action.id);
    assert_eq!(replay().waiting, 0);
    sync_once(&account, &backend, &store).unwrap();
    {
        let state = server.state.lock().unwrap();
        assert_eq!(state.mailboxes[0].messages.len(), 2);
        assert!(
            state
                .mailboxes
                .iter()
                .find(|m| m.name == raw)
                .unwrap()
                .messages
                .is_empty()
        );
        assert_eq!(
            state
                .commands
                .iter()
                .filter(|cmd| cmd.contains(" UID EXPUNGE "))
                .count(),
            2
        );
        assert!(!state.commands.iter().any(|cmd| cmd.contains(" MOVE ")));
        let mut selected = "";
        for command in &state.commands {
            if let Some((_, mailbox)) = command.split_once(" SELECT ") {
                selected = mailbox;
            }
            if command.contains(" UID STORE ") || command.contains(" UID EXPUNGE ") {
                assert_eq!(selected, format!("{raw:?}"));
            }
        }
    }
    assert!(
        store
            .label_page(
                &account.id,
                label,
                &crate::FolderSpan::Top { rows: 2 },
                None
            )
            .unwrap()
            .0
            .threads
            .is_empty()
    );
    assert_eq!(store.list_labels(&account.id).unwrap(), [label]);
}

#[test]
fn bridge_label_undo_removes_the_copy_created_by_undoing_a_removal() {
    let mut state = state();
    state.mailboxes.push(FixtureMailbox {
        uidnext: Some(1),
        ..mailbox("Labels/Review", "", 8, &[])
    });
    let fx = Fixture::with_server_for_backend(
        Store::open_in_memory().unwrap(),
        TestServer::spawn(state),
        BackendKind::Bridge,
    );
    let account = &fx.account.id;
    let alpha = fx.thread("INBOX", "Alpha");
    let label = "Review";
    for change in [
        crate::LabelChange::Add(label.into()),
        crate::LabelChange::Remove(label.into()),
    ] {
        fx.store.label_thread(account, &alpha, change).unwrap();
        assert!(fx.replay().dropped.is_empty());
    }
    assert!(fx.on_server("Labels/Review").is_empty());
    fx.store.undo(account).unwrap();
    assert!(fx.replay().dropped.is_empty());
    assert_eq!(fx.on_server("Labels/Review"), [(2, "Alpha".into())]);

    fx.store.undo(account).unwrap();
    fx.clear_commands();
    assert!(fx.replay().dropped.is_empty());
    assert!(fx.on_server("Labels/Review").is_empty());
    assert!(without_tags(&fx.writes()).contains(&"UID EXPUNGE 2".into()));
    assert_eq!(
        fx.on_server("INBOX"),
        [(1, "Alpha".into()), (2, "Bravo".into())]
    );
}

#[test]
fn bridge_label_removal_reports_a_copy_created_by_another_client() {
    let mut state = state();
    state.mailboxes.push(mailbox("Labels/Review", "", 8, &[]));
    let fx = Fixture::with_server_for_backend(
        Store::open_in_memory().unwrap(),
        TestServer::spawn(state),
        BackendKind::Bridge,
    );
    let account = &fx.account.id;
    let alpha = fx.thread("INBOX", "Alpha");
    for change in [
        crate::LabelChange::Add("Review".into()),
        crate::LabelChange::Remove("Review".into()),
    ] {
        fx.store.label_thread(account, &alpha, change).unwrap();
    }
    let mut client =
        crate::imap::session::WriteSession::open(&config(fx.server.addr.port())).unwrap();
    client.select("INBOX").unwrap();
    client.uid_copy(1, "Labels/Review").unwrap();
    client.logout();
    fx.sync();
    fx.clear_commands();

    let report = fx.replay();
    assert_eq!(report.dropped.len(), 1);
    assert_eq!(report.dropped[0].reason, DropReason::NotFound);
    assert_eq!(report.dropped[0].target_folder, "Labels/Review");
    assert_eq!(fx.on_server("Labels/Review"), [(1, "Alpha".into())]);
    assert!(
        !fx.commands()
            .iter()
            .any(|command| command.contains(" UID "))
    );
}

#[test]
fn bridge_label_removal_reports_an_unconfirmed_add_before_sync() {
    for undo in [false, true] {
        let mut state = state();
        state.mailboxes.push(mailbox("Labels/Review", "", 8, &[]));
        let fx = Fixture::with_server_for_backend(
            Store::open_in_memory().unwrap(),
            TestServer::spawn(state),
            BackendKind::Bridge,
        );
        let account = &fx.account.id;
        let alpha = fx.thread("INBOX", "Alpha");
        fx.store
            .label_thread(account, &alpha, crate::LabelChange::Add("Review".into()))
            .unwrap();
        fx.server.writes.lock().unwrap().lose_reply_to = Some("COPY");
        assert!(fx.replay().interrupted.is_some());
        assert_eq!(fx.on_server("Labels/Review"), [(1, "Alpha".into())]);
        assert!(!fx.copy_recorded("Labels/Review", 1));

        if undo {
            fx.store.undo(account).unwrap();
        } else {
            fx.store
                .label_thread(account, &alpha, crate::LabelChange::Remove("Review".into()))
                .unwrap();
        }
        fx.make_due();
        fx.clear_commands();
        let report = fx.replay_as_window();
        assert_eq!(report.waiting, 0);
        assert_eq!(report.dropped.len(), 2);
        assert!(report.dropped.iter().all(|write| {
            write.reason == DropReason::NotFound && write.target_folder == "Labels/Review"
        }));
        let rows = fx.store.outbox(account).unwrap();
        assert_eq!(rows[1].reverses, Some(rows[0].id));
        assert_eq!((rows[1].state, rows[1].sent), (OutboxState::Dropped, false));
        assert!(fx.writes().is_empty());

        fx.sync();
        assert!(fx.copy_recorded("Labels/Review", 1));
        assert_eq!(fx.replay_as_window(), Default::default());
        assert_eq!(fx.on_server("Labels/Review"), [(1, "Alpha".into())]);
    }
}

#[test]
fn bridge_label_removal_after_a_refused_copy_reports_only_an_unbound_explicit_remove() {
    for (undo, observed) in [(false, false), (true, false), (false, true)] {
        let (_dir, path) = write_back_db("bridge-refused-copy");
        let mut state = state();
        state.mailboxes.push(mailbox("Labels/Review", "", 80, &[]));
        let mut fx = Fixture::with_server_for_backend(
            Store::open(&path).unwrap(),
            TestServer::spawn(state),
            BackendKind::Bridge,
        );
        let account = &fx.account.id;
        let alpha = fx.thread("INBOX", "Alpha");
        fx.store
            .label_thread(account, &alpha, crate::LabelChange::Add("Review".into()))
            .unwrap();
        // Another client has the same message in this label. Fell's local
        // add was queued before an IMAP sync could observe that copy.
        let message = fx.server.state.lock().unwrap().mailboxes[0].messages[0]
            .raw
            .clone();
        fx.deliver("Labels/Review", 11, message);
        fx.server.writes.lock().unwrap().refuse = Some("COPY refused".into());

        if undo || observed {
            // Preserve the sent state by dropping the refusal reply.
            fx.server.writes.lock().unwrap().lose_reply_to = Some("COPY");
            assert!(fx.replay_as_window().interrupted.is_some());
        }
        if observed {
            fx.sync();
            assert!(fx.copy_recorded("Labels/Review", 11));
        }
        if undo {
            fx.store.undo(account).unwrap();
        } else {
            fx.store
                .label_thread(account, &alpha, crate::LabelChange::Remove("Review".into()))
                .unwrap();
        }

        fx.make_due();
        fx.clear_commands();
        assert_eq!(fx.replay_as_window().waiting, 0, "{undo:?}, {observed:?}");
        assert_eq!(fx.replay_as_window(), Default::default());
        let writes = without_tags(&fx.writes());
        if observed {
            assert!(writes.iter().any(|cmd| cmd == "UID EXPUNGE 11"));
            assert!(fx.on_server("Labels/Review").is_empty());
        } else {
            assert!(
                writes.iter().all(|cmd| {
                    !cmd.starts_with("UID STORE ") && !cmd.starts_with("UID EXPUNGE ")
                })
            );
            assert_eq!(fx.on_server("Labels/Review"), [(11, "Alpha".into())]);
        }
        assert_eq!(
            fx.on_server("INBOX"),
            [(1, "Alpha".into()), (2, "Bravo".into())]
        );

        let status = fx.store.write_back_status(account, true).unwrap();
        assert_eq!(status.retrying, 0);
        if !undo && !observed {
            assert_eq!(status.notices.len(), 1);
            let (id, notice) = &status.notices[0];
            assert_eq!(notice.kind, OutboxKind::BridgeLabel);
            assert_eq!(notice.reason, DropReason::NotFound);
            assert_eq!(notice.target_folder, "Labels/Review");
            drop(fx.store);
            fx.store = Store::open(&path).unwrap();
            assert_eq!(fx.store.write_back_status(account, true).unwrap(), status);
            fx.store.acknowledge_write_back(account, &[*id]).unwrap();
        }
        assert_eq!(
            fx.store.write_back_status(account, true).unwrap(),
            Default::default()
        );
    }
}

#[test]
fn bridge_label_undo_leaves_both_copies_after_an_interrupted_copy() {
    let server = TestServer::spawn(state());
    {
        let mut writes = server.writes.lock().unwrap();
        writes.uidplus = true;
        writes.lose_reply_to = Some("COPY");
    }
    let account = super::sync_tests::account("bridge", BackendKind::Bridge);
    let store = Store::open_in_memory().unwrap();
    let backend = crate::backend::BridgeBackend {
        account_id: account.id.clone(),
        imap: config(server.addr.port()),
        ..Default::default()
    };
    sync_once(&account, &backend, &store).unwrap();
    store.set_write_back(&account.id, true).unwrap();
    let thread = store.threads_in_folder(&account.id, "INBOX").unwrap()[0]
        .thread_id
        .clone();
    let label = "Field notes";
    let action = store
        .label_thread(&account.id, &thread, crate::LabelChange::Add(label.into()))
        .unwrap();
    let replay = || replay_outbox(&backend.imap, &account.id, &store, true, false).unwrap();
    assert!(replay().interrupted.is_some());
    assert_eq!(store.undo(&account.id).unwrap().id, action.id);
    {
        let mut state = server.state.lock().unwrap();
        let other = state
            .mailboxes
            .iter()
            .find(|mailbox| mailbox.name == "Labels/Field notes")
            .unwrap()
            .messages[0]
            .raw
            .clone();
        let label = state
            .mailboxes
            .iter_mut()
            .find(|mailbox| mailbox.name == "Labels/Field notes")
            .unwrap();
        label.messages.push(FixtureMessage {
            uid: 20,
            flags: vec!["\\Seen".into()],
            modseq: 7,
            body_form: BodyForm::Literal,
            raw: other,
        });
        label.uidnext = Some(21);
    }
    sync_once(&account, &backend, &store).unwrap();
    assert_eq!(store.list_labels(&account.id).unwrap(), [label]);
    assert!(
        store.thread_messages(&account.id, &thread).unwrap()[0]
            .labels
            .is_empty()
    );

    let report = replay();
    assert_eq!(report.waiting, 0);
    assert_eq!(report.dropped[0].reason, DropReason::NotFound);
    let state = server.state.lock().unwrap();
    let label = state
        .mailboxes
        .iter()
        .find(|mailbox| mailbox.name == "Labels/Field notes")
        .unwrap();
    assert_eq!(
        label
            .messages
            .iter()
            .map(|copy| copy.uid)
            .collect::<Vec<_>>(),
        [1, 20]
    );
    assert!(
        !state
            .commands
            .iter()
            .any(|line| line.contains(" UID EXPUNGE ") || line.contains(" UID STORE "))
    );
}

#[test]
fn bridge_label_removal_resumes_each_copy_after_a_lost_reply() {
    for command in ["STORE", "EXPUNGE"] {
        let mailboxes = vec![
            mailbox("INBOX", "", 7, &[(1, "Alpha")]),
            mailbox("Labels/Review", "", 8, &[(10, "Alpha"), (11, "Alpha")]),
        ];
        let server = TestServer::spawn(state_with(mailboxes));
        {
            let mut writes = server.writes.lock().unwrap();
            writes.uidplus = true;
            writes.lose_reply_to = Some(command);
        }
        let account = super::sync_tests::account("bridge", BackendKind::Bridge);
        let store = Store::open_in_memory().unwrap();
        let backend = crate::backend::BridgeBackend {
            account_id: account.id.clone(),
            imap: config(server.addr.port()),
            ..Default::default()
        };
        sync_once(&account, &backend, &store).unwrap();
        store.set_write_back(&account.id, true).unwrap();
        let thread = &store.folder_threads(&account.id, "INBOX").unwrap()[0].thread_id;
        store
            .label_thread(
                &account.id,
                thread,
                crate::LabelChange::Remove("Review".into()),
            )
            .unwrap();
        let replay = || replay_outbox(&backend.imap, &account.id, &store, true, false).unwrap();
        assert!(replay().interrupted.is_some(), "{command}");
        {
            let state = server.state.lock().unwrap();
            let copies = &state.mailboxes[1].messages;
            if command == "STORE" {
                assert_eq!(copies.len(), 2);
                assert!(
                    copies
                        .iter()
                        .any(|copy| copy.flags.contains(&"\\Deleted".into()))
                );
            } else {
                assert_eq!(copies.len(), 1);
            }
        }
        {
            let mut state = server.state.lock().unwrap();
            let raw = state.mailboxes[0].messages[0].raw.clone();
            state.mailboxes[1].messages.push(FixtureMessage {
                uid: 20,
                flags: vec!["\\Seen".into()],
                modseq: 7,
                body_form: BodyForm::Literal,
                raw,
            });
            state.mailboxes[1].uidnext = Some(21);
        }
        sync_once(&account, &backend, &store).unwrap();
        assert_eq!(replay().waiting, 0, "{command}");
        let rows = store.outbox(&account.id).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.state == OutboxState::Done));
        let state = server.state.lock().unwrap();
        let copies = &state.mailboxes[1].messages;
        assert_eq!(copies.len(), 1);
        assert_eq!(copies[0].uid, 20);
        assert_eq!(copies[0].flags, ["\\Seen"]);
        assert_eq!(state.mailboxes[0].messages[0].flags, ["\\Seen"]);
        for (verb, count) in [(" UID EXPUNGE ", 2), (" UID STORE ", 2)] {
            assert_eq!(
                state
                    .commands
                    .iter()
                    .filter(|cmd| cmd.contains(verb))
                    .count(),
                count
            );
        }
    }
}

/// INBOX with Alpha and Bravo; Trash and Junk named as this server names
/// them, found by SPECIAL-USE.
fn with_trash_and_junk() -> Fixture {
    Fixture::with(
        Store::open_in_memory().unwrap(),
        state_with(vec![
            mailbox("INBOX", "", 7, &[(1, "Alpha"), (2, "Bravo")]),
            mailbox("Deleted Items", "\\Trash", 50, &[]),
            mailbox("Bulk", "\\Junk", 60, &[]),
        ]),
    )
}

#[test]
fn delete_and_spam_of_a_selection_are_server_moves_and_undo_reverses_them() {
    let fx = with_trash_and_junk();
    let both = [fx.thread("INBOX", "Alpha"), fx.thread("INBOX", "Bravo")];
    fx.store
        .delete_threads(&fx.account.id, &both, "INBOX")
        .unwrap();
    let rows = fx.store.outbox(&fx.account.id).unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row.target_folder == "Deleted Items"
        && row.source_mailbox.as_deref() == Some("INBOX")));

    fx.clear_commands();
    assert_eq!(fx.replay().sent, 2);
    let writes = without_tags(&fx.writes());
    assert!(
        writes
            .iter()
            .all(|command| !command.contains("STORE") && !command.contains("EXPUNGE")),
        "{writes:?}"
    );
    assert!(fx.on_server("INBOX").is_empty());
    assert_eq!(fx.on_server("Deleted Items").len(), 2);

    // One undo puts both back, on the server too.
    fx.store.undo(&fx.account.id).unwrap();
    assert_eq!(fx.subjects("INBOX"), vec!["Alpha", "Bravo"]);
    assert_eq!(fx.replay().sent, 2);
    assert_eq!(fx.on_server("INBOX").len(), 2);
    assert!(fx.on_server("Deleted Items").is_empty());
    fx.sync();

    // Spam goes to the server's Junk; from there, not spam goes to INBOX.
    let bravo = fx.thread("INBOX", "Bravo");
    let one = std::slice::from_ref(&bravo);
    fx.store.spam_threads(&fx.account.id, one, "INBOX").unwrap();
    assert_eq!(fx.replay().sent, 1);
    assert_eq!(fx.on_server("Bulk").len(), 1);
    fx.sync();
    assert_eq!(fx.subjects("Bulk"), vec!["Bravo"]);
    let rescued = fx.store.spam_threads(&fx.account.id, one, "Bulk").unwrap();
    assert_eq!(rescued.kind, crate::ActionKind::NotSpam);
    let last = fx.store.outbox(&fx.account.id).unwrap().pop().unwrap();
    assert_eq!(
        (last.source_folder.as_str(), last.target_folder.as_str()),
        ("Bulk", "INBOX")
    );
    assert_eq!(fx.replay().sent, 1);
    assert!(fx.on_server("Bulk").is_empty());
    assert_eq!(fx.on_server("INBOX").len(), 2);
}

#[test]
fn purge_expunges_only_verified_trash_placements_and_undo_skips_purged_mail() {
    for state in ["queued", "settled"] {
        let fx = with_trash_and_junk();
        let alpha = fx.thread("INBOX", "Alpha");
        let bravo = fx.thread("INBOX", "Bravo");
        let batch = fx
            .store
            .delete_threads(&fx.account.id, &[alpha.clone(), bravo], "INBOX")
            .unwrap();
        if state == "settled" {
            assert_eq!(fx.replay().sent, 2);
        }
        let mut before_purge = fx.store.outbox(&fx.account.id).unwrap();

        let purge = fx
            .store
            .purge_threads(&fx.account.id, &[alpha], "Deleted Items")
            .unwrap();
        if state != "settled" {
            before_purge[0].trash_purge_action_id = Some(purge.id);
        }
        let rows = fx.store.outbox(&fx.account.id).unwrap();
        let (previous, purges) = rows.split_at(before_purge.len());
        assert_eq!(previous, before_purge);
        if state == "settled" {
            assert_eq!(purges.len(), 1);
            assert_eq!(
                (purges[0].kind, purges[0].uid),
                (OutboxKind::Expunge, Some(1))
            );
        } else {
            assert!(purges.is_empty(), "{state}");
        }
        assert_eq!(fx.store.undo(&fx.account.id).unwrap().id, batch.id);
        assert_eq!(fx.subjects("INBOX"), vec!["Bravo"], "{state}");
        assert!(fx.subjects("Deleted Items").is_empty(), "{state}");

        fx.clear_commands();
        let report = fx.replay();
        assert_eq!(report.waiting, 0, "{state}: {report:?}");
        if state != "settled" {
            let rows = fx.store.outbox(&fx.account.id).unwrap();
            let expunge = rows
                .iter()
                .find(|row| row.kind == OutboxKind::Expunge)
                .unwrap();
            assert_eq!(
                (expunge.state, expunge.uidvalidity, expunge.uid),
                (OutboxState::Pending, Some(50), Some(1)),
                "{state}"
            );
            assert_eq!(fx.replay().sent, 1, "{state}");
        }
        assert!(
            without_tags(&fx.writes()).contains(&"UID EXPUNGE 1".into()),
            "{state}"
        );
        assert!(fx.on_server("Deleted Items").is_empty(), "{state}");
        fx.sync();
        assert_eq!(fx.subjects("INBOX"), vec!["Bravo"], "{state}");
        assert!(fx.subjects("Deleted Items").is_empty(), "{state}");
    }
}

#[test]
fn queued_moves_can_still_carry_a_purged_message_to_server_trash() {
    let fx = Fixture::with(
        Store::open_in_memory().unwrap(),
        state_with(vec![
            mailbox("INBOX", "", 7, &[(1, "Alpha")]),
            mailbox("Archive", "\\Archive", 30, &[]),
            mailbox("Deleted Items", "\\Trash", 50, &[]),
        ]),
    );
    let alpha = fx.thread("INBOX", "Alpha");
    let one = std::slice::from_ref(&alpha);
    fx.store
        .archive_thread(&fx.account.id, &alpha, "INBOX")
        .unwrap();
    fx.store
        .delete_threads(&fx.account.id, one, "Archive")
        .unwrap();
    fx.store
        .purge_threads(&fx.account.id, one, "Deleted Items")
        .unwrap();
    assert_eq!(fx.replay().sent, 2);
    assert_eq!(fx.replay().sent, 1);
    fx.sync();
    assert!(fx.on_server("INBOX").is_empty());
    assert!(fx.on_server("Archive").is_empty());
    assert!(fx.on_server("Deleted Items").is_empty());
    assert!(fx.subjects("Deleted Items").is_empty());
}

const SERVER_TRASH: &str = "Deleted Items";

fn with_trash_copies(role: &str, folder: &str) -> Fixture {
    let mut trash = mailbox(folder, role, 50, &[(11, "Alpha"), (12, "Bravo")]);
    let alpha = raw_message(
        "alpha@x",
        None,
        "Alpha",
        "Ann <ann@x>",
        "Alpha body",
        "Bcc: hidden@example.test\r\n",
    );
    trash.messages[0].raw = alpha.clone();
    let mut folders = vec![mailbox("INBOX", "", 7, &[]), trash];
    if folder != "Trash" {
        let mut ordinary = mailbox("Trash", "", 60, &[(11, "Alpha")]);
        ordinary.messages[0].raw = alpha;
        folders.push(ordinary);
    }
    Fixture::with(Store::open_in_memory().unwrap(), state_with(folders))
}

fn purge_from_server_trash(fx: &Fixture, subject: &str) {
    let thread = fx.thread(SERVER_TRASH, subject);
    fx.store
        .purge_threads(&fx.account.id, &[thread], SERVER_TRASH)
        .unwrap();
}

#[test]
fn purge_expunges_only_the_recorded_trash_uid_and_leaves_no_undo_copy() {
    let fx = with_trash_copies("\\Trash", SERVER_TRASH);
    let account = &fx.account.id;
    let alpha = fx.thread(SERVER_TRASH, "Alpha");
    fx.store.set_write_back(account, false).unwrap();
    fx.store
        .label_thread(account, &alpha, crate::LabelChange::Add("work".into()))
        .unwrap();
    let saved: (String, String) = fx
        .store
        .connection()
        .query_row(
            "SELECT body_text, bcc_line FROM local_action_messages",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert!(saved.0.contains("Alpha body"));
    assert!(saved.1.contains("hidden@example.test"));
    fx.store.set_write_back(account, true).unwrap();
    {
        let mut state = fx.server.state.lock().unwrap();
        state.mailboxes[1].messages[1]
            .flags
            .push("\\Deleted".into());
    }

    purge_from_server_trash(&fx, "Alpha");
    let rows = fx.store.outbox(account).unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.kind, OutboxKind::Expunge);
    assert_eq!((row.uidvalidity, row.uid), (Some(50), Some(11)));
    assert_eq!(row.source_mailbox.as_deref(), Some(SERVER_TRASH));
    fx.clear_commands();

    assert_eq!(fx.replay().sent, 1);
    let commands = without_tags(&fx.commands());
    let fetch = commands
        .iter()
        .position(|command| command == "UID FETCH 11 (UID FLAGS)")
        .unwrap();
    assert_eq!(
        commands[fetch + 1],
        "UID STORE 11 +FLAGS.SILENT (\\Deleted)"
    );
    assert_eq!(
        without_tags(&fx.writes()),
        [
            r#"SELECT "Deleted Items""#,
            "UID STORE 11 +FLAGS.SILENT (\\Deleted)",
            "UID EXPUNGE 11",
        ]
    );
    assert_eq!(fx.on_server(SERVER_TRASH), [(12, "Bravo".into())]);
    assert!(fx.flags(SERVER_TRASH, 12).contains(&"\\Deleted".into()));
    assert_eq!(fx.on_server("Trash"), [(11, "Alpha".into())]);
    assert_eq!(
        fx.store.outbox(account).unwrap()[0].state,
        OutboxState::Done
    );
    let (copies, snapshots): (i64, i64) = fx
        .store
        .connection()
        .query_row(
            "SELECT (SELECT COUNT(*) FROM message_copies WHERE uidvalidity = 50 AND uid = 11),
                    (SELECT COUNT(*) FROM local_action_messages)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((copies, snapshots), (0, 0));
    assert!(fx.store.undo(account).is_err());
    fx.sync();
    assert_eq!(fx.subjects(SERVER_TRASH), ["Bravo"]);
    assert_eq!(fx.subjects("Trash"), ["Alpha"]);
}

#[test]
fn purge_keeps_server_copies_when_write_back_is_off_or_trash_is_inferred() {
    for (role, folder, enabled) in [("\\Trash", SERVER_TRASH, false), ("", "Trash", true)] {
        let fx = with_trash_copies(role, folder);
        let account = &fx.account.id;
        fx.store.set_write_back(account, enabled).unwrap();
        assert!(!fx.store.trash_expunge_available(account).unwrap());
        fx.store
            .purge_scoped_threads(account, &[(fx.thread(folder, "Alpha"), folder.into())])
            .unwrap();
        assert_eq!(fx.subjects(folder), ["Bravo"]);
        assert!(fx.store.outbox(account).unwrap().is_empty());
        fx.clear_commands();
        assert_eq!(fx.replay(), Default::default());
        assert!(fx.commands().is_empty());
        assert_eq!(fx.on_server(folder).len(), 2);
    }
}

#[test]
fn purge_rejects_a_local_only_confirmation_if_server_deletion_becomes_available() {
    let fx = with_trash_copies("\\Trash", SERVER_TRASH);
    let account = &fx.account.id;
    let thread = fx.thread(SERVER_TRASH, "Alpha");
    let error = fx
        .store
        .purge_confirmed_threads(account, std::slice::from_ref(&thread), SERVER_TRASH, false)
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Server deletion availability changed. Confirm again"
    );
    assert!(fx.store.outbox(account).unwrap().is_empty());
    assert_eq!(fx.subjects(SERVER_TRASH), ["Alpha", "Bravo"]);
    fx.store
        .purge_confirmed_scoped_threads(account, &[(thread, SERVER_TRASH.into())], true)
        .unwrap();
    assert_eq!(fx.replay().sent, 1);
}

#[test]
fn a_pending_move_cannot_expunge_after_a_local_only_purge() {
    let fx = with_trash_and_junk();
    let account = &fx.account.id;
    let alpha = [fx.thread("INBOX", "Alpha")];
    fx.store.delete_threads(account, &alpha, "INBOX").unwrap();
    fx.server.writes.lock().unwrap().uidplus = false;
    fx.sync();
    fx.store
        .purge_confirmed_threads(account, &alpha, SERVER_TRASH, false)
        .unwrap();

    fx.server.writes.lock().unwrap().uidplus = true;
    let report = fx.replay_as_window();
    assert_eq!(report.sent, 1);
    assert_eq!(report.dropped[0].reason, DropReason::ServerCopyKept);
    assert_eq!(fx.replay_as_window(), Default::default());
    assert_eq!(fx.on_server(SERVER_TRASH), [(1, "Alpha".into())]);
}

#[test]
fn purge_without_uidplus_stays_local_and_reports_it_once() {
    let fx = with_trash_copies("\\Trash", SERVER_TRASH);
    fx.server.writes.lock().unwrap().uidplus = false;
    assert!(fx.store.trash_expunge_available(&fx.account.id).unwrap());
    fx.clear_commands();
    purge_from_server_trash(&fx, "Alpha");
    let report = fx.replay_as_window();
    assert_eq!((report.sent, report.waiting), (0, 0));
    assert_eq!(report.dropped.len(), 1);
    assert_eq!(report.dropped[0].reason, DropReason::NoUidPlus);
    assert!(!fx.store.trash_expunge_available(&fx.account.id).unwrap());
    purge_from_server_trash(&fx, "Bravo");
    assert_eq!(fx.replay_as_window(), Default::default());
    assert!(fx.writes().is_empty());
    assert!(fx.subjects(SERVER_TRASH).is_empty());
    assert_eq!(fx.on_server(SERVER_TRASH).len(), 2);
    fx.server.writes.lock().unwrap().uidplus = true;
    fx.sync();
    assert!(fx.store.trash_expunge_available(&fx.account.id).unwrap());
}

#[test]
fn trash_cleanup_does_not_keep_a_capability_notice() {
    let fx = with_trash_copies("\\Trash", SERVER_TRASH);
    let account = &fx.account.id;
    purge_from_server_trash(&fx, "Alpha");
    fx.server.writes.lock().unwrap().lose_before_expunge = true;
    assert!(fx.replay().interrupted.is_some());
    assert!(fx.flags(SERVER_TRASH, 11).contains(&"\\Deleted".into()));

    fx.server.writes.lock().unwrap().uidplus = false;
    fx.make_due();
    let report = fx.replay_as_window();
    assert_eq!(report.dropped.len(), 1);
    assert_eq!(report.dropped[0].reason, DropReason::NoUidPlus);
    assert!(!fx.flags(SERVER_TRASH, 11).contains(&"\\Deleted".into()));
    assert_eq!(fx.on_server(SERVER_TRASH).len(), 2);
    assert_eq!(
        fx.store.write_back_status(account, true).unwrap(),
        Default::default()
    );
}

#[test]
fn purge_retries_a_refusal_but_drops_the_uid_after_a_folder_reset() {
    let fx = with_trash_copies("\\Trash", SERVER_TRASH);
    purge_from_server_trash(&fx, "Alpha");
    fx.server.writes.lock().unwrap().refuse_store_uid = Some(11);
    let report = fx.replay();
    assert_eq!((report.sent, report.waiting), (0, 1));
    let row = &fx.store.outbox(&fx.account.id).unwrap()[0];
    assert_eq!((row.state, row.attempts), (OutboxState::Pending, 1));
    assert!(row.retry_unix > 0);
    assert!(!fx.flags(SERVER_TRASH, 11).contains(&"\\Deleted".into()));

    fx.server.state.lock().unwrap().mailboxes[1].uidvalidity += 1;
    fx.server.writes.lock().unwrap().refuse_store_uid = None;
    fx.make_due();
    fx.clear_commands();
    let report = fx.replay();
    assert_eq!((report.sent, report.waiting), (0, 0));
    assert_eq!(report.dropped[0].reason, DropReason::FolderReset);
    assert_eq!(without_tags(&fx.writes()), [r#"SELECT "Deleted Items""#]);
    assert_eq!(fx.on_server(SERVER_TRASH).len(), 2);
}

#[test]
fn purge_recovers_lost_store_and_expunge_replies_without_spending_retries() {
    for verb in ["STORE", "EXPUNGE"] {
        let fx = with_trash_copies("\\Trash", SERVER_TRASH);
        purge_from_server_trash(&fx, "Alpha");
        fx.server.writes.lock().unwrap().lose_reply_to = Some(verb);
        let report = fx.replay();
        assert!(report.interrupted.is_some(), "{verb}");
        assert_eq!((report.sent, report.waiting), (0, 1), "{verb}");
        assert_eq!(
            fx.on_server(SERVER_TRASH).len(),
            if verb == "STORE" { 2 } else { 1 }
        );
        if verb == "STORE" {
            assert!(fx.flags(SERVER_TRASH, 11).contains(&"\\Deleted".into()));
        } else {
            // Some servers refuse STORE once the UID is gone.
            fx.server.writes.lock().unwrap().refuse_store_uid = Some(11);
        }
        let row = &fx.store.outbox(&fx.account.id).unwrap()[0];
        assert!(row.sent);
        assert_eq!((row.attempts, row.retry_unix), (0, 0));
        assert_eq!(fx.replay().sent, 1, "{verb}");
        assert_eq!(fx.on_server(SERVER_TRASH), [(12, "Bravo".into())], "{verb}");
    }
}

#[test]
fn purge_waits_for_a_complete_flags_fetch_before_storing_deleted() {
    for failure in ["refused", "missing flags", "disconnected"] {
        let fx = with_trash_copies("\\Trash", SERVER_TRASH);
        purge_from_server_trash(&fx, "Alpha");
        {
            let mut writes = fx.server.writes.lock().unwrap();
            writes.refuse_fetch_flags = failure == "refused";
            writes.omit_fetch_flags = failure == "missing flags";
            writes.lose_reply_to = (failure == "disconnected").then_some("FETCH");
        }
        fx.clear_commands();
        let report = fx.replay();
        assert_eq!((report.sent, report.waiting), (0, 1), "{failure}");
        assert_eq!(without_tags(&fx.writes()), [r#"SELECT "Deleted Items""#]);
        let row = fx.store.outbox(&fx.account.id).unwrap().pop().unwrap();
        assert_eq!((row.sent, row.flag_base), (false, None));
        {
            let mut writes = fx.server.writes.lock().unwrap();
            writes.refuse_fetch_flags = false;
            writes.omit_fetch_flags = false;
        }
        fx.make_due();
        assert_eq!(fx.replay().sent, 1, "{failure}");
    }
}

#[test]
fn purge_recovers_a_crash_after_recording_sent_but_before_store_applies() {
    let fx = with_trash_copies("\\Trash", SERVER_TRASH);
    let account = &fx.account.id;
    purge_from_server_trash(&fx, "Alpha");
    fx.server.writes.lock().unwrap().lose_before_store = true;
    assert!(fx.replay().interrupted.is_some());
    let row = fx.store.outbox(account).unwrap().pop().unwrap();
    assert_eq!((row.sent, row.flag_base), (true, Some(false)));
    assert!(!fx.flags(SERVER_TRASH, 11).contains(&"\\Deleted".into()));

    fx.store.set_write_back(account, false).unwrap();
    fx.clear_commands();
    assert_eq!(
        fx.replay_as_window().dropped[0].reason,
        DropReason::ServerCopyKept
    );
    assert_eq!(fx.on_server(SERVER_TRASH).len(), 2);
    assert_eq!(
        without_tags(&fx.writes()),
        [
            r#"SELECT "Deleted Items""#,
            "UID STORE 11 -FLAGS.SILENT (\\Deleted)",
        ]
    );
}

#[test]
fn canceling_a_purge_preserves_a_delete_mark_seen_in_the_flags_fetch() {
    let fx = with_trash_copies("\\Trash", SERVER_TRASH);
    fx.server.state.lock().unwrap().mailboxes[1].messages[0]
        .flags
        .push("\\Deleted".into());
    purge_from_server_trash(&fx, "Alpha");
    fx.server.writes.lock().unwrap().lose_before_expunge = true;
    assert!(fx.replay().interrupted.is_some());
    let row = fx.store.outbox(&fx.account.id).unwrap().pop().unwrap();
    assert_eq!((row.sent, row.flag_base), (true, Some(true)));
    fx.store.set_write_back(&fx.account.id, false).unwrap();
    fx.clear_commands();
    assert_eq!(
        fx.replay_as_window().dropped[0].reason,
        DropReason::ServerCopyKept
    );
    assert_eq!(without_tags(&fx.writes()), [r#"SELECT "Deleted Items""#]);
    assert!(fx.flags(SERVER_TRASH, 11).contains(&"\\Deleted".into()));
    assert_eq!(fx.replay_as_window(), Default::default());
}

#[test]
fn purge_rechecks_write_back_before_both_mutating_commands() {
    for disable_on in [1, 2] {
        let fx = with_trash_copies("\\Trash", SERVER_TRASH);
        let account = &fx.account.id;
        purge_from_server_trash(&fx, "Alpha");
        fx.clear_commands();
        let commands = std::cell::Cell::new(0);
        let report = super::write_back::replay_with(
            &fx.backend.config,
            account,
            &fx.store,
            true,
            true,
            &|| {
                commands.set(commands.get() + 1);
                if commands.get() == disable_on {
                    fx.store.set_write_back(account, false).unwrap();
                    fx.store.set_write_back(account, true).unwrap();
                }
            },
        )
        .unwrap();
        assert_eq!(report.sent, 0);
        let writes = without_tags(&fx.writes());
        if disable_on == 1 {
            assert_eq!(writes, [r#"SELECT "Deleted Items""#]);
        } else {
            assert_eq!(
                writes,
                [
                    r#"SELECT "Deleted Items""#,
                    "UID STORE 11 +FLAGS.SILENT (\\Deleted)",
                    "UID STORE 11 -FLAGS.SILENT (\\Deleted)"
                ]
            );
            let commands = without_tags(&fx.commands());
            let cleanup = commands
                .iter()
                .position(|command| command == &writes[2])
                .unwrap();
            let logout = commands
                .iter()
                .position(|command| command == "LOGOUT")
                .unwrap();
            assert!(cleanup < logout);
        }
        assert!(!fx.flags(SERVER_TRASH, 11).contains(&"\\Deleted".into()));
        assert_eq!(fx.on_server(SERVER_TRASH).len(), 2);
        assert_eq!(
            fx.replay_as_window().dropped[0].reason,
            DropReason::ServerCopyKept
        );
        let status = fx.store.write_back_status(account, true).unwrap();
        assert_eq!(status.notices.len(), usize::from(disable_on == 2));
        assert_eq!(fx.replay_as_window(), Default::default());
    }
}

#[test]
fn purge_with_lost_expunge_reply_only_cleans_up_when_write_back_is_off() {
    for expunged in [false, true] {
        let fx = with_trash_copies("\\Trash", SERVER_TRASH);
        let account = &fx.account.id;
        fx.server.state.lock().unwrap().mailboxes[1].messages[1]
            .flags
            .push("\\Deleted".into());
        purge_from_server_trash(&fx, "Alpha");
        {
            let mut writes = fx.server.writes.lock().unwrap();
            if expunged {
                writes.lose_reply_to = Some("EXPUNGE");
            } else {
                writes.lose_before_expunge = true;
            }
        }
        assert!(fx.replay().interrupted.is_some());
        assert_eq!(
            fx.flags(SERVER_TRASH, 11).contains(&"\\Deleted".into()),
            !expunged
        );

        fx.store.set_write_back(account, false).unwrap();
        if expunged {
            // This config still permits cleanup only if another process
            // re-enables write-back and queues a write.
            fx.store.set_write_back(account, true).unwrap();
            purge_from_server_trash(&fx, "Bravo");
        }
        let mut config = fx.account_config();
        config.write_back = false;
        fx.server.writes.lock().unwrap().uidplus = false;
        fx.clear_commands();
        let report = config.replay_outbox(&fx.store).unwrap();
        assert_eq!(report.waiting, 0);
        if expunged {
            assert!(report.dropped.is_empty());
        } else {
            assert_eq!(report.dropped[0].reason, DropReason::ServerCopyKept);
            assert!(!fx.flags(SERVER_TRASH, 11).contains(&"\\Deleted".into()));
        }
        assert_eq!(
            fx.on_server(SERVER_TRASH).len(),
            if expunged { 1 } else { 2 }
        );
        assert!(fx.flags(SERVER_TRASH, 12).contains(&"\\Deleted".into()));
        let mut writes = vec![r#"SELECT "Deleted Items""#];
        if !expunged {
            writes.push("UID STORE 11 -FLAGS.SILENT (\\Deleted)");
        }
        assert_eq!(without_tags(&fx.writes()), writes);
        assert_eq!(config.replay_outbox(&fx.store).unwrap(), Default::default());
    }
}

#[test]
fn purge_cleanup_stays_pending_if_the_server_refuses_to_clear_the_flag() {
    let fx = with_trash_copies("\\Trash", SERVER_TRASH);
    purge_from_server_trash(&fx, "Alpha");
    fx.server.writes.lock().unwrap().lose_before_expunge = true;
    assert!(fx.replay().interrupted.is_some());
    fx.store.set_write_back(&fx.account.id, false).unwrap();
    let mut config = fx.account_config();
    config.write_back = false;

    fx.server.writes.lock().unwrap().refuse_store_uid = Some(11);
    fx.clear_commands();
    let report = config.replay_outbox(&fx.store).unwrap();
    assert!(report.interrupted.is_none());
    assert_eq!(report.waiting, 1);
    assert!(report.dropped.is_empty());
    assert!(!without_tags(&fx.commands()).contains(&"LOGOUT".into()));
    assert!(fx.flags(SERVER_TRASH, 11).contains(&"\\Deleted".into()));

    fx.server.writes.lock().unwrap().refuse_store_uid = None;
    fx.make_due();
    assert_eq!(
        config.replay_outbox(&fx.store).unwrap().dropped[0].reason,
        DropReason::ServerCopyKept
    );
    assert!(!fx.flags(SERVER_TRASH, 11).contains(&"\\Deleted".into()));
}

#[test]
fn purge_cleanup_does_not_unflag_reused_uids_after_a_folder_reset() {
    let fx = with_trash_copies("\\Trash", SERVER_TRASH);
    purge_from_server_trash(&fx, "Alpha");
    fx.server.writes.lock().unwrap().lose_reply_to = Some("STORE");
    assert!(fx.replay().interrupted.is_some());
    fx.store.set_write_back(&fx.account.id, false).unwrap();
    fx.server.state.lock().unwrap().mailboxes[1].uidvalidity += 1;
    fx.clear_commands();
    let mut config = fx.account_config();
    config.write_back = false;
    assert_eq!(
        config.replay_outbox(&fx.store).unwrap().dropped[0].reason,
        DropReason::FolderReset
    );
    assert_eq!(without_tags(&fx.writes()), [r#"SELECT "Deleted Items""#]);
    assert!(fx.flags(SERVER_TRASH, 11).contains(&"\\Deleted".into()));
    assert_eq!(config.replay_outbox(&fx.store).unwrap(), Default::default());
}

#[test]
fn purge_unflags_after_each_expunge_refusal_including_the_last() {
    let fx = with_trash_copies("\\Trash", SERVER_TRASH);
    purge_from_server_trash(&fx, "Alpha");
    fx.server.writes.lock().unwrap().refuse_expunge = true;
    fx.server.state.lock().unwrap().mailboxes[1].messages[1]
        .flags
        .push("\\Deleted".into());
    let max_attempts = super::write_back::MAX_ATTEMPTS;
    for attempt in 1..=max_attempts {
        fx.make_due();
        fx.clear_commands();
        let report = fx.replay();
        assert_eq!(report.sent, 0);
        assert_eq!(
            without_tags(&fx.writes()),
            [
                r#"SELECT "Deleted Items""#,
                "UID STORE 11 +FLAGS.SILENT (\\Deleted)",
                "UID EXPUNGE 11",
                "UID STORE 11 -FLAGS.SILENT (\\Deleted)"
            ]
        );
        assert!(!fx.flags(SERVER_TRASH, 11).contains(&"\\Deleted".into()));
        assert!(fx.flags(SERVER_TRASH, 12).contains(&"\\Deleted".into()));
        let row = &fx.store.outbox(&fx.account.id).unwrap()[0];
        assert_eq!(row.attempts, attempt);
        assert!(!row.sent);
        if attempt < max_attempts {
            assert_eq!(row.state, OutboxState::Pending);
            assert!(row.retry_unix > crate::outbox::now_unix());
            assert_eq!(report.waiting, 1);
        } else {
            assert_eq!(row.state, OutboxState::Dropped);
            assert_eq!(report.dropped[0].reason, DropReason::ServerCopyKept);
            assert_eq!(report.waiting, 0);
        }
    }
}

#[test]
fn purge_leaves_a_preexisting_delete_mark_through_the_expunge_retry_budget() {
    let fx = with_trash_copies("\\Trash", SERVER_TRASH);
    fx.server.writes.lock().unwrap().refuse_expunge = true;
    fx.server.state.lock().unwrap().mailboxes[1].messages[0]
        .flags
        .push("\\Deleted".into());
    purge_from_server_trash(&fx, "Alpha");
    for attempt in 1..=super::write_back::MAX_ATTEMPTS {
        fx.make_due();
        fx.clear_commands();
        let report = fx.replay_as_window();
        assert_eq!(report.sent, 0);
        assert_eq!(
            without_tags(&fx.writes()),
            [r#"SELECT "Deleted Items""#, "UID EXPUNGE 11"]
        );
        assert!(fx.flags(SERVER_TRASH, 11).contains(&"\\Deleted".into()));
        let row = fx.store.outbox(&fx.account.id).unwrap().pop().unwrap();
        assert_eq!(row.attempts, attempt);
        if attempt == super::write_back::MAX_ATTEMPTS {
            assert_eq!(report.dropped[0].reason, DropReason::ServerCopyKept);
        } else {
            assert_eq!(report.waiting, 1);
        }
    }
    assert_eq!(fx.replay_as_window(), Default::default());
}

#[test]
fn purge_cleanup_refusal_or_disconnect_does_not_stall_a_move() {
    for failure in ["select", "store", "disconnect"] {
        let fx = Fixture::with(
            Store::open_in_memory().unwrap(),
            state_with(vec![
                mailbox("INBOX", "", 7, &[(1, "Delta")]),
                mailbox(SERVER_TRASH, "\\Trash", 50, &[(11, "Alpha")]),
                mailbox("Archive", "\\Archive", 30, &[]),
            ]),
        );
        let account = &fx.account.id;
        purge_from_server_trash(&fx, "Alpha");
        fx.server.writes.lock().unwrap().lose_before_expunge = true;
        assert!(fx.replay().interrupted.is_some());
        fx.store.set_write_back(account, false).unwrap();
        fx.store.set_write_back(account, true).unwrap();
        fx.store
            .archive_thread(account, &fx.thread("INBOX", "Delta"), "INBOX")
            .unwrap();
        {
            let mut writes = fx.server.writes.lock().unwrap();
            writes.refuse_select_mailbox = (failure == "select").then(|| SERVER_TRASH.into());
            writes.refuse_store_uid = (failure == "store").then_some(11);
            writes.lose_before_store = failure == "disconnect";
        }
        let report = fx.replay_as_window();
        assert_eq!((report.sent, report.waiting), (1, 1), "{failure}");
        assert!(report.dropped.is_empty());
        assert_eq!(fx.on_server("Archive"), [(1, "Delta".into())]);
        assert_eq!(fx.store.outbox(account).unwrap()[0].attempts, 1);
        if failure == "disconnect" {
            fx.make_due();
            assert_eq!(
                fx.replay_as_window().dropped[0].reason,
                DropReason::ServerCopyKept
            );
            assert!(!fx.flags(SERVER_TRASH, 11).contains(&"\\Deleted".into()));
            continue;
        }
        for attempt in 2..=super::write_back::MAX_ATTEMPTS {
            fx.make_due();
            let report = fx.replay_as_window();
            let row = &fx.store.outbox(account).unwrap()[0];
            assert_eq!(row.attempts, attempt, "{failure}");
            if attempt == super::write_back::MAX_ATTEMPTS {
                assert_eq!(row.state, OutboxState::Dropped);
                assert_eq!(report.dropped[0].reason, DropReason::TrashMarkNotCleared);
            } else {
                assert_eq!(report.waiting, 1);
            }
        }
        assert_eq!(fx.replay_as_window(), Default::default());
    }
}

#[test]
fn replay_never_expunges_in_a_mailbox_other_than_confirmed_trash() {
    let fx = with_trash_copies("\\Trash", SERVER_TRASH);
    purge_from_server_trash(&fx, "Alpha");
    fx.store
        .connection()
        .execute(
            "UPDATE server_outbox SET source_mailbox = 'Trash', uidvalidity = 60",
            [],
        )
        .unwrap();
    fx.clear_commands();
    assert_eq!(fx.replay().dropped[0].reason, DropReason::ServerCopyKept);
    assert!(fx.writes().is_empty());
    assert_eq!(fx.on_server("Trash"), [(11, "Alpha".into())]);
}

#[test]
fn disabling_write_back_leaves_a_purged_move_as_a_move() {
    let fx = with_trash_and_junk();
    let account = &fx.account.id;
    let alpha = [fx.thread("INBOX", "Alpha")];
    fx.store.delete_threads(account, &alpha, "INBOX").unwrap();
    fx.store
        .purge_threads(account, &alpha, SERVER_TRASH)
        .unwrap();
    fx.store.set_write_back(account, false).unwrap();
    let row = fx.store.outbox(account).unwrap().pop().unwrap();
    assert_eq!(
        (row.kind, row.state),
        (OutboxKind::Move, OutboxState::Abandoned)
    );
    assert_eq!(row.source_mailbox.as_deref(), Some("INBOX"));
    fx.store.set_write_back(account, true).unwrap();
    fx.clear_commands();
    assert_eq!(
        fx.replay_as_window().dropped[0].reason,
        DropReason::ServerCopyKept
    );
    assert!(fx.commands().is_empty());
    assert_eq!(fx.on_server("INBOX").len(), 2);
}

#[test]
fn a_purged_move_reports_a_possible_trash_copy_only_if_the_move_may_have_landed() {
    for landed in [false, true] {
        let fx = with_trash_and_junk();
        let account = &fx.account.id;
        let alpha = [fx.thread("INBOX", "Alpha")];
        fx.store.delete_threads(account, &alpha, "INBOX").unwrap();
        fx.store
            .purge_threads(account, &alpha, SERVER_TRASH)
            .unwrap();
        {
            let mut writes = fx.server.writes.lock().unwrap();
            writes.lose_reply_to = landed.then_some("MOVE");
            writes.lose_before_move = !landed;
        }
        assert!(fx.replay().interrupted.is_some());
        if !landed {
            // A different copy with the same header has no proven link
            // to the user's MOVE and must never become a purge target.
            fx.deliver(
                SERVER_TRASH,
                1,
                raw_with_message_id("Message-ID: <alpha@x>\r\n", "New"),
            );
        }
        for _ in 1..super::write_back::MAX_ATTEMPTS {
            fx.make_due();
            assert_eq!(fx.replay().waiting, 1);
        }
        fx.make_due();
        let dropped = fx.replay_as_window().dropped;
        assert_eq!(dropped.len(), 1);
        if landed {
            assert_eq!(dropped[0].kind, OutboxKind::Expunge);
            assert_eq!(dropped[0].reason, DropReason::TrashCopyUnconfirmed);
            assert_eq!(fx.on_server(SERVER_TRASH), [(1, "Alpha".into())]);
        } else {
            assert_eq!(dropped[0].kind, OutboxKind::Move);
            assert!(matches!(
                dropped[0].reason,
                DropReason::MoveRestored | DropReason::UnconfirmedMove
            ));
            assert_eq!(fx.on_server(SERVER_TRASH), [(1, "New".into())]);
        }
        assert_eq!(fx.replay_as_window(), Default::default());
        assert!(
            !fx.commands()
                .iter()
                .any(|line| { line.contains(" UID STORE ") || line.contains(" UID EXPUNGE ") })
        );
    }
}

#[test]
fn purge_after_a_pending_move_reports_when_the_server_keeps_the_copy() {
    for (role, folder, uidplus) in [("", "Trash", true), ("\\Trash", SERVER_TRASH, false)] {
        let fx = Fixture::with(
            Store::open_in_memory().unwrap(),
            state_with(vec![
                mailbox("INBOX", "", 7, &[(1, "Alpha")]),
                mailbox(folder, role, 50, &[]),
            ]),
        );
        let thread = fx.thread("INBOX", "Alpha");
        let one = std::slice::from_ref(&thread);
        fx.store
            .delete_threads(&fx.account.id, one, "INBOX")
            .unwrap();
        fx.store.purge_threads(&fx.account.id, one, folder).unwrap();
        fx.server.writes.lock().unwrap().uidplus = uidplus;
        fx.clear_commands();
        let report = fx.replay_as_window();
        assert_eq!((report.sent, report.waiting), (1, 0));
        assert_eq!(report.dropped[0].reason, DropReason::ServerCopyKept);
        assert_eq!(fx.replay_as_window(), Default::default());
        assert_eq!(fx.on_server(folder), [(1, "Alpha".into())]);
        assert!(
            fx.writes()
                .iter()
                .all(|command| !command.contains("STORE") && !command.contains("EXPUNGE"))
        );
    }
}

#[test]
fn delete_and_spam_queue_nothing_with_write_back_off() {
    let fx = with_trash_and_junk();
    fx.store.set_write_back(&fx.account.id, false).unwrap();
    let alpha = fx.thread("INBOX", "Alpha");
    let bravo = fx.thread("INBOX", "Bravo");
    fx.store
        .delete_threads(&fx.account.id, std::slice::from_ref(&alpha), "INBOX")
        .unwrap();
    fx.store
        .spam_threads(&fx.account.id, std::slice::from_ref(&bravo), "INBOX")
        .unwrap();
    fx.store
        .purge_threads(
            &fx.account.id,
            std::slice::from_ref(&alpha),
            "Deleted Items",
        )
        .unwrap();
    assert!(fx.store.outbox(&fx.account.id).unwrap().is_empty());
    assert_eq!(fx.subjects("Bulk"), vec!["Bravo"]);
    fx.clear_commands();
    assert_eq!(fx.replay(), Default::default());
    assert!(fx.commands().is_empty());
}

#[test]
fn sync_passes_still_send_no_writes() {
    let fx = Fixture::new();
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store
        .archive_thread(&fx.account.id, &alpha, "INBOX")
        .unwrap();
    fx.clear_commands();
    fx.sync();
    assert!(fx.writes().is_empty(), "{:?}", fx.writes());
}

#[test]
fn undo_while_a_move_is_on_the_wire_queues_the_reverse() {
    let fx = Fixture::new();
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store
        .archive_thread(&fx.account.id, &alpha, "INBOX")
        .unwrap();
    let sending = fx.store.outbox(&fx.account.id).unwrap().remove(0);

    // Undo lands after replay read the row but before the server answered.
    fx.store.undo(&fx.account.id).unwrap();
    assert!(fx.store.outbox(&fx.account.id).unwrap().is_empty());
    crate::outbox::settle(
        &fx.store,
        &fx.account.id,
        &sending,
        Some(("INBOX", 7, 1)),
        Some("Archive"),
        crate::outbox::Outcome::Done {
            placed: (30, 1),
            uidplus: true,
        },
    )
    .unwrap();

    let rows = fx.store.outbox(&fx.account.id).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (rows[0].state, rows[0].action_id),
        (OutboxState::Done, None)
    );
    let reverse = &rows[1];
    assert_eq!(reverse.state, OutboxState::Pending);
    assert_eq!(reverse.source_mailbox.as_deref(), Some("Archive"));
    assert_eq!((reverse.uidvalidity, reverse.uid), (Some(30), Some(1)));
    assert_eq!(reverse.target_mailbox.as_deref(), Some("INBOX"));
}

#[test]
fn losing_a_move_reply_keeps_the_server_copy_and_reports_unconfirmed_undo() {
    for undo_early in [false, true] {
        let fx = move_with_lost_reply();
        let account = &fx.account.id;
        if undo_early {
            fx.store.undo(account).unwrap();
        }
        fx.sync();
        assert!(fx.copy_recorded("Archive", 1));
        fx.clear_commands();
        let mut dropped = fx.replay_until_dropped();
        if !undo_early {
            fx.store.undo(account).unwrap();
        }
        dropped.extend(fx.replay_as_window().dropped);
        assert_eq!(
            dropped.iter().map(|drop| drop.reason).collect::<Vec<_>>(),
            [DropReason::MoveSourceGone, DropReason::UnconfirmedReverse],
        );
        assert!(
            !fx.commands()
                .iter()
                .any(|command| command.contains(" UID MOVE "))
        );
        assert_eq!(fx.on_server("Archive"), [(1, "Bravo".into())]);
        assert_eq!(fx.on_server("INBOX"), [(1, "Alpha".into())]);
    }
}

#[test]
fn a_move_whose_message_is_in_neither_folder_waits() {
    let fx = Fixture::new();
    let bravo = fx.thread("INBOX", "Bravo");
    fx.store
        .archive_thread(&fx.account.id, &bravo, "INBOX")
        .unwrap();
    // Another client deleted the message: the move finds nothing, and
    // nothing is in Archive either.
    fx.server.state.lock().unwrap().mailboxes[0]
        .messages
        .retain(|message| message.uid != 2);
    let report = fx.replay();
    assert_eq!((report.sent, report.waiting), (0, 1));
    let row = &fx.store.outbox(&fx.account.id).unwrap()[0];
    assert_eq!((row.state, row.attempts), (OutboxState::Pending, 1));
}

fn unapplied_move() -> Fixture {
    let fx = Fixture::new();
    let bravo = fx.thread("INBOX", "Bravo");
    fx.store
        .archive_thread(&fx.account.id, &bravo, "INBOX")
        .unwrap();
    fx.server.writes.lock().unwrap().lose_before_move = true;
    assert!(fx.replay().interrupted.is_some());
    assert!(fx.store.outbox(&fx.account.id).unwrap()[0].sent);
    assert!(fx.on_server("Archive").is_empty());
    assert_eq!(fx.on_server("INBOX").len(), 2);
    fx.clear_commands();
    fx
}

#[test]
fn an_unapplied_move_retries_from_a_live_source_and_unchanged_target() {
    let fx = unapplied_move();
    assert_eq!(fx.replay().waiting, 1);
    let row = &fx.store.outbox(&fx.account.id).unwrap()[0];
    assert_eq!(
        (row.state, row.sent, row.attempts),
        (OutboxState::Pending, false, 1)
    );
    let commands = without_tags(&fx.commands());
    assert!(
        commands.contains(&"UID FETCH 2 (UID FLAGS)".into()),
        "{commands:?}"
    );
    assert!(
        !commands
            .iter()
            .any(|command| command.starts_with("UID MOVE"))
    );

    fx.make_due();
    assert_eq!(fx.replay().sent, 1);
    assert_eq!(fx.on_server("INBOX"), [(1, "Alpha".into())]);
    assert_eq!(fx.on_server("Archive"), [(1, "Bravo".into())]);
}

#[test]
fn a_final_proof_of_absence_restores_the_source_after_a_lost_reply() {
    let fx = unapplied_move();
    fx.store
        .connection()
        .execute(
            "UPDATE server_outbox SET attempts = ?1 WHERE kind = 'move'",
            [super::write_back::MAX_ATTEMPTS - 1],
        )
        .unwrap();

    let report = fx.replay_as_window();
    assert_eq!(report.dropped[0].reason, DropReason::MoveRestored);
    assert_eq!(fx.subjects("INBOX"), ["Alpha", "Bravo"]);
    assert!(fx.subjects("Archive").is_empty());
    assert!(!fx.store.outbox(&fx.account.id).unwrap()[0].sent);
    assert!(fx.on_server("Archive").is_empty());
}

#[test]
fn giving_up_with_a_live_source_restores_its_folder_and_clears_the_tombstone() {
    let fx = unapplied_move();
    fx.server.state.lock().unwrap().mailboxes[1].uidnext =
        Some(super::write_back::RECOVERY_UID_LIMIT as u32 + 2);

    let dropped = fx.replay_until_dropped();
    assert_eq!(dropped.len(), 1);
    assert_eq!(dropped[0].reason, DropReason::MoveRestored);
    let rows = fx.store.outbox(&fx.account.id).unwrap();
    assert_eq!((rows[0].state, rows[0].sent), (OutboxState::Dropped, true));
    assert!(
        crate::actions::tombstoned_folders(fx.store.connection(), &fx.account.id, "bravo@x")
            .unwrap()
            .is_empty()
    );
    assert!(fx.copy_recorded("INBOX", 2));
    assert_eq!(fx.subjects("INBOX"), vec!["Alpha", "Bravo"]);
    assert!(fx.subjects("Archive").is_empty());
    assert!(
        !without_tags(&fx.commands())
            .iter()
            .any(|command| command.starts_with("UID MOVE"))
    );
    fx.sync();
    assert_eq!(fx.subjects("INBOX"), vec!["Alpha", "Bravo"]);
    assert!(fx.subjects("Archive").is_empty());
    fx.store.undo(&fx.account.id).unwrap();
    assert_eq!(
        fx.replay_as_window().dropped[0].reason,
        DropReason::UnconfirmedReverse
    );
}

#[test]
fn a_destination_epoch_change_does_not_authorize_a_retry() {
    let fx = unapplied_move();
    fx.server.state.lock().unwrap().mailboxes[1].uidvalidity += 1;
    let dropped = fx.replay_until_dropped();
    assert_eq!(dropped[0].reason, DropReason::MoveRestored);
    assert_eq!(
        fx.on_server("INBOX"),
        [(1, "Alpha".into()), (2, "Bravo".into())]
    );
    assert!(fx.on_server("Archive").is_empty());
    assert!(
        !fx.commands()
            .iter()
            .any(|command| command.contains(" UID MOVE "))
    );
}

#[test]
fn a_reset_source_is_never_treated_as_the_original_uid() {
    let fx = unapplied_move();
    fx.server.state.lock().unwrap().mailboxes[0].uidvalidity += 1;
    let dropped = fx.replay_until_dropped();
    assert_eq!(dropped.len(), 1);
    assert_eq!(dropped[0].reason, DropReason::UnconfirmedMove);
    assert!(fx.store.outbox(&fx.account.id).unwrap()[0].sent);
    assert!(
        !without_tags(&fx.commands())
            .iter()
            .any(|command| command.starts_with("UID MOVE"))
    );
    assert_eq!(fx.subjects("Archive"), vec!["Bravo"]);
}

#[test]
fn a_synced_same_message_id_copy_cannot_supply_a_dependent_move() {
    let fx = Fixture::new();
    let account = &fx.account.id;
    let bravo = fx.thread("INBOX", "Bravo");
    fx.store.archive_thread(account, &bravo, "INBOX").unwrap();
    fx.store
        .move_thread(account, &bravo, "Archive", "Work")
        .unwrap();
    fx.flag(&bravo, FlagChange::Star);

    fx.server.writes.lock().unwrap().lose_before_move = true;
    let report =
        super::write_back::replay_with(&fx.backend.config, account, &fx.store, true, true, &|| {
            fx.deliver(
                "Archive",
                1,
                raw_with_message_id("Message-ID: <bravo@x>\r\n", "Another client's copy"),
            );
        })
        .unwrap();
    assert!(report.interrupted.is_some());
    fx.sync();
    assert!(fx.copy_recorded("Archive", 1));
    fx.clear_commands();

    fx.replay_until_dropped();
    fx.replay_as_window();
    let notice = fx.store.unconfirmed_server_moves(account).unwrap();
    assert_eq!(notice.len(), 1);
    assert_eq!(notice[0].target_folder, "Work");
    assert_eq!(fx.replay_as_window().sent, 1);
    assert!(
        !fx.commands()
            .iter()
            .any(|command| command.contains(" UID MOVE "))
    );
    assert!(fx.on_server("Work").is_empty());
    assert_eq!(
        fx.on_server("Archive"),
        [(1, "Another client's copy".into())]
    );
    assert!(!fx.flags("Archive", 1).contains(&"\\Flagged".into()));
    assert!(fx.flags("INBOX", 2).contains(&"\\Flagged".into()));
}

fn move_with_lost_reply() -> Fixture {
    let fx = Fixture::new();
    let bravo = fx.thread("INBOX", "Bravo");
    fx.store
        .archive_thread(&fx.account.id, &bravo, "INBOX")
        .unwrap();
    fx.server.writes.lock().unwrap().lose_reply_to = Some("MOVE");
    let report = fx.replay();
    assert!(report.interrupted.is_some());
    assert_eq!(report.waiting, 1);
    assert_eq!(fx.on_server("Archive"), vec![(1, "Bravo".to_string())]);
    fx.clear_commands();
    fx
}

#[test]
fn a_second_move_follows_the_copy_the_first_places_not_one_already_there() {
    // Archive already holds another copy of Bravo.
    let fx = Fixture::with(
        Store::open_in_memory().unwrap(),
        state_with(vec![
            mailbox("INBOX", "", 7, &[(1, "Alpha"), (2, "Bravo")]),
            mailbox("Archive", "\\Archive", 30, &[(1, "Bravo")]),
            mailbox("Work", "", 40, &[]),
        ]),
    );
    let bravo = fx.thread("INBOX", "Bravo");
    fx.store
        .archive_thread(&fx.account.id, &bravo, "INBOX")
        .unwrap();
    fx.store
        .move_thread(&fx.account.id, &bravo, "Archive", "Work")
        .unwrap();

    fx.clear_commands();
    let report = fx.replay();
    assert_eq!((report.sent, report.waiting), (3, 0), "{report:?}");
    assert_eq!(
        without_tags(&fx.writes()),
        vec![
            "SELECT \"INBOX\"",
            "UID MOVE 2 \"Archive\"",
            "SELECT \"Archive\"",
            "UID MOVE 1 \"Work\"",
            "UID MOVE 2 \"Work\"",
        ]
    );
    // Neither copy stays behind in Archive.
    assert!(
        fx.on_server("Archive").is_empty(),
        "{:?}",
        fx.on_server("Archive")
    );
    assert_eq!(fx.on_server("Work").len(), 2);
}

#[test]
fn a_store_error_while_queueing_rolls_back_the_local_move() {
    let fx = Fixture::new();
    // Break the outbox so the check for a copy already being moved fails.
    fx.store
        .connection()
        .execute_batch("ALTER TABLE server_outbox DROP COLUMN uid")
        .unwrap();
    let bravo = fx.thread("INBOX", "Bravo");
    assert!(
        fx.store
            .archive_thread(&fx.account.id, &bravo, "INBOX")
            .is_err()
    );
    assert_eq!(fx.subjects("INBOX"), vec!["Alpha", "Bravo"]);
    assert!(fx.subjects("Archive").is_empty());
}

/// A message with this Message-ID header, verbatim, and this subject.
fn raw_with_message_id(header: &str, subject: &str) -> Vec<u8> {
    format!(
        "From: Ann <ann@x>\r\nSubject: {subject}\r\n{header}Date: Mon, 16 Nov 2026 12:00:00 +0000\r\n\
         MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{subject} body"
    )
    .into_bytes()
}

#[test]
fn a_server_without_move_keeps_the_change_local_and_says_so_once() {
    let fx = Fixture::new();
    // UIDPLUS without MOVE: Fell could copy and expunge, but does not.
    fx.server.writes.lock().unwrap().moves = false;
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store
        .archive_thread(&fx.account.id, &alpha, "INBOX")
        .unwrap();
    fx.clear_commands();
    let report = fx.replay_as_window();
    assert_eq!(report.dropped.len(), 1);
    assert_eq!(report.dropped[0].reason, DropReason::NoMove);
    assert_eq!(
        fx.store.write_back_status(&fx.account.id, true).unwrap(),
        Default::default()
    );
    assert!(fx.writes().is_empty(), "{:?}", fx.writes());

    // The next archive stays local too, and the notice is not repeated.
    let bravo = fx.thread("INBOX", "Bravo");
    fx.store
        .archive_thread(&fx.account.id, &bravo, "INBOX")
        .unwrap();
    let report = fx.replay_as_window();
    assert!(report.dropped.is_empty(), "{report:?}");
    assert_eq!(report.sent, 0);
    assert_eq!(
        fx.store.write_back_status(&fx.account.id, true).unwrap(),
        Default::default()
    );
    assert!(fx.writes().is_empty(), "{:?}", fx.writes());
    assert_eq!(fx.on_server("INBOX").len(), 2);
    assert!(fx.on_server("Archive").is_empty());
    assert_eq!(fx.subjects("Archive"), vec!["Alpha", "Bravo"]);
}

#[test]
fn a_half_done_copy_from_an_earlier_build_is_never_expunged() {
    let fx = Fixture::new();
    let bravo = fx.thread("INBOX", "Bravo");
    fx.store
        .archive_thread(&fx.account.id, &bravo, "INBOX")
        .unwrap();
    // An earlier build copied Bravo to Archive and flagged the INBOX copy
    // \Deleted, and stopped before UID EXPUNGE.
    fx.store
        .connection()
        .execute(
            "UPDATE server_outbox SET state = 'copied', sent = 1,
                 placed_uidvalidity = 30, placed_uid = 1",
            [],
        )
        .unwrap();
    let raw = fx.server.state.lock().unwrap().mailboxes[0].messages[1]
        .raw
        .clone();
    fx.deliver("Archive", 1, raw);
    fx.server.state.lock().unwrap().mailboxes[0].messages[1]
        .flags
        .push("\\Deleted".into());

    fx.clear_commands();
    assert_eq!(fx.replay(), Default::default());
    assert!(fx.commands().is_empty(), "{:?}", fx.commands());
    let abandoned = crate::outbox::take_abandoned(&fx.store, &fx.account.id).unwrap();
    assert_eq!(abandoned.len(), 1);
    assert_eq!(abandoned[0].reason, DropReason::Abandoned);
    assert_eq!(abandoned[0].source_folder, "INBOX");
    assert!(
        crate::outbox::take_abandoned(&fx.store, &fx.account.id)
            .unwrap()
            .is_empty()
    );
    // Undo of that archive has nothing to reverse on the server.
    // An older build could have already reported it and left sent set.
    fx.store
        .connection()
        .execute("UPDATE server_outbox SET sent = 1", [])
        .unwrap();
    fx.store.undo(&fx.account.id).unwrap();
    fx.make_due();
    fx.clear_commands();
    assert_eq!(fx.replay(), Default::default());
    assert!(fx.commands().is_empty(), "{:?}", fx.commands());
    assert_eq!(fx.on_server("INBOX").len(), 2);
    assert!(fx.flags("INBOX", 2).contains(&"\\Deleted".to_string()));
}

#[test]
fn a_move_that_found_nothing_takes_no_look_alike_and_no_older_copy() {
    // Archive already has a message the Message-ID search also matches
    // (it ignores case), and an exact duplicate of Bravo.
    let fx = Fixture::with(
        Store::open_in_memory().unwrap(),
        state_with(vec![
            mailbox("INBOX", "", 7, &[(1, "Alpha"), (2, "Bravo")]),
            mailbox("Archive", "\\Archive", 30, &[]),
            mailbox("Work", "", 40, &[]),
        ]),
    );
    fx.deliver(
        "Archive",
        1,
        raw_with_message_id("Message-ID: <BRAVO@x>\r\n", "Look-alike"),
    );
    fx.deliver(
        "Archive",
        2,
        raw_with_message_id("Message-ID: <bravo@x>\r\n", "Bravo"),
    );
    let bravo = fx.thread("INBOX", "Bravo");
    fx.store
        .archive_thread(&fx.account.id, &bravo, "INBOX")
        .unwrap();
    // Another client deletes Bravo from INBOX: the move finds nothing.
    fx.server.state.lock().unwrap().mailboxes[0]
        .messages
        .retain(|message| message.uid != 2);

    fx.clear_commands();
    let report = fx.replay();
    assert_eq!((report.sent, report.waiting), (0, 1), "{report:?}");
    let commands = without_tags(&fx.commands());
    assert!(
        commands.contains(&"STATUS \"Archive\" (UIDVALIDITY UIDNEXT)".to_string()),
        "{commands:?}"
    );
    let row = &fx.store.outbox(&fx.account.id).unwrap()[0];
    assert_eq!(row.state, OutboxState::Pending);
    assert_eq!((row.placed_uidvalidity, row.placed_uid), (None, None));
    assert_eq!(row.attempts, 1);
    // The INBOX copy stays on record: nothing replaced it.
    assert!(fx.copy_recorded("INBOX", 2));

    let dropped = fx.replay_until_dropped();
    assert_eq!(dropped.len(), 1);
    assert_eq!(dropped[0].reason, DropReason::MoveSourceGone);
    assert_eq!(fx.on_server("Archive").len(), 2);
}

#[test]
fn turning_write_back_off_after_the_pass_loaded_its_rows_sends_nothing() {
    let fx = Fixture::new();
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store
        .archive_thread(&fx.account.id, &alpha, "INBOX")
        .unwrap();
    fx.clear_commands();
    let report = super::write_back::replay_with(
        &fx.backend.config,
        &fx.account.id,
        &fx.store,
        true,
        true,
        &|| fx.store.set_write_back(&fx.account.id, false).unwrap(),
    )
    .unwrap();
    assert_eq!(report.sent, 0);
    let moves: Vec<String> = without_tags(&fx.commands())
        .into_iter()
        .filter(|command| command.starts_with("UID MOVE"))
        .collect();
    assert!(moves.is_empty(), "{moves:?}");
    assert_eq!(fx.on_server("INBOX").len(), 2);
    assert!(fx.store.outbox(&fx.account.id).unwrap().is_empty());
}

#[test]
fn an_undo_after_the_pass_loaded_its_rows_sends_nothing() {
    let fx = Fixture::new();
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store
        .archive_thread(&fx.account.id, &alpha, "INBOX")
        .unwrap();
    fx.clear_commands();
    super::write_back::replay_with(
        &fx.backend.config,
        &fx.account.id,
        &fx.store,
        true,
        true,
        &|| {
            fx.store.undo(&fx.account.id).unwrap();
        },
    )
    .unwrap();
    assert!(
        !without_tags(&fx.commands())
            .iter()
            .any(|command| command.starts_with("UID MOVE")),
        "{:?}",
        fx.commands()
    );
    assert_eq!(fx.on_server("INBOX").len(), 2);
    assert!(fx.store.outbox(&fx.account.id).unwrap().is_empty());
}

#[test]
fn an_acknowledged_nameless_move_does_not_infer_a_placement() {
    let fx = Fixture::with(
        Store::open_in_memory().unwrap(),
        state_with(vec![
            mailbox("INBOX", "", 7, &[(1, "Alpha")]),
            mailbox("Archive", "\\Archive", 30, &[]),
            mailbox("Work", "", 40, &[]),
        ]),
    );
    fx.deliver("INBOX", 2, raw_with_message_id("", "Nameless"));
    fx.sync();
    // MOVE without UIDPLUS: the reply never says where the message went.
    fx.server.writes.lock().unwrap().uidplus = false;
    let nameless = fx.thread("INBOX", "Nameless");
    fx.store
        .archive_thread(&fx.account.id, &nameless, "INBOX")
        .unwrap();

    let report = fx.replay();
    assert_eq!((report.sent, report.waiting), (1, 0), "{report:?}");
    assert_eq!(fx.on_server("Archive"), vec![(1, "Nameless".to_string())]);
    let row = &fx.store.outbox(&fx.account.id).unwrap()[0];
    assert_eq!((row.state, row.placed_uid), (OutboxState::Done, None));
    assert!(fx.copy_recorded("INBOX", 2));

    assert!(!row.move_placement_verified);
    assert_eq!(fx.replay_as_window(), Default::default());

    fx.store.undo(&fx.account.id).unwrap();
    fx.sync();
    assert!(fx.copy_recorded("Archive", 1));
    fx.clear_commands();
    let dropped = fx.replay_as_window().dropped;
    assert_eq!(dropped.len(), 1);
    assert_eq!(dropped[0].reason, DropReason::UnconfirmedReverse);
    assert_eq!(fx.replay().waiting, 0);
    assert!(
        without_tags(&fx.writes())
            .iter()
            .all(|command| !command.starts_with("UID MOVE"))
    );
    assert_eq!(fx.on_server("Archive"), vec![(1, "Nameless".into())]);
}

#[test]
fn an_undo_of_an_unconfirmed_move_sends_no_reverse() {
    let fx = Fixture::new();
    let bravo = fx.thread("INBOX", "Bravo");
    fx.store
        .archive_thread(&fx.account.id, &bravo, "INBOX")
        .unwrap();
    // The server leaves Bravo in INBOX, but the refusal reply is lost.
    {
        let mut writes = fx.server.writes.lock().unwrap();
        writes.refuse = Some("[CANNOT] not now".into());
        writes.lose_reply_to = Some("MOVE");
    }
    assert!(fx.replay().interrupted.is_some());
    fx.server.writes.lock().unwrap().refuse = None;
    fx.store.undo(&fx.account.id).unwrap();
    assert_eq!(fx.store.outbox(&fx.account.id).unwrap().len(), 2);

    fx.clear_commands();
    let dropped = fx.replay_until_dropped();
    assert!(dropped.is_empty());
    assert_eq!(fx.replay().waiting, 0);
    let rows = fx.store.outbox(&fx.account.id).unwrap();
    assert!(
        rows.iter().all(|row| row.state == OutboxState::Dropped),
        "{rows:?}"
    );
    assert!(
        without_tags(&fx.commands())
            .iter()
            .all(|command| !command.starts_with("UID MOVE"))
    );
    assert_eq!(fx.replay(), Default::default());
    assert_eq!(fx.on_server("INBOX").len(), 2);
    assert_eq!(fx.subjects("INBOX"), vec!["Alpha", "Bravo"]);
}

#[test]
fn an_undo_during_a_sync_pass_keeps_the_restored_folder() {
    use crate::backend::MailBackend;

    // Bravo is in Work as well, so its row keeps a folder when INBOX goes.
    let fx = Fixture::with(
        Store::open_in_memory().unwrap(),
        state_with(vec![
            mailbox("INBOX", "", 7, &[(1, "Alpha"), (2, "Bravo")]),
            mailbox("Archive", "\\Archive", 30, &[]),
            mailbox("Work", "", 40, &[(1, "Bravo")]),
        ]),
    );
    let bravo = fx.thread("INBOX", "Bravo");
    fx.store
        .archive_thread(&fx.account.id, &bravo, "INBOX")
        .unwrap();
    assert_eq!(fx.replay().sent, 1);
    assert_eq!(fx.on_server("INBOX"), vec![(1, "Alpha".to_string())]);

    // A pass sees Bravo gone from INBOX, and the user undoes before the
    // pass ends and settles what went.
    let id = &fx.account.id;
    let cursor = fx.store.sync_cursor(id).unwrap();
    let known = |mailbox: &str, uidvalidity: u32, range: (u32, u32)| {
        fx.store.stored_uids(id, mailbox, uidvalidity, range)
    };
    let mut undone = false;
    fx.backend
        .sync_changes(cursor.as_ref(), &known, &mut |delta| {
            fx.store.apply_delta(id, &delta)?;
            let left_inbox = delta
                .removals
                .iter()
                .any(|removal| removal.folder == "INBOX");
            if left_inbox && !undone {
                assert_eq!(delta.settle, crate::backend::Settle::Later);
                fx.store.undo(id)?;
                undone = true;
            }
            Ok(())
        })
        .unwrap();
    assert!(undone);
    assert_eq!(fx.subjects("INBOX"), vec!["Alpha", "Bravo"]);

    // Another pass before the reverse is sent keeps it there too.
    fx.sync();
    assert_eq!(fx.subjects("INBOX"), vec!["Alpha", "Bravo"]);

    fx.make_due();
    assert_eq!(fx.replay().sent, 1);
    assert_eq!(fx.on_server("INBOX").len(), 2);
    assert!(fx.on_server("Archive").is_empty());
    fx.sync();
    assert_eq!(fx.subjects("INBOX"), vec!["Alpha", "Bravo"]);
    assert!(
        fx.subjects("Archive").is_empty(),
        "{:?}",
        fx.subjects("Archive")
    );
    assert_eq!(fx.subjects("Work"), vec!["Bravo"]);
}

#[test]
fn no_move_is_said_even_when_a_half_done_copy_is_reported_too() {
    let fx = Fixture::new();
    fx.server.writes.lock().unwrap().moves = false;
    // An earlier build left Alpha's archive half done...
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store
        .archive_thread(&fx.account.id, &alpha, "INBOX")
        .unwrap();
    fx.store
        .connection()
        .execute("UPDATE server_outbox SET state = 'copied', sent = 1", [])
        .unwrap();
    // ...and Bravo's archive is due now, on a server without MOVE.
    let bravo = fx.thread("INBOX", "Bravo");
    fx.store
        .archive_thread(&fx.account.id, &bravo, "INBOX")
        .unwrap();

    // The status line names the first reason: each notice gets a pass.
    let first = fx.replay_as_window();
    assert_eq!(
        first.dropped.first().map(|dropped| dropped.reason),
        Some(DropReason::NoMove),
        "{first:?}"
    );
    let second = fx.replay_as_window();
    assert_eq!(
        second.dropped.first().map(|dropped| dropped.reason),
        Some(DropReason::Abandoned),
        "{second:?}"
    );
    // Each is said once, and nothing was moved.
    assert!(fx.replay_as_window().dropped.is_empty());
    assert!(
        fx.writes().iter().all(|write| !write.contains("MOVE")),
        "{:?}",
        fx.writes()
    );
}

const ESCAPED_FOLDER: &str = "Work \"quotes\" \\ project";

fn flag_state(condstore: bool) -> TestState {
    let mut state = state_with(vec![
        mailbox("INBOX", "", 7, &[(4, "Alpha")]),
        mailbox(ESCAPED_FOLDER, "", 21, &[(9, "Alpha"), (12, "Alpha")]),
    ]);
    state.condstore = condstore;
    for message in state
        .mailboxes
        .iter_mut()
        .flat_map(|folder| &mut folder.messages)
    {
        message.flags = vec!["\\Answered".into()];
        message.modseq = u64::from(message.uid);
    }
    state
}

impl Fixture {
    fn flag(&self, thread: &ThreadId, change: FlagChange) {
        self.store
            .flag_threads(
                &self.account.id,
                std::slice::from_ref(thread),
                "INBOX",
                change,
            )
            .unwrap()
            .unwrap();
    }

    fn local_flags(&self, thread: &ThreadId) -> (bool, bool) {
        let messages = self
            .store
            .thread_messages(&self.account.id, thread)
            .unwrap();
        assert_eq!(messages.len(), 1);
        (messages[0].unread, messages[0].starred)
    }

    fn stores(&self) -> Vec<String> {
        without_tags(&self.commands())
            .into_iter()
            .filter(|command| command.starts_with("UID STORE "))
            .collect()
    }
}

#[test]
fn open_marks_each_server_copy_once_and_sync_stays_read_only() {
    let fx = Fixture::with(Store::open_in_memory().unwrap(), flag_state(true));
    // Flag write-back works even on a server without MOVE.
    fx.server.writes.lock().unwrap().moves = false;
    let alpha = fx.thread("INBOX", "Alpha");
    fx.flag(&alpha, FlagChange::Read);
    assert_eq!(fx.store.outbox(&fx.account.id).unwrap().len(), 3);

    fx.clear_commands();
    fx.sync();
    assert!(fx.writes().is_empty(), "{:?}", fx.commands());
    assert!(fx.commands().iter().any(|cmd| cmd.contains(" EXAMINE ")));
    assert_eq!(fx.local_flags(&alpha), (false, false));
    assert_eq!(fx.replay_as_window().sent, 3);
    assert_eq!(
        fx.stores(),
        [
            "UID STORE 4 (UNCHANGEDSINCE 4) +FLAGS.SILENT (\\Seen)",
            "UID STORE 9 (UNCHANGEDSINCE 9) +FLAGS.SILENT (\\Seen)",
            "UID STORE 12 (UNCHANGEDSINCE 12) +FLAGS.SILENT (\\Seen)",
        ]
    );
    assert!(
        without_tags(&fx.writes())
            .contains(&"SELECT \"Work \\\"quotes\\\" \\\\ project\" (CONDSTORE)".into())
    );
    for (folder, uid) in [("INBOX", 4), (ESCAPED_FOLDER, 9), (ESCAPED_FOLDER, 12)] {
        assert_eq!(fx.flags(folder, uid), ["\\Answered", "\\Seen"]);
    }
    assert!(
        fx.store
            .pending_flag_changes(&fx.account.id)
            .unwrap()
            .is_empty()
    );

    fx.clear_commands();
    fx.sync();
    assert!(fx.writes().is_empty(), "{:?}", fx.commands());
    assert_eq!(fx.local_flags(&alpha), (false, false));
}

#[test]
fn ten_star_toggles_coalesce_for_each_copy_and_keep_the_seen_edit() {
    let mut state = flag_state(true);
    for message in state
        .mailboxes
        .iter_mut()
        .flat_map(|folder| &mut folder.messages)
    {
        message.flags.push("\\Flagged".into());
    }
    let fx = Fixture::with(Store::open_in_memory().unwrap(), state);
    let alpha = fx.thread("INBOX", "Alpha");
    for _ in 0..5 {
        fx.flag(&alpha, FlagChange::Star);
        fx.flag(&alpha, FlagChange::Unstar);
    }
    fx.flag(&alpha, FlagChange::Read);
    assert_eq!(fx.store.outbox(&fx.account.id).unwrap().len(), 6);
    assert_eq!(fx.replay().sent, 6);
    let stores = fx.stores();
    assert_eq!(
        stores
            .iter()
            .filter(|cmd| cmd.ends_with("-FLAGS.SILENT (\\Flagged)"))
            .count(),
        3
    );
    for (folder, uid) in [("INBOX", 4), (ESCAPED_FOLDER, 9), (ESCAPED_FOLDER, 12)] {
        assert_eq!(fx.flags(folder, uid), ["\\Answered", "\\Seen"]);
    }
    assert!(
        fx.store
            .pending_flag_changes(&fx.account.id)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn uidvalidity_reset_drops_only_that_folders_flag_writes_with_a_notice() {
    let fx = Fixture::with(Store::open_in_memory().unwrap(), flag_state(true));
    let alpha = fx.thread("INBOX", "Alpha");
    fx.flag(&alpha, FlagChange::Star);
    fx.server.state.lock().unwrap().mailboxes[1].uidvalidity += 1;
    let report = fx.replay_as_window();
    assert_eq!((report.sent, report.waiting), (1, 0));
    assert_eq!(report.dropped.len(), 2);
    assert!(
        report
            .dropped
            .iter()
            .all(|drop| drop.kind == OutboxKind::Flagged
                && drop.source_folder == ESCAPED_FOLDER
                && drop.reason == DropReason::FolderReset)
    );
    assert_eq!(
        fx.stores(),
        ["UID STORE 4 (UNCHANGEDSINCE 4) +FLAGS.SILENT (\\Flagged)"]
    );
    assert!(fx.replay_as_window().dropped.is_empty());
    assert_eq!(fx.local_flags(&alpha), (true, true));
}

fn write_back_db(tag: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let temp = tempfile::Builder::new()
        .prefix(&format!("fell-write-back-{tag}-"))
        .tempdir()
        .unwrap();
    let path = temp.path().join("mail.db");
    (temp, path)
}

#[test]
fn flag_queue_recovers_a_lost_reply_on_restart_without_repeating_store() {
    for condstore in [false, true] {
        let (_temp, path) = write_back_db("restart");
        let mut fx = Fixture::with(Store::open(&path).unwrap(), flag_state(condstore));
        let alpha = fx.thread("INBOX", "Alpha");
        fx.flag(&alpha, FlagChange::Read);
        fx.server.writes.lock().unwrap().lose_reply_to = Some("STORE");
        assert!(fx.replay().interrupted.is_some());
        assert_eq!(fx.stores().len(), 1);

        drop(fx.store);
        fx.store = Store::open(&path).unwrap();
        assert_eq!(fx.replay().waiting, 0);
        assert_eq!(fx.replay().sent, 0);
        let stores = fx.stores();
        assert_eq!(stores.len(), 3, "{stores:?}");
        for (folder, uid) in [("INBOX", 4), (ESCAPED_FOLDER, 9), (ESCAPED_FOLDER, 12)] {
            assert_eq!(fx.flags(folder, uid), ["\\Answered", "\\Seen"]);
        }
        drop(fx);
    }
}

#[test]
fn an_unrelated_modseq_bump_rebases_either_flag() {
    for (change, target, other, modified_no) in [
        (FlagChange::Read, "\\Seen", "\\Flagged", false),
        (FlagChange::Star, "\\Flagged", "\\Seen", true),
    ] {
        let fx = Fixture::with(Store::open_in_memory().unwrap(), flag_state(true));
        fx.server.writes.lock().unwrap().modified_no = modified_no;
        let alpha = fx.thread("INBOX", "Alpha");
        fx.flag(&alpha, change);
        {
            let mut state = fx.server.state.lock().unwrap();
            let copy = &mut state.mailboxes[1].messages[0];
            copy.modseq = 14;
            copy.flags.push(other.into());
        }
        let report = fx.replay();
        assert_eq!(
            (report.sent, report.waiting, report.flags_changed),
            (3, 0, false)
        );
        assert_eq!(
            fx.stores(),
            [
                format!("UID STORE 4 (UNCHANGEDSINCE 4) +FLAGS.SILENT ({target})"),
                format!("UID STORE 9 (UNCHANGEDSINCE 9) +FLAGS.SILENT ({target})"),
                format!("UID STORE 9 (UNCHANGEDSINCE 14) +FLAGS.SILENT ({target})"),
                format!("UID STORE 12 (UNCHANGEDSINCE 12) +FLAGS.SILENT ({target})"),
            ],
        );
        assert_eq!(fx.flags("INBOX", 4), ["\\Answered", target]);
        assert_eq!(fx.flags(ESCAPED_FOLDER, 9), ["\\Answered", other, target]);
        assert_eq!(fx.flags(ESCAPED_FOLDER, 12), ["\\Answered", target]);
        assert!(
            fx.store
                .pending_flag_changes(&fx.account.id)
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn a_seen_conflict_only_rebases_a_later_star_with_compatible_flag_evidence() {
    for sibling_changed in [false, true] {
        let mut state = flag_state(true);
        let copy = &mut state.mailboxes[1].messages[0];
        copy.flags.push("\\Seen".into());
        if sibling_changed {
            copy.flags.push("\\Flagged".into());
        }
        let fx = Fixture::with(Store::open_in_memory().unwrap(), state);
        let alpha = fx.thread("INBOX", "Alpha");
        // An earlier local-only edit can leave the row different from a
        // server copy. Set that up without depending on the sync order.
        fx.store.set_write_back(&fx.account.id, false).unwrap();
        let (unread, starred) = fx.local_flags(&alpha);
        if !unread {
            fx.flag(&alpha, FlagChange::Unread);
        }
        if starred {
            fx.flag(&alpha, FlagChange::Unstar);
        }
        fx.store.set_write_back(&fx.account.id, true).unwrap();
        fx.flag(&alpha, FlagChange::Read);
        fx.flag(&alpha, FlagChange::Star);
        {
            let mut state = fx.server.state.lock().unwrap();
            let copy = &mut state.mailboxes[1].messages[0];
            copy.flags.truncate(1);
            copy.modseq = 14;
        }

        let report = fx.replay();
        assert_eq!(
            (report.sent, report.waiting, report.flags_changed),
            (if sibling_changed { 2 } else { 4 }, 0, true)
        );
        let mut expected = vec![
            "UID STORE 4 (UNCHANGEDSINCE 4) +FLAGS.SILENT (\\Seen)".to_string(),
            "UID STORE 9 (UNCHANGEDSINCE 9) +FLAGS.SILENT (\\Seen)".into(),
            "UID STORE 4 (UNCHANGEDSINCE 5) +FLAGS.SILENT (\\Flagged)".into(),
        ];
        let star_rev = if sibling_changed { 9 } else { 14 };
        expected.push(format!(
            "UID STORE 9 (UNCHANGEDSINCE {star_rev}) +FLAGS.SILENT (\\Flagged)"
        ));
        if !sibling_changed {
            expected.push("UID STORE 12 (UNCHANGEDSINCE 12) +FLAGS.SILENT (\\Flagged)".into());
        }
        assert_eq!(fx.stores(), expected);

        let untouched = if sibling_changed {
            vec!["\\Answered"]
        } else {
            vec!["\\Answered", "\\Flagged"]
        };
        assert_eq!(fx.flags("INBOX", 4), ["\\Answered", "\\Seen", "\\Flagged"]);
        assert_eq!(fx.flags(ESCAPED_FOLDER, 9), untouched);
        assert_eq!(fx.flags(ESCAPED_FOLDER, 12), untouched);
        // In the second case only the copy that already accepted the star
        // still has it. Bridge's any-copy star must stay on in Fell too.
        assert_eq!(fx.local_flags(&alpha), (true, true));
        assert!(
            fx.store
                .pending_flag_changes(&fx.account.id)
                .unwrap()
                .is_empty()
        );
        fx.sync();
        assert_eq!(fx.local_flags(&alpha), (true, true));
    }
}

#[test]
fn a_flagged_conflict_keeps_its_revision_for_the_next_toggle() {
    for untouched_starred in [false, true] {
        let mut state = flag_state(true);
        state.mailboxes[0].messages[0]
            .flags
            .push("\\Flagged".into());
        if untouched_starred {
            state.mailboxes[1].messages[1]
                .flags
                .push("\\Flagged".into());
        }
        let fx = Fixture::with(Store::open_in_memory().unwrap(), state);
        let alpha = fx.thread("INBOX", "Alpha");
        fx.flag(&alpha, FlagChange::Star);
        {
            let mut state = fx.server.state.lock().unwrap();
            let copy = &mut state.mailboxes[0].messages[0];
            copy.flags.pop();
            copy.modseq = 15;
        }
        let report = fx.replay();
        assert_eq!(
            (report.sent, report.waiting, report.flags_changed),
            (0, 0, !untouched_starred)
        );
        assert_eq!(fx.local_flags(&alpha), (true, untouched_starred));
        assert_eq!(fx.flags("INBOX", 4), ["\\Answered"]);
        assert_eq!(fx.flags(ESCAPED_FOLDER, 9), ["\\Answered"]);
        assert_eq!(
            fx.flags(ESCAPED_FOLDER, 12).contains(&"\\Flagged".into()),
            untouched_starred
        );
        assert_eq!(
            fx.stores(),
            ["UID STORE 4 (UNCHANGEDSINCE 4) +FLAGS.SILENT (\\Flagged)"]
        );

        fx.clear_commands();
        let (change, sign) = if untouched_starred {
            (FlagChange::Unstar, '-')
        } else {
            (FlagChange::Star, '+')
        };
        fx.flag(&alpha, change);
        assert_eq!(fx.replay().sent, 3);
        assert_eq!(
            fx.stores(),
            [
                format!("UID STORE 4 (UNCHANGEDSINCE 15) {sign}FLAGS.SILENT (\\Flagged)"),
                format!("UID STORE 9 (UNCHANGEDSINCE 9) {sign}FLAGS.SILENT (\\Flagged)"),
                format!("UID STORE 12 (UNCHANGEDSINCE 12) {sign}FLAGS.SILENT (\\Flagged)"),
            ]
        );
    }
}

#[test]
fn fetch_confirmed_stores_record_a_flagged_revision_and_rebase_seen() {
    let fx = Fixture::with(Store::open_in_memory().unwrap(), flag_state(true));
    fx.server.writes.lock().unwrap().omit_store_modseq = true;
    let alpha = fx.thread("INBOX", "Alpha");
    fx.flag(&alpha, FlagChange::Star);
    assert_eq!(fx.replay().sent, 3);
    fx.clear_commands();

    fx.flag(&alpha, FlagChange::Unstar);
    fx.flag(&alpha, FlagChange::Read);
    assert_eq!(fx.replay().sent, 6);
    assert_eq!(
        fx.stores(),
        [
            "UID STORE 4 (UNCHANGEDSINCE 5) -FLAGS.SILENT (\\Flagged)",
            "UID STORE 9 (UNCHANGEDSINCE 13) -FLAGS.SILENT (\\Flagged)",
            "UID STORE 12 (UNCHANGEDSINCE 14) -FLAGS.SILENT (\\Flagged)",
            "UID STORE 4 (UNCHANGEDSINCE 6) +FLAGS.SILENT (\\Seen)",
            "UID STORE 9 (UNCHANGEDSINCE 15) +FLAGS.SILENT (\\Seen)",
            "UID STORE 12 (UNCHANGEDSINCE 16) +FLAGS.SILENT (\\Seen)",
        ]
    );
}

#[test]
fn a_seen_change_first_observed_during_star_replay_can_still_sync() {
    let mut state = flag_state(true);
    state.mailboxes.truncate(1);
    let fx = Fixture::with(Store::open_in_memory().unwrap(), state);
    let alpha = fx.thread("INBOX", "Alpha");
    fx.flag(&alpha, FlagChange::Star);
    {
        let mut state = fx.server.state.lock().unwrap();
        let copy = &mut state.mailboxes[0].messages[0];
        copy.flags.push("\\Seen".into());
        copy.modseq = 15;
    }
    assert_eq!(fx.replay().sent, 1);
    assert_eq!(fx.local_flags(&alpha), (true, true));
    fx.clear_commands();
    fx.sync();
    assert!(fx.writes().is_empty());
    assert_eq!(fx.local_flags(&alpha), (false, true));
}

#[test]
fn an_edit_during_select_retires_the_unsent_snapshot() {
    let fx = Fixture::with(Store::open_in_memory().unwrap(), flag_state(true));
    let alpha = fx.thread("INBOX", "Alpha");
    fx.flag(&alpha, FlagChange::Star);
    let report = super::write_back::replay_with(
        &fx.backend.config,
        &fx.account.id,
        &fx.store,
        true,
        true,
        &|| {
            assert!(without_tags(&fx.commands()).contains(&"SELECT \"INBOX\" (CONDSTORE)".into()));
            fx.flag(&alpha, FlagChange::Unstar);
        },
    )
    .unwrap();

    assert_eq!((report.sent, report.waiting), (0, 0));
    assert!(fx.stores().is_empty());
    assert_eq!(fx.local_flags(&alpha), (true, false));
    assert_eq!(fx.replay().sent, 3);
    assert_eq!(fx.stores().len(), 3);
    assert!(
        fx.stores()
            .iter()
            .all(|store| store.ends_with("-FLAGS.SILENT (\\Flagged)"))
    );
}

#[test]
fn a_conflict_in_flight_keeps_a_newer_local_intent_even_with_the_same_value() {
    let server_state = flag_state(true);
    let (_temp, path) = write_back_db("in-flight");
    let fx = Fixture::with(Store::open(&path).unwrap(), server_state);
    let alpha = fx.thread("INBOX", "Alpha");
    fx.flag(&alpha, FlagChange::Read);
    fx.server.state.lock().unwrap().mailboxes[0].messages[0].modseq = 15;
    let action_path = path.clone();
    let account = fx.account.id.clone();
    let thread = alpha.clone();
    fx.server.writes.lock().unwrap().before_store = Some(Box::new(move || {
        let store = Store::open(action_path).unwrap();
        for edit in [FlagChange::Unread, FlagChange::Read] {
            store
                .flag_threads(&account, std::slice::from_ref(&thread), "INBOX", edit)
                .unwrap()
                .unwrap();
        }
    }));
    assert!(!fx.replay().flags_changed);
    assert_eq!(fx.local_flags(&alpha), (false, false));
    let revision: [u8; 8] = fx
        .store
        .connection()
        .query_row(
            "SELECT modseq FROM message_copies WHERE uid = 4",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(u64::from_be_bytes(revision), 15);
    assert_eq!(fx.replay().sent, 3);
    assert!(
        fx.stores()
            .contains(&"UID STORE 4 (UNCHANGEDSINCE 15) +FLAGS.SILENT (\\Seen)".into())
    );
    assert_eq!(fx.flags("INBOX", 4), ["\\Answered", "\\Seen"]);
    drop(fx);
}

#[test]
fn a_copy_without_a_revision_fetches_a_baseline_before_writing() {
    let fx = Fixture::with(Store::open_in_memory().unwrap(), flag_state(true));
    fx.store
        .connection()
        .execute(
            "UPDATE message_copies SET modseq = NULL, seen = NULL, flagged = NULL",
            [],
        )
        .unwrap();
    let alpha = fx.thread("INBOX", "Alpha");
    fx.flag(&alpha, FlagChange::Star);
    let changed_once = std::cell::Cell::new(false);
    let report = super::write_back::replay_with(
        &fx.backend.config,
        &fx.account.id,
        &fx.store,
        true,
        true,
        &|| {
            if !changed_once.replace(true) {
                fx.server.state.lock().unwrap().mailboxes[0].messages[0].modseq = 15;
            }
        },
    )
    .unwrap();
    assert_eq!((report.sent, report.waiting), (3, 0));
    assert_eq!(
        fx.stores(),
        [
            "UID STORE 4 (UNCHANGEDSINCE 4) +FLAGS.SILENT (\\Flagged)",
            "UID STORE 4 (UNCHANGEDSINCE 15) +FLAGS.SILENT (\\Flagged)",
            "UID STORE 9 (UNCHANGEDSINCE 9) +FLAGS.SILENT (\\Flagged)",
            "UID STORE 12 (UNCHANGEDSINCE 12) +FLAGS.SILENT (\\Flagged)",
        ]
    );
}

#[test]
fn an_old_revision_without_flag_bits_honors_the_first_conflicting_fetch() {
    let fx = Fixture::with(Store::open_in_memory().unwrap(), flag_state(true));
    fx.store
        .connection()
        .execute("UPDATE message_copies SET flagged = NULL", [])
        .unwrap();
    let alpha = fx.thread("INBOX", "Alpha");
    fx.flag(&alpha, FlagChange::Star);
    fx.server.state.lock().unwrap().mailboxes[0].messages[0].modseq = 15;
    let report = fx.replay();
    assert_eq!(
        (report.sent, report.waiting, report.flags_changed),
        (0, 0, true)
    );
    assert_eq!(fx.local_flags(&alpha), (true, false));
    assert_eq!(
        fx.stores(),
        ["UID STORE 4 (UNCHANGEDSINCE 4) +FLAGS.SILENT (\\Flagged)"]
    );
    assert_eq!(fx.flags("INBOX", 4), ["\\Answered"]);
}

#[test]
fn a_fetch_missing_flag_bits_records_its_revision_and_waits() {
    let fx = Fixture::with(Store::open_in_memory().unwrap(), flag_state(true));
    let alpha = fx.thread("INBOX", "Alpha");
    fx.flag(&alpha, FlagChange::Star);
    fx.server.state.lock().unwrap().mailboxes[0].messages[0].modseq = 15;
    fx.server.writes.lock().unwrap().omit_fetch_flags = true;
    let report = fx.replay();
    assert_eq!((report.sent, report.waiting), (2, 1));
    assert_eq!(fx.local_flags(&alpha), (true, true));
    let (revision, flagged): ([u8; 8], Option<bool>) = fx
        .store
        .connection()
        .query_row(
            "SELECT modseq, flagged FROM message_copies WHERE uid = 4",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((u64::from_be_bytes(revision), flagged), (15, None));

    fx.server.writes.lock().unwrap().omit_fetch_flags = false;
    fx.make_due();
    fx.clear_commands();
    assert_eq!(fx.replay().sent, 1);
    assert_eq!(
        fx.stores()[0],
        "UID STORE 4 (UNCHANGEDSINCE 15) +FLAGS.SILENT (\\Flagged)"
    );
}

#[test]
fn an_unstar_survives_a_restart_after_the_older_star_reply_is_lost() {
    let (_temp, path) = write_back_db("superseded");
    let mut fx = Fixture::with(Store::open(&path).unwrap(), flag_state(true));
    let alpha = fx.thread("INBOX", "Alpha");
    fx.flag(&alpha, FlagChange::Star);
    fx.server.writes.lock().unwrap().lose_reply_to = Some("STORE");
    assert!(fx.replay().interrupted.is_some());
    fx.flag(&alpha, FlagChange::Unstar);
    drop(fx.store);
    fx.store = Store::open(&path).unwrap();
    fx.server.writes.lock().unwrap().omit_fetch_flags = true;
    let max_attempts = super::write_back::MAX_ATTEMPTS;
    for attempt in 1..=max_attempts + 1 {
        fx.make_due();
        let report = fx.replay();
        assert_eq!(
            (report.sent, report.waiting),
            (if attempt == 1 { 2 } else { 0 }, 2)
        );
        assert_eq!(report.flag_recovery_delayed, attempt == max_attempts);
        assert_eq!(
            fx.stores()
                .iter()
                .filter(|command| command.starts_with("UID STORE 4 "))
                .count(),
            1,
            "the replacement on that copy waits for its baseline"
        );
        assert_eq!(fx.stores().len(), 3);
        assert_eq!(fx.local_flags(&alpha), (true, false));
    }
    fx.server.writes.lock().unwrap().omit_fetch_flags = false;
    fx.make_due();
    let report = fx.replay();
    assert_eq!(report.sent, 1);
    assert!(!report.flag_recovery_delayed);
    assert_eq!(fx.stores().len(), 4, "{:?}", fx.stores());
    assert!(
        fx.stores()
            .contains(&"UID STORE 4 (UNCHANGEDSINCE 5) -FLAGS.SILENT (\\Flagged)".into())
    );
    assert_eq!(fx.flags("INBOX", 4), ["\\Answered"]);
    assert_eq!(fx.local_flags(&alpha), (true, false));
    drop(fx);
}

#[test]
fn a_refused_store_leaves_other_copies_and_a_later_move_free() {
    for move_already_queued in [false, true] {
        let mut state = flag_state(true);
        state
            .mailboxes
            .push(mailbox("Archive", "\\Archive", 30, &[]));
        let fx = Fixture::with(Store::open_in_memory().unwrap(), state);
        let alpha = fx.thread("INBOX", "Alpha");
        let archive = || {
            fx.store
                .archive_thread(&fx.account.id, &alpha, "INBOX")
                .unwrap()
        };
        fx.flag(&alpha, FlagChange::Star);
        fx.server.writes.lock().unwrap().refuse_store_uid = Some(4);
        if move_already_queued {
            archive();
        }

        let report = fx.replay();
        assert_eq!(
            (report.sent, report.waiting),
            (2 + usize::from(move_already_queued), 1)
        );
        assert_eq!(fx.flags(ESCAPED_FOLDER, 9), ["\\Answered", "\\Flagged"]);
        assert_eq!(fx.flags(ESCAPED_FOLDER, 12), ["\\Answered", "\\Flagged"]);
        if !move_already_queued {
            archive();
            fx.clear_commands();
            let report = fx.replay();
            assert_eq!((report.sent, report.waiting), (1, 1));
            assert!(fx.stores().is_empty());
        }
        assert_eq!(fx.on_server("Archive"), [(1, "Alpha".into())]);
        assert_eq!(fx.flags("Archive", 1), ["\\Answered"]);
        let rows = fx.store.outbox(&fx.account.id).unwrap();
        let pending = rows
            .iter()
            .find(|row| row.state == OutboxState::Pending)
            .unwrap();
        assert_eq!(
            (pending.source_mailbox.as_deref(), pending.uid, pending.sent),
            (Some("Archive"), Some(1), false)
        );

        fx.make_due();
        assert_eq!(fx.replay().sent, 1);
        assert_eq!(fx.flags("Archive", 1), ["\\Answered", "\\Flagged"]);
    }
}

#[test]
fn an_unconfirmed_store_holds_its_move_but_allows_other_copies_to_write() {
    let mut state = flag_state(true);
    state
        .mailboxes
        .push(mailbox("Archive", "\\Archive", 30, &[]));
    let fx = Fixture::with(Store::open_in_memory().unwrap(), state);
    let alpha = fx.thread("INBOX", "Alpha");
    fx.flag(&alpha, FlagChange::Star);
    fx.server.writes.lock().unwrap().lose_reply_to = Some("STORE");
    assert!(fx.replay().interrupted.is_some());
    fx.store
        .archive_thread(&fx.account.id, &alpha, "INBOX")
        .unwrap();
    fx.flag(&alpha, FlagChange::Unstar);

    fx.server.writes.lock().unwrap().omit_fetch_flags = true;
    let report = fx.replay();
    assert_eq!((report.sent, report.waiting), (2, 3));
    assert_eq!(fx.flags("INBOX", 4), ["\\Answered", "\\Flagged"]);
    assert!(fx.on_server("Archive").is_empty());

    fx.clear_commands();
    let report = fx.replay();
    assert_eq!((report.sent, report.waiting), (0, 3));
    assert!(fx.stores().is_empty());
    assert!(fx.on_server("Archive").is_empty());

    fx.server.writes.lock().unwrap().omit_fetch_flags = false;
    fx.make_due();
    let report = fx.replay();
    assert_eq!((report.sent, report.waiting), (2, 0));
    assert_eq!(fx.flags("Archive", 1), ["\\Answered"]);
    assert!(fx.on_server("INBOX").is_empty());
}

#[test]
fn a_conflict_includes_flags_kept_by_an_earlier_move() {
    let mut state = state_with(vec![
        mailbox("INBOX", "", 7, &[(4, "Alpha")]),
        mailbox("All Mail", "\\All", 21, &[(9, "Alpha")]),
        mailbox("Archive", "\\Archive", 30, &[]),
    ]);
    state.condstore = true;
    for copy in state
        .mailboxes
        .iter_mut()
        .flat_map(|mailbox| &mut mailbox.messages)
    {
        copy.flags.push("\\Flagged".into());
        copy.modseq = u64::from(copy.uid);
    }
    let fx = Fixture::with(Store::open_in_memory().unwrap(), state);
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store
        .archive_thread(&fx.account.id, &alpha, "INBOX")
        .unwrap();
    fx.store
        .flag_threads(
            &fx.account.id,
            std::slice::from_ref(&alpha),
            "Archive",
            FlagChange::Star,
        )
        .unwrap()
        .unwrap();
    {
        let mut server = fx.server.state.lock().unwrap();
        let all_mail = &mut server.mailboxes[1].messages[0];
        all_mail.flags.retain(|flag| flag != "\\Flagged");
        all_mail.modseq = 15;
    }

    let report = fx.replay();
    assert_eq!(
        (report.sent, report.waiting, report.flags_changed),
        (1, 0, false)
    );
    assert_eq!(
        fx.stores(),
        ["UID STORE 9 (UNCHANGEDSINCE 9) +FLAGS.SILENT (\\Flagged)"]
    );
    assert!(fx.on_server("INBOX").is_empty());
    assert_eq!(fx.flags("Archive", 1), ["\\Seen", "\\Flagged"]);
    assert_eq!(fx.local_flags(&alpha), (false, true));
    let (seen, flagged, revision): (bool, bool, Option<Vec<u8>>) = fx
        .store
        .connection()
        .query_row(
            "SELECT seen, flagged, modseq FROM message_copies WHERE mailbox = 'Archive'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!((seen, flagged, revision), (true, true, None));
}

#[test]
fn flags_follow_a_queued_move_and_undo_uses_the_same_queue() {
    let fx = Fixture::new();
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store
        .archive_thread(&fx.account.id, &alpha, "INBOX")
        .unwrap();
    fx.flag(&alpha, FlagChange::Unread);
    assert_eq!(fx.replay().sent, 2);
    assert_eq!(fx.on_server("Archive"), [(1, "Alpha".into())]);
    assert!(fx.flags("Archive", 1).is_empty());
    fx.store.undo(&fx.account.id).unwrap();
    assert_eq!(fx.replay().sent, 1);
    assert_eq!(fx.flags("Archive", 1), ["\\Seen"]);
    assert_eq!(
        fx.stores(),
        [
            "UID STORE 1 -FLAGS.SILENT (\\Seen)",
            "UID STORE 1 +FLAGS.SILENT (\\Seen)"
        ]
    );
}

#[test]
fn the_write_back_switch_gates_flags_and_nomodseq_uses_plain_store() {
    let fx = Fixture::with(Store::open_in_memory().unwrap(), flag_state(true));
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store.set_write_back(&fx.account.id, false).unwrap();
    fx.flag(&alpha, FlagChange::Star);
    assert!(fx.store.outbox(&fx.account.id).unwrap().is_empty());
    fx.store.set_write_back(&fx.account.id, true).unwrap();
    fx.flag(&alpha, FlagChange::Unstar);
    fx.store.set_write_back(&fx.account.id, false).unwrap();
    assert_eq!(fx.replay_as_window().sent, 0);
    fx.store.set_write_back(&fx.account.id, true).unwrap();
    assert_eq!(fx.replay_as_window().sent, 0);
    assert!(fx.stores().is_empty());

    fx.server.writes.lock().unwrap().nomodseq = true;
    fx.flag(&alpha, FlagChange::Read);
    fx.flag(&alpha, FlagChange::Star);
    assert_eq!(fx.replay_as_window().sent, 6);
    assert!(
        fx.stores()
            .iter()
            .all(|cmd| !cmd.contains("UNCHANGEDSINCE"))
    );
    let (modseq, seen, flagged, seen_handled): ([u8; 8], bool, bool, bool) = fx
        .store
        .connection()
        .query_row(
            "SELECT modseq, seen, flagged, seen_handled FROM message_copies WHERE uid = 4",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        (u64::from_be_bytes(modseq), seen, flagged, seen_handled),
        (4, true, true, true)
    );
}

fn sent_fixture() -> Fixture {
    Fixture::with(
        Store::open_in_memory().unwrap(),
        state_with(vec![
            mailbox("INBOX", "", 7, &[(1, "Alpha")]),
            mailbox("Filed mail", "\\Sent", 65, &[]),
        ]),
    )
}

const REPLY_MIME: &[u8] = b"From: Robin <c@x>\r\nTo: Ann <ann@x>\r\n\
Subject: Re: Alpha\r\nDate: Sat, 21 Nov 2026 10:00:00 +0000\r\n\
Message-ID: <reply@compose.fell>\r\nIn-Reply-To: <alpha@x>\r\n\
Content-Type: text/plain; charset=utf-8\r\n\r\nThanks for the update.\r\n";

fn record_reply(fixture: &Fixture, append: bool) -> ThreadId {
    let (thread, _) = fixture
        .store
        .record_sent_message(
            &fixture.account.id,
            "fixture-reply",
            &crate::MessageId::new("reply@compose.fell"),
            &[crate::Address {
                name: None,
                email: "hidden@example.com".into(),
            }],
            REPLY_MIME,
            append,
        )
        .unwrap();
    thread
}

#[test]
fn sent_reply_is_inline_before_sync_and_dedups_with_bcc_after_sync() {
    let fixture = sent_fixture();
    let parent = fixture.thread("INBOX", "Alpha");
    let thread = record_reply(&fixture, false);
    assert_eq!(thread, parent);
    let check = || {
        let messages = fixture
            .store
            .thread_messages(&fixture.account.id, &thread)
            .unwrap();
        assert_eq!(messages.len(), 2);
        let reply = messages
            .iter()
            .find(|message| message.headers.message_id.as_str() == "reply@compose.fell")
            .unwrap();
        assert_eq!(reply.folders, ["Filed mail"]);
        assert_eq!(
            reply.body_text.as_deref().unwrap().trim(),
            "Thanks for the update."
        );
        assert_eq!(reply.bcc[0].email, "hidden@example.com");
        assert!(!reply.unread);
    };
    check();
    // A new empty listing must keep the local message, even across UID reset.
    fixture.server.state.lock().unwrap().mailboxes[1].uidvalidity += 1;
    fixture.sync();
    check();
    fixture.deliver("Filed mail", 1, REPLY_MIME.to_vec());
    fixture.server.state.lock().unwrap().mailboxes[1].messages[0].flags = vec!["\\Seen".into()];
    fixture.sync();
    check();
    assert!(fixture.copy_recorded("Filed mail", 1));
    assert!(
        fixture
            .store
            .search(&fixture.account.id, "hidden")
            .unwrap()
            .hits
            .is_empty()
    );
}

#[test]
fn sent_append_recovers_a_lost_reply_without_a_second_append() {
    let fixture = sent_fixture();
    record_reply(&fixture, true);
    {
        let mut writes = fixture.server.writes.lock().unwrap();
        writes.lose_reply_to = Some("APPEND");
        // The first HEADER search succeeds but omits the stored copy.
        writes.empty_header_searches = 1;
    }
    let report = fixture.replay();
    assert!(report.sent_append_delayed);
    assert_eq!(report.waiting, 1);
    fixture.make_due();
    let report = fixture.replay();
    assert_eq!(report.sent, 1);
    assert!(!report.sent_append_delayed);
    assert_eq!(fixture.replay().sent, 0);
    assert_eq!(fixture.on_server("Filed mail").len(), 1);
    let state = fixture.server.state.lock().unwrap();
    let appended = &state.mailboxes[1].messages[0];
    assert_eq!(appended.flags, ["\\Seen"]);
    assert_eq!(appended.raw, REPLY_MIME);
    assert_eq!(
        state
            .commands
            .iter()
            .filter(|command| command.contains(" APPEND "))
            .count(),
        1
    );
}

#[test]
fn append_connection_failures_do_not_use_the_refusal_budget() {
    let fixture = sent_fixture();
    record_reply(&fixture, true);
    fixture.server.writes.lock().unwrap().close_on_login = true;
    for attempt in 0..=super::write_back::MAX_ATTEMPTS {
        fixture.make_due();
        let report = fixture.replay();
        assert!(report.interrupted.is_some());
        assert_eq!(report.sent_append_delayed, attempt == 0);
        assert!(report.dropped.is_empty());
        assert_eq!(report.waiting, 1);
        let row = &fixture.store.outbox(&fixture.account.id).unwrap()[0];
        assert_eq!(row.state, OutboxState::Pending);
        assert_eq!(row.attempts, 0);
        assert!(!row.sent);
        assert!(row.retry_unix > crate::outbox::now_unix());
    }
    {
        let mut writes = fixture.server.writes.lock().unwrap();
        writes.close_on_login = false;
        writes.lose_reply_to = Some("APPEND");
    }
    fixture.make_due();
    assert!(fixture.replay().interrupted.is_some());
    for _ in 0..=super::write_back::MAX_ATTEMPTS {
        fixture.server.writes.lock().unwrap().lose_reply_to = Some("SEARCH");
        fixture.make_due();
        let report = fixture.replay();
        assert!(report.interrupted.is_some());
        assert!(report.dropped.is_empty());
        assert_eq!(report.waiting, 1);
        let row = &fixture.store.outbox(&fixture.account.id).unwrap()[0];
        assert_eq!(row.attempts, 0);
        assert!(row.sent);
    }
    fixture.make_due();
    assert_eq!(fixture.replay().sent, 1);
    assert_eq!(fixture.on_server("Filed mail").len(), 1);
}

fn lose_sent_append(fixture: &Fixture) {
    record_reply(fixture, true);
    fixture
        .server
        .writes
        .lock()
        .unwrap()
        .lose_append_before_commit = true;
    assert!(fixture.replay().interrupted.is_some());
    fixture.make_due();
}

#[test]
fn sent_append_is_reissued_with_unchanged_uidnext() {
    let fixture = sent_fixture();
    lose_sent_append(&fixture);
    assert_eq!(fixture.replay().sent, 1);
    assert_eq!(fixture.on_server("Filed mail").len(), 1);
}

#[test]
fn sent_append_waits_for_uidnext_then_retries_an_interrupted_append() {
    let fixture = sent_fixture();
    record_reply(&fixture, true);
    fixture.server.state.lock().unwrap().mailboxes[1].omit_uidnext = true;
    fixture
        .server
        .writes
        .lock()
        .unwrap()
        .lose_append_before_commit = true;
    let append_commands = || {
        fixture
            .commands()
            .iter()
            .filter(|command| command.contains(" APPEND "))
            .count()
    };

    let report = fixture.replay();
    assert!(report.sent_append_delayed);
    assert_eq!(report.waiting, 1);
    assert!(report.interrupted.is_none());
    let row = &fixture.store.outbox(&fixture.account.id).unwrap()[0];
    assert_eq!(row.state, OutboxState::Pending);
    assert!(!row.sent);
    assert_eq!(row.attempts, 0);
    assert!(row.retry_unix > crate::outbox::now_unix());
    assert_eq!(append_commands(), 0);

    fixture.server.state.lock().unwrap().mailboxes[1].omit_uidnext = false;
    fixture.make_due();
    assert!(fixture.replay().interrupted.is_some());
    assert!(fixture.store.outbox(&fixture.account.id).unwrap()[0].sent);
    assert!(fixture.on_server("Filed mail").is_empty());

    fixture.make_due();
    assert_eq!(fixture.replay().sent, 1);
    assert_eq!(fixture.on_server("Filed mail").len(), 1);
    assert_eq!(append_commands(), 2);
}

#[test]
fn sent_append_leaves_new_arrivals_when_it_cannot_prove_absence() {
    let fixture = sent_fixture();
    lose_sent_append(&fixture);
    fixture.deliver(
        "Filed mail",
        3,
        b"Subject: Unrelated\r\nMessage-ID: <other@x>\r\n\r\n".to_vec(),
    );
    assert_unconfirmed_append_drops(&fixture);
    assert_eq!(fixture.on_server("Filed mail"), [(3, "Unrelated".into())]);
}

#[test]
fn sent_append_does_not_recreate_a_copy_deleted_after_a_lost_reply() {
    let (_dir, path) = write_back_db("sent-remote-delete");
    let mut fx = Fixture::with(
        Store::open(&path).unwrap(),
        state_with(vec![
            mailbox("INBOX", "", 7, &[(1, "Alpha")]),
            mailbox("Filed mail", "\\Sent", 65, &[]),
        ]),
    );
    let thread = record_reply(&fx, true);
    fx.server.writes.lock().unwrap().lose_reply_to = Some("APPEND");
    assert!(fx.replay().interrupted.is_some());
    {
        let mut state = fx.server.state.lock().unwrap();
        let sent = &mut state.mailboxes[1];
        assert_eq!(sent.messages[0].uid, 1);
        sent.messages.clear();
        sent.uidnext = Some(2);
    }

    drop(fx.store);
    fx.store = Store::open(&path).unwrap();
    assert_unconfirmed_append_drops(&fx);
    assert!(fx.on_server("Filed mail").is_empty());
    assert_eq!(
        fx.store
            .thread_messages(&fx.account.id, &thread)
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn a_sent_mailbox_reset_confirms_a_surviving_copy_without_appending() {
    let fixture = sent_fixture();
    let thread = record_reply(&fixture, true);
    fixture.server.writes.lock().unwrap().lose_reply_to = Some("APPEND");
    assert!(fixture.replay().interrupted.is_some());
    {
        let mut state = fixture.server.state.lock().unwrap();
        let sent = &mut state.mailboxes[1];
        assert_eq!(sent.messages[0].uid, 1);
        sent.uidvalidity += 1;
        sent.messages[0].uid = 42;
    }
    fixture.make_due();
    fixture.clear_commands();

    let report = fixture.replay_as_window();
    assert_eq!((report.sent, report.waiting), (1, 0));
    assert!(report.dropped.is_empty());
    assert!(
        fixture
            .commands()
            .iter()
            .any(|command| command.contains(" UID SEARCH "))
    );
    assert!(
        !fixture
            .commands()
            .iter()
            .any(|command| command.contains(" APPEND "))
    );
    assert_eq!(fixture.on_server("Filed mail"), [(42, "Re: Alpha".into())]);
    fixture.sync();
    assert!(fixture.copy_recorded("Filed mail", 42));
    assert_eq!(
        fixture
            .store
            .thread_messages(&fixture.account.id, &thread)
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn a_sent_mailbox_reset_drops_the_uncertain_append_with_a_notice() {
    let fixture = sent_fixture();
    lose_sent_append(&fixture);
    fixture.server.state.lock().unwrap().mailboxes[1].uidvalidity += 1;
    let report = fixture.replay_as_window();
    assert_eq!((report.sent, report.waiting), (0, 0));
    assert_eq!(report.dropped[0].kind, OutboxKind::AppendSent);
    assert_eq!(report.dropped[0].reason, DropReason::FolderReset);
    assert!(fixture.on_server("Filed mail").is_empty());
    assert_eq!(fixture.subjects("Filed mail"), ["Re: Alpha"]);
}

#[test]
fn a_missing_uidnext_drops_an_unconfirmed_append() {
    let fixture = sent_fixture();
    lose_sent_append(&fixture);
    fixture.server.state.lock().unwrap().mailboxes[1].omit_uidnext = true;
    assert_unconfirmed_append_drops(&fixture);
    assert!(fixture.on_server("Filed mail").is_empty());
}

#[test]
fn search_hits_without_an_exact_message_id_drop_an_unconfirmed_append() {
    let fixture = sent_fixture();
    lose_sent_append(&fixture);
    fixture.deliver(
        "Filed mail",
        1,
        b"Subject: Unrelated\r\nMessage-ID: <REPLY@compose.fell>\r\n\r\n".to_vec(),
    );
    assert_unconfirmed_append_drops(&fixture);
    assert_eq!(fixture.on_server("Filed mail").len(), 1);
}

#[test]
fn a_range_with_missing_headers_does_not_repeat_append() {
    let fixture = sent_fixture();
    lose_sent_append(&fixture);
    fixture.deliver(
        "Filed mail",
        1,
        b"Subject: Unrelated\r\nMessage-ID: <other@x>\r\n\r\n".to_vec(),
    );
    fixture.server.writes.lock().unwrap().omit_message_id_header = Some(1);
    assert_unconfirmed_append_drops(&fixture);
    assert_eq!(fixture.on_server("Filed mail").len(), 1);
}

#[test]
fn a_huge_uid_span_drops_an_unconfirmed_append_without_searching_the_range() {
    let fixture = sent_fixture();
    lose_sent_append(&fixture);
    fixture.server.state.lock().unwrap().mailboxes[1].uidnext = Some(u32::MAX);
    let before = fixture.commands().len();
    assert_unconfirmed_append_drops(&fixture);
    assert!(
        without_tags(&fixture.commands()[before..])
            .iter()
            .all(|command| !command.starts_with("UID SEARCH UID "))
    );
}

#[test]
fn too_many_search_hits_drop_an_unconfirmed_append_without_fetching_headers() {
    let fixture = sent_fixture();
    lose_sent_append(&fixture);
    fixture.server.state.lock().unwrap().mailboxes[1].uidnext = Some(2);
    fixture.server.writes.lock().unwrap().range_search_hits =
        Some(super::write_back::RECOVERY_UID_LIMIT + 1);
    let before = fixture.commands().len();
    assert_unconfirmed_append_drops(&fixture);
    let commands = without_tags(&fixture.commands()[before..]);
    assert!(
        commands
            .iter()
            .any(|command| command == "UID SEARCH UID 1:1")
    );
    assert!(
        commands
            .iter()
            .all(|command| !command.starts_with("UID FETCH "))
    );
}

#[test]
fn an_oversized_search_line_counts_as_a_check_and_disconnects() {
    let fixture = sent_fixture();
    lose_sent_append(&fixture);
    fixture.server.state.lock().unwrap().mailboxes[1].uidnext = Some(2);
    // Each UID adds two bytes, so the line exceeds the real 1 MiB cap.
    fixture.server.writes.lock().unwrap().range_search_hits = Some(512 * 1024);
    let before = fixture.commands().len();
    assert_unconfirmed_append_drops(&fixture);
    let recorded = fixture.commands();
    let commands = without_tags(&recorded[before..]);
    let check_count = super::write_back::MAX_APPEND_CHECKS as usize;
    assert_eq!(
        recorded[before..]
            .iter()
            .filter(|command| command.starts_with("LOGIN"))
            .count(),
        check_count,
    );
    assert_eq!(
        commands
            .iter()
            .filter(|command| *command == "UID SEARCH UID 1:1")
            .count(),
        check_count,
    );
    assert!(commands.iter().all(|command| command != "LOGOUT"));
}

fn assert_unconfirmed_append_drops(fixture: &Fixture) {
    for check in 1..=super::write_back::MAX_APPEND_CHECKS {
        fixture.make_due();
        let report = fixture.replay();
        let row = &fixture.store.outbox(&fixture.account.id).unwrap()[0];
        assert_eq!(row.attempts, 0);
        if check < super::write_back::MAX_APPEND_CHECKS {
            assert_eq!(report.waiting, 1);
            assert!(report.dropped.is_empty());
            assert_eq!(row.state, OutboxState::Pending);
            fixture.make_due();
            let pending = crate::outbox::pending_append(&fixture.store, row)
                .unwrap()
                .unwrap();
            assert_eq!(pending.checks, check);
        } else {
            assert_eq!(report.waiting, 0);
            assert_eq!(report.dropped[0].kind, OutboxKind::AppendSent);
            assert_eq!(report.dropped[0].reason, DropReason::UnconfirmedAppend);
            assert_eq!(row.state, OutboxState::Dropped);
        }
    }
    assert_eq!(
        fixture
            .commands()
            .iter()
            .filter(|command| command.contains(" APPEND "))
            .count(),
        1
    );
}

#[test]
fn sent_copy_survives_a_write_lock_past_both_old_save_attempts() {
    let (_temp, database) = write_back_db("sent-write-lock");
    let fixture = Fixture::with(
        Store::open(&database).unwrap(),
        state_with(vec![
            mailbox("INBOX", "", 7, &[(1, "Alpha")]),
            mailbox("Filed mail", "\\Sent", 65, &[]),
        ]),
    );
    let parent = fixture.thread("INBOX", "Alpha");
    fixture
        .store
        .connection()
        .busy_timeout(std::time::Duration::from_millis(20))
        .unwrap();
    let writer = rusqlite::Connection::open(database).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    // Establish that the same connection used for saving cannot take the
    // write lock. Keep the lock past the former local/queue-only timeouts.
    assert!(crate::store::immediate_transaction(fixture.store.connection()).is_err());
    let writer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        writer.execute_batch("COMMIT").unwrap();
    });
    let thread = record_reply(&fixture, true);
    writer.join().unwrap();
    assert_eq!(thread, parent);
    assert_eq!(fixture.store.outbox(&fixture.account.id).unwrap().len(), 1);
    assert_eq!(fixture.replay().sent, 1);
    assert_eq!(fixture.on_server("Filed mail").len(), 1);
}

#[test]
fn the_alias_sent_over_smtp_is_the_local_and_appended_from() {
    let fixture = sent_fixture();
    let account = &fixture.account.id;
    let mime = String::from_utf8(REPLY_MIME.to_vec())
        .unwrap()
        .replace("Robin <c@x>", "Studio <studio@example.com>")
        .into_bytes();
    let id = crate::MessageId::new("reply@compose.fell");
    fixture
        .store
        .claim_compose_send(account, "alias-reply", Some(id.as_str()))
        .unwrap();
    crate::smtp::tests::confirm_fixture_delivery(&fixture.backend.config, account, &mime).unwrap();
    let (_, local) = fixture
        .store
        .record_sent_message(account, "alias-reply", &id, &[], &mime, true)
        .unwrap();
    assert_eq!(local.headers.from.email, "studio@example.com");
    assert_eq!(fixture.replay().sent, 1);
    assert_eq!(
        fixture.server.state.lock().unwrap().mailboxes[1].messages[0].raw,
        mime
    );
}

#[test]
fn sent_copy_is_appended_after_smtp_even_if_sqlite_refuses_the_local_insert() {
    let fixture = sent_fixture();
    let account = &fixture.account.id;
    let id = crate::MessageId::new("reply@compose.fell");
    fixture
        .store
        .claim_compose_send(account, "fixture-reply", Some(id.as_str()))
        .unwrap();
    crate::smtp::tests::confirm_fixture_delivery(&fixture.backend.config, account, REPLY_MIME)
        .unwrap();
    fixture
        .store
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER reject_local_reply BEFORE INSERT ON messages
             WHEN NEW.message_id = 'reply@compose.fell' AND NEW.remote_id = ''
             BEGIN SELECT RAISE(ABORT, 'local insert failed'); END;",
        )
        .unwrap();
    assert!(
        fixture
            .store
            .record_sent_message(account, "fixture-reply", &id, &[], REPLY_MIME, true)
            .unwrap_err()
            .to_string()
            .contains("local insert failed")
    );
    let thread = fixture.thread("INBOX", "Alpha");
    assert_eq!(
        fixture
            .store
            .thread_messages(account, &thread)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(fixture.replay().sent, 1);
    {
        let state = fixture.server.state.lock().unwrap();
        assert_eq!(state.mailboxes[1].messages[0].raw, REPLY_MIME);
    }
    fixture.sync();
    assert!(fixture.copy_recorded("Filed mail", 1));
    assert_eq!(
        fixture
            .store
            .thread_messages(account, &thread)
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn sent_mime_with_bcc_is_not_queued_on_local_save_failure() {
    let fixture = sent_fixture();
    let mime = [b"Bcc:\r\n".as_slice(), REPLY_MIME].concat();
    assert!(
        fixture
            .store
            .record_sent_message(
                &fixture.account.id,
                "fixture-reply",
                &crate::MessageId::new("reply@compose.fell"),
                &[],
                &mime,
                true,
            )
            .is_err()
    );
    assert!(
        fixture
            .store
            .outbox(&fixture.account.id)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn refused_sent_append_leaves_local_reply_and_retries() {
    let fixture = sent_fixture();
    let message_id = crate::MessageId::new("reply@compose.fell");
    assert_eq!(
        fixture
            .store
            .claim_compose_send(
                &fixture.account.id,
                "fixture-reply",
                Some(message_id.as_str())
            )
            .unwrap(),
        None
    );
    let sent = crate::smtp::tests::confirm_fixture_delivery(
        &fixture.backend.config,
        &fixture.account.id,
        REPLY_MIME,
    );
    fixture.server.writes.lock().unwrap().refuse_append = true;
    let thread = record_reply(&fixture, true);
    let report = fixture.replay();
    assert!(report.sent_append_delayed);
    assert_eq!(report.waiting, 1);
    assert!(fixture.on_server("Filed mail").is_empty());
    let rows = fixture.store.outbox(&fixture.account.id).unwrap();
    assert_eq!(rows[0].state, OutboxState::Pending);
    assert_eq!(rows[0].attempts, 1);
    assert!(sent.is_ok());
    assert_eq!(
        fixture
            .store
            .load_compose_send(&fixture.account.id, "fixture-reply")
            .unwrap(),
        Some(crate::compose::SendLock::Sent)
    );
    assert_eq!(
        fixture
            .store
            .thread_messages(&fixture.account.id, &thread)
            .unwrap()
            .len(),
        2
    );
    assert_eq!(fixture.replay().sent, 0);

    fixture.server.writes.lock().unwrap().refuse_append = false;
    fixture.make_due();
    assert_eq!(fixture.replay().sent, 1);
    assert_eq!(fixture.replay().sent, 0);
    assert_eq!(fixture.on_server("Filed mail").len(), 1);
}

#[test]
fn server_mode_and_disabled_write_back_keep_only_the_local_sent_row() {
    let mut bridge = crate::AccountConfig::bridge(
        "c@x",
        "demo",
        crate::PasswordSource::Inline("fixture".into()),
    );
    bridge.write_back = true;
    for mode in [
        crate::SaveSent::Auto,
        crate::SaveSent::Server,
        crate::SaveSent::Append,
    ] {
        let fixture = sent_fixture();
        bridge.save_sent = mode;
        if mode == crate::SaveSent::Append {
            fixture
                .store
                .set_write_back(&fixture.account.id, false)
                .unwrap();
        }
        let thread = record_reply(&fixture, bridge.append_sent());
        assert_eq!(
            fixture
                .store
                .thread_messages(&fixture.account.id, &thread)
                .unwrap()
                .len(),
            2
        );
        assert!(
            fixture
                .store
                .outbox(&fixture.account.id)
                .unwrap()
                .is_empty()
        );
        assert_eq!(fixture.replay().sent, 0);
        assert!(
            fixture
                .commands()
                .iter()
                .all(|command| !command.contains(" APPEND "))
        );
    }
}

const SERVER_DRAFTS: &str = "Work in progress";

fn draft_fixture(store: Store) -> Fixture {
    Fixture::with(
        store,
        state_with(vec![
            mailbox("INBOX", "", 7, &[(1, "Alpha")]),
            mailbox(SERVER_DRAFTS, "\\Drafts", 64, &[]),
            mailbox("Filed mail", "\\Sent", 65, &[]),
        ]),
    )
}

fn draft_appends(fixture: &Fixture) -> usize {
    fixture
        .commands()
        .iter()
        .filter(|command| command.contains(" APPEND "))
        .count()
}

fn draft_hub(home: &std::path::Path, fixture: &Fixture) -> crate::compose::DraftHub {
    use crate::compose::{DraftFields, DraftHub, DraftSession};
    let db = fixture.store.db_path().unwrap();
    let account = fixture.account.id.clone();
    let folder = DraftSession::start_in(
        home,
        "draft-test",
        account.clone(),
        DraftFields {
            from: fixture.account.email.clone(),
            to: vec!["Avery <avery@example.test>".into()],
            bcc: vec!["Taylor <taylor@example.test>".into()],
            subject: "Weekly notes".into(),
            ..DraftFields::default()
        },
        "",
        db,
    )
    .unwrap();
    let mut session = DraftSession::open_with_store(&folder, account, &fixture.store).unwrap();
    session.bind_store(db);
    let hub = DraftHub::new();
    hub.on_server_draft_queued(fixture.account.id.clone(), || {});
    hub.insert(session);
    hub
}

fn wait_for_draft(hub: &crate::compose::DraftHub) {
    hub.with_session("draft-test", |session| session.save_waiter())
        .flatten()
        .unwrap()
        .wait()
        .unwrap();
}

fn set_draft_body(hub: &crate::compose::DraftHub, body: String) {
    hub.with_session("draft-test", |session| session.set_body_from_user(body))
        .unwrap();
}

#[test]
fn server_draft_debounce_close_and_sync_deduplicate() {
    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    // An agent can request an editor reveal without authorizing IMAP.
    hub.with_session("draft-test", |session| session.request_send())
        .unwrap();
    hub.note_shown("draft-test");
    hub.poll_server_draft("draft-test", 0);
    hub.poll_server_draft("draft-test", 6000);
    wait_for_draft(&hub);
    assert_eq!(fx.replay().sent, 0);
    assert!(hub.show("draft-test"));

    for edit in 0..20 {
        set_draft_body(&hub, format!("# Notes\n\nEdit {edit}"));
        hub.poll_server_draft("draft-test", 7000 + edit * 250);
        assert_eq!(fx.replay().sent, 0);
    }
    hub.poll_server_draft("draft-test", 17_000);
    wait_for_draft(&hub);
    let receipt = || {
        hub.with_session("draft-test", |session| session.save_receipt())
            .flatten()
    };
    let Some(crate::compose::SaveReceipt::Server(digest)) = receipt() else {
        panic!("save receipt must identify the pending draft content");
    };
    let status = || {
        fx.store
            .server_draft_save_status(&fx.account.id, "draft-test", &digest)
            .unwrap()
    };
    assert_eq!(status(), None);
    assert_eq!(fx.replay().sent, 1);
    assert_eq!(status(), Some(crate::compose::DraftSaveStatus::Server));
    assert_eq!(fx.on_server(SERVER_DRAFTS), [(1, "Weekly notes".into())]);
    assert_eq!(fx.flags(SERVER_DRAFTS, 1), ["\\Draft", "\\Seen"]);
    fx.sync();
    assert!(fx.subjects(SERVER_DRAFTS).is_empty());
    assert_eq!(
        fx.store
            .unsent_compose_drafts(&fx.account.id)
            .unwrap()
            .len(),
        1
    );

    set_draft_body(&hub, "Edited again before close".into());
    assert_eq!(
        receipt(),
        None,
        "an edit immediately invalidates the saved receipt"
    );
    hub.note_hidden("draft-test");
    wait_for_draft(&hub);
    assert_eq!(fx.replay().sent, 1);
    assert_eq!(fx.on_server(SERVER_DRAFTS), [(2, "Weekly notes".into())]);
    assert_eq!(draft_appends(&fx), 2);
    assert!(
        fx.commands()
            .iter()
            .any(|cmd| cmd.ends_with("UID EXPUNGE 1"))
    );
    assert!(!fx.commands().iter().any(|cmd| cmd.ends_with(" EXPUNGE")));
}

#[test]
fn a_reply_draft_round_trips_with_theme_neutral_html() {
    use crate::compose::{DraftHub, DraftSession, ReplyKind, start_reply};
    use mail_parser::MessageParser;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("mail.db");
    let fx = draft_fixture(Store::open(&db).unwrap());
    let account = &fx.account.id;
    let parent = fx
        .store
        .message(account, &crate::MessageId::new("alpha@x"))
        .unwrap()
        .unwrap();
    let mut start = start_reply(
        ReplyKind::Reply,
        &parent,
        &fx.account.email,
        &[],
        &crate::FolderRoles::default(),
    );
    start.parts.set_quote_excerpt(
        &parent,
        0,
        &[crate::compose::QuoteLine {
            depth: 0,
            text: "Plans for café & lunch\t\tNoon".into(),
        }],
        &[crate::compose::QuoteBlock::Table {
            depth: 0,
            header: false,
            grid: fell_render::QuoteTable::excerpt(
                0..1,
                0..3,
                [(0, "Plans for café & lunch"), (2, "Noon")].map(|(column, text)| {
                    fell_render::QuoteTableCell {
                        position: fell_render::QuoteCellPosition::new(0, column, 1, 1),
                        value: text.into(),
                    }
                }),
            )
            .unwrap(),
        }],
    );
    let folder = DraftSession::start_reply_in(
        &dir.path().join("drafts"),
        "draft-test",
        account.clone(),
        start.fields,
        "",
        &start.parts,
        &db,
    )
    .unwrap();
    let mut session = DraftSession::open_with_store(&folder, account.clone(), &fx.store).unwrap();
    session.bind_store(&db);
    let hub = DraftHub::new();
    hub.on_server_draft_queued(account.clone(), || {});
    hub.insert(session);
    assert!(hub.show("draft-test"));
    hub.note_shown("draft-test");
    let body = "Ça marche. [Map](https://example.test/map) with `route`.\n\n\
                > Take the west road.\n\n```\nroute --west\n```\n";
    set_draft_body(&hub, body.into());
    let outgoing = hub
        .with_session("draft-test", |session| {
            session.mark_seen();
            session.prepare_send().unwrap()
        })
        .unwrap();
    hub.note_hidden("draft-test");
    wait_for_draft(&hub);
    assert_eq!(fx.replay().sent, 1);

    let appended = {
        let state = fx.server.state.lock().unwrap();
        let drafts = state
            .mailboxes
            .iter()
            .find(|m| m.name == SERVER_DRAFTS)
            .unwrap();
        let [draft] = drafts.messages.as_slice() else {
            panic!("expected one appended draft");
        };
        draft.raw.clone()
    };
    let parser = MessageParser::new();
    let message = parser.parse(&appended).unwrap();
    let html = message.body_html(0).unwrap();
    assert!(
        !html.contains("color:#") && !html.contains("background:"),
        "{html}"
    );
    assert!(html.contains(r#"style="color:inherit;text-decoration:underline">Map</a>"#));
    assert!(html.contains(r#"border-left:3px solid currentColor">"#));
    assert!(html.contains("<code>route --west"));
    assert!(html.contains("<blockquote data-fell-structured-quote>"));

    let config = fx.account_config();
    let fresh = Store::open_in_memory().unwrap();
    fresh.configure_connection(&config).unwrap();
    sync_once(&fx.account, &fx.backend, &fresh).unwrap();
    let threads = fresh.threads_in_folder(account, SERVER_DRAFTS).unwrap();
    let [thread] = threads.as_slice() else {
        panic!("expected one draft thread, got {threads:?}");
    };
    let id = config
        .import_server_draft(&fresh, &thread.thread_id, "imported-reply")
        .unwrap();
    let imported = fresh.load_compose(&id).unwrap().unwrap();
    assert_eq!(imported.body, body);
    assert_eq!(imported.reply, start.parts);

    assert_eq!(
        message.body_text(0).unwrap().replace("\r\n", "\n"),
        outgoing.plain
    );
    let sent = parser.parse(&outgoing.mime).unwrap();
    assert_eq!(
        sent.body_text(0).unwrap().replace("\r\n", "\n"),
        outgoing.plain.strip_suffix('\n').unwrap(),
    );
    let html = sent.body_html(0).unwrap();
    for rule in [
        "color:#222",
        "color:#444",
        "color:#1a56db",
        "background:#f6f6f6",
    ] {
        assert!(html.contains(rule), "missing {rule} in {html}");
    }
}

#[test]
fn server_draft_import_round_trips_and_confirmed_send_cleans_up() {
    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let mut config = fx.account_config();
    config.name = "Caleb".into();
    config.identities = vec![crate::Identity {
        address: "studio@example.test".into(),
        name: "Studio".into(),
        signature: Some("**Studio**\nField office".into()),
    }];
    let mime = b"From: Robin <studio@example.test>\r\nTo: Avery <avery@example.test>\r\n\
        Cc: Blake <blake@example.test>\r\nBcc: Taylor <taylor@example.test>\r\n\
        Subject: Field notes\r\nMessage-ID: <remote-draft@example.test>\r\n\
        MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=notes\r\n\r\n\
        --notes\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n# Field notes\r\n\r\nTwo routes.\r\n\r\n-- \r\n**Studio**\r\nField office\r\n\
        --notes\r\nContent-Type: application/octet-stream\r\n\
        Content-Disposition: attachment; filename=map.txt\r\n\
        Content-Transfer-Encoding: base64\r\n\r\nbWFw\r\n--notes--\r\n";
    fx.deliver(SERVER_DRAFTS, 1, mime.to_vec());
    fx.sync();
    let thread = fx.thread(SERVER_DRAFTS, "Field notes");
    let id = config
        .import_server_draft(&fx.store, &thread, "imported-draft")
        .unwrap();
    let stored = fx.store.load_compose(&id).unwrap().unwrap();
    assert_eq!(stored.fields.from, "Studio <studio@example.test>");
    assert_eq!(stored.identities, ["c@x", "studio@example.test"]);
    assert_eq!(stored.fields.to, ["Avery <avery@example.test>"]);
    assert_eq!(stored.fields.cc, ["Blake <blake@example.test>"]);
    assert_eq!(stored.fields.bcc, ["Taylor <taylor@example.test>"]);
    assert_eq!(stored.fields.subject, "Field notes");
    assert_eq!(
        stored.body,
        "# Field notes\n\nTwo routes.\n\n-- \n**Studio**\nField office\n"
    );
    assert_eq!(
        stored.managed_signature.as_deref(),
        Some("-- \n**Studio**\nField office\n")
    );
    assert_eq!(stored.files[0].display_name, "map.txt");
    assert_eq!(stored.files[0].bytes, b"map");
    assert!(fx.subjects(SERVER_DRAFTS).is_empty());
    fx.sync();
    assert!(fx.subjects(SERVER_DRAFTS).is_empty());

    // Exercise the same confirmation transaction as the editor after SMTP.
    fx.store
        .record_sent_message(
            &fx.account.id,
            &id,
            &crate::MessageId::new("reply@compose.fell"),
            &[],
            REPLY_MIME,
            false,
        )
        .unwrap();
    assert_eq!(fx.replay().sent, 1);
    assert!(fx.on_server(SERVER_DRAFTS).is_empty());
    assert_eq!(draft_appends(&fx), 0);
}

#[test]
fn server_draft_recovers_a_crash_before_cleanup_and_a_lost_append_reply() {
    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    let queue = |body: &str| {
        assert!(hub.show("draft-test"));
        hub.note_shown("draft-test");
        set_draft_body(&hub, body.into());
        hub.note_hidden("draft-test");
        wait_for_draft(&hub);
    };
    queue("Original");
    assert_eq!(fx.replay().sent, 1);

    queue("Replacement");
    fx.server.writes.lock().unwrap().lose_before_store = true;
    assert!(fx.replay().interrupted.is_some());
    assert_eq!(fx.on_server(SERVER_DRAFTS).len(), 2);
    let pending = fx.store.outbox(&fx.account.id).unwrap().pop().unwrap();
    assert_eq!(pending.placed_uid, Some(2));
    fx.sync();
    assert!(fx.subjects(SERVER_DRAFTS).is_empty());
    queue("Saved after restart");
    fx.make_due();
    assert_eq!(fx.replay().sent, 2);
    assert_eq!(fx.on_server(SERVER_DRAFTS), [(3, "Weekly notes".into())]);
    assert_eq!(draft_appends(&fx), 3);

    queue("Saved with a missing APPEND reply");
    {
        let mut writes = fx.server.writes.lock().unwrap();
        writes.lose_reply_to = Some("APPEND");
        writes.empty_header_searches = 1;
    }
    assert!(fx.replay().interrupted.is_some());
    assert_eq!(fx.on_server(SERVER_DRAFTS).len(), 2);
    fx.make_due();
    assert_eq!(fx.replay().sent, 1);
    assert_eq!(fx.on_server(SERVER_DRAFTS), [(4, "Weekly notes".into())]);
    assert_eq!(draft_appends(&fx), 4);
    assert!(
        fx.commands()
            .iter()
            .any(|cmd| cmd.contains("UID SEARCH UID 4:4"))
    );
}

#[test]
fn server_draft_write_back_off_and_cleanup_without_uidplus() {
    use crate::compose::{DraftSaveStatus, SaveReceipt};

    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    let queue = |body: &str| {
        hub.show("draft-test");
        hub.note_shown("draft-test");
        set_draft_body(&hub, body.into());
        hub.note_hidden("draft-test");
        wait_for_draft(&hub);
    };
    let status = || {
        let Some(SaveReceipt::Server(digest)) = hub
            .with_session("draft-test", |session| session.save_receipt())
            .flatten()
        else {
            panic!("missing save receipt");
        };
        fx.store
            .server_draft_save_status(&fx.account.id, "draft-test", &digest)
            .unwrap()
    };
    fx.server.writes.lock().unwrap().uidplus = false;
    fx.store.set_write_back(&fx.account.id, false).unwrap();
    queue("Local only");
    assert_eq!(
        hub.with_session("draft-test", |session| session.save_receipt())
            .flatten(),
        Some(crate::compose::SaveReceipt::Local),
    );
    assert_eq!(fx.replay().sent, 0);
    assert_eq!(draft_appends(&fx), 0);
    fx.store.set_write_back(&fx.account.id, true).unwrap();
    // A previous Trash purge already showed the capability notice.
    assert!(
        !crate::outbox::note_capability_missing(
            &fx.store,
            &fx.account.id,
            crate::outbox::Capability::UidPlus,
            true,
        )
        .unwrap()
    );
    queue("Server support required");
    assert_eq!(
        fx.replay_as_window().dropped[0].reason,
        DropReason::DraftAppendUnavailable
    );
    assert_eq!(
        fx.store.write_back_status(&fx.account.id, false).unwrap(),
        Default::default()
    );
    assert_eq!(draft_appends(&fx), 0);
    assert_eq!(status(), Some(DraftSaveStatus::Local));
    // A read session may see a different CAPABILITY response.
    fx.server.writes.lock().unwrap().uidplus = true;
    fx.sync();
    fx.server.writes.lock().unwrap().uidplus = false;
    queue("Still local");
    assert!(fx.replay_as_window().dropped.is_empty());
    assert_eq!(status(), Some(DraftSaveStatus::Local));

    fx.server.writes.lock().unwrap().uidplus = true;
    queue("First server copy");
    assert_eq!(fx.replay().sent, 1);
    fx.deliver(SERVER_DRAFTS, 50, REPLY_MIME.to_vec());
    fx.server.writes.lock().unwrap().uidplus = false;
    fx.clear_commands();
    queue("Updated");
    let report = fx.replay_as_window();
    assert_eq!(report.dropped[0].reason, DropReason::DraftAppendUnavailable);
    assert!(!report.draft_copy_placed);
    assert_eq!(status(), Some(DraftSaveStatus::Local));
    assert_eq!(draft_appends(&fx), 0);

    fx.store
        .discard_compose_drafts(&fx.account.id, &["draft-test".into()])
        .unwrap();
    let report = fx.replay_as_window();
    assert_eq!(report.dropped[0].reason, DropReason::DraftCleanup);
    assert_eq!(fx.on_server(SERVER_DRAFTS).len(), 2);
    for uid in [1, 50] {
        assert!(
            !fx.flags(SERVER_DRAFTS, uid)
                .contains(&"\\Deleted".to_string())
        );
    }
    assert!(
        !fx.commands()
            .iter()
            .any(|line| { line.contains(" UID STORE ") || line.contains(" EXPUNGE") })
    );
    fx.sync();
    assert!(fx.subjects(SERVER_DRAFTS).contains(&"Weekly notes".into()));
    fx.store.undo(&fx.account.id).unwrap();
    fx.sync();
    assert!(!fx.subjects(SERVER_DRAFTS).contains(&"Weekly notes".into()));
    let local = fx.store.unsent_compose_drafts(&fx.account.id).unwrap();
    assert_eq!(local.len(), 1);
    assert_eq!(local[0].subject, "Weekly notes");
    assert_eq!(local[0].body.trim(), "Updated");
    assert_eq!(
        crate::outbox::drafts::local_id(
            fx.store.connection(),
            &fx.account.id,
            &crate::outbox::drafts::Copy {
                mailbox: SERVER_DRAFTS.into(),
                validity: 64,
                uid: 1
            },
        )
        .unwrap()
        .as_deref(),
        Some("draft-test")
    );
    assert_eq!(fx.replay().sent, 0);
}

#[test]
fn server_draft_edit_uploads_after_lookup_exhaustion_even_when_search_is_refused() {
    use crate::compose::{DraftSaveStatus, SaveReceipt};
    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    let status = || {
        let Some(SaveReceipt::Server(digest)) = hub
            .with_session("draft-test", |session| session.save_receipt())
            .flatten()
        else {
            panic!("missing save receipt");
        };
        fx.store
            .server_draft_save_status(&fx.account.id, "draft-test", &digest)
            .unwrap()
    };
    queue_draft_body(&hub, "Original");
    assert_eq!(fx.replay().sent, 1);
    queue_draft_body(&hub, "Unconfirmed");
    {
        let mut writes = fx.server.writes.lock().unwrap();
        writes.lose_reply_to = Some("APPEND");
        writes.refuse_search = true;
    }
    assert!(fx.replay().interrupted.is_some());
    for _ in 0..super::write_back::MAX_APPEND_CHECKS {
        fx.make_due();
        assert_eq!(fx.replay().sent, 0);
    }
    assert_eq!(status(), Some(DraftSaveStatus::ServerFailed));
    assert_eq!(draft_appends(&fx), 2);
    assert_eq!(fx.on_server(SERVER_DRAFTS).len(), 2);
    assert!(hub.show("draft-test"));
    hub.note_shown("draft-test");
    set_draft_body(&hub, "Edit after the lookup failed".into());
    hub.poll_server_draft("draft-test", 0);
    hub.poll_server_draft("draft-test", 6_000);
    wait_for_draft(&hub);
    assert_eq!(status(), Some(DraftSaveStatus::ServerRetrying));
    let report = fx.replay();
    assert_eq!(report.sent, 1);
    assert!(report.draft_append_recovered);
    assert_eq!(status(), Some(DraftSaveStatus::Server));
    assert_eq!(draft_appends(&fx), 3);
    assert_eq!(
        fx.on_server(SERVER_DRAFTS),
        [(2, "Weekly notes".into()), (3, "Weekly notes".into())]
    );
    let state = fx.server.state.lock().unwrap();
    let latest = state.mailboxes[1]
        .messages
        .iter()
        .find(|message| message.uid == 3)
        .unwrap();
    assert!(String::from_utf8_lossy(&latest.raw).contains("Edit after the lookup failed"));
    drop(state);
    fx.sync();
    assert!(fx.subjects(SERVER_DRAFTS).is_empty());
}

#[test]
fn server_draft_import_keeps_html_only_text_and_filters_header_controls() {
    let fx = draft_fixture(Store::open_in_memory().unwrap());
    let mime = "From: Other sender <other@example.test>\r\n\
        To: =?UTF-8?Q?Av=E2=80=AEery?= <avery@example.test>\r\n\
        Subject: =?UTF-8?Q?F=E2=80=AEield_notes?=\r\n\
        Message-ID: <html-draft@example.test>\r\n\
        MIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
        <h1>Field notes</h1><p>Two <strong>routes</strong> &amp; a map.</p>";
    fx.deliver(SERVER_DRAFTS, 1, mime.as_bytes().to_vec());
    fx.sync();
    let thread = fx.thread(SERVER_DRAFTS, "F\u{202e}ield notes");
    let id = fx
        .account_config()
        .import_server_draft(&fx.store, &thread, "imported-draft")
        .unwrap();
    let stored = fx.store.load_compose(&id).unwrap().unwrap();
    assert_eq!(stored.body, "# Field notes\n\nTwo **routes** & a map.");
    assert_eq!(stored.fields.subject, "Field notes");
    assert_eq!(stored.fields.to, ["Avery <avery@example.test>"]);
    assert_eq!(stored.fields.from, "c@x");
    assert!(fx.subjects(SERVER_DRAFTS).is_empty());
}

#[test]
fn server_draft_with_uneditable_html_stays_on_the_server_and_in_drafts() {
    let fx = draft_fixture(Store::open_in_memory().unwrap());
    let mime = b"From: Reader <c@x>\r\nSubject: Image-only draft\r\n\
        Message-ID: <image-draft@example.test>\r\n\
        MIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
        <img src=\"https://example.test/map.png\">";
    fx.deliver(SERVER_DRAFTS, 1, mime.to_vec());
    fx.sync();
    let thread = fx.thread(SERVER_DRAFTS, "Image-only draft");
    let err = fx
        .account_config()
        .import_server_draft(&fx.store, &thread, "imported-draft")
        .unwrap_err();
    assert!(matches!(err, crate::Error::DraftBodyUnavailable), "{err}");
    assert!(fx.store.load_compose("imported-draft").unwrap().is_none());
    assert_eq!(fx.subjects(SERVER_DRAFTS), ["Image-only draft"]);
    assert_eq!(
        fx.on_server(SERVER_DRAFTS),
        [(1, "Image-only draft".into())]
    );
}

fn queue_draft_body(hub: &crate::compose::DraftHub, body: &str) {
    assert!(hub.show("draft-test"));
    hub.note_shown("draft-test");
    set_draft_body(hub, body.into());
    hub.note_hidden("draft-test");
    wait_for_draft(hub);
}

#[test]
fn server_draft_undo_cancels_a_pending_delete_without_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    queue_draft_body(&hub, "Original");
    assert_eq!(fx.replay().sent, 1);

    fx.store
        .discard_compose_drafts(&fx.account.id, &["draft-test".into()])
        .unwrap();
    assert!(
        fx.store
            .unsent_compose_drafts(&fx.account.id)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        fx.store
            .outbox(&fx.account.id)
            .unwrap()
            .iter()
            .filter(|entry| entry.state == OutboxState::Pending)
            .map(|entry| entry.kind)
            .collect::<Vec<_>>(),
        [OutboxKind::DeleteDraft]
    );

    fx.store.undo(&fx.account.id).unwrap();
    assert_eq!(
        fx.store
            .unsent_compose_drafts(&fx.account.id)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(fx.replay().sent, 0);
    assert_eq!(fx.on_server(SERVER_DRAFTS), [(1, "Weekly notes".into())]);
    assert!(!fx.commands().iter().any(|cmd| cmd.contains("UID EXPUNGE")));
}

fn assert_undo_replaces_server_draft(fx: &Fixture) {
    fx.store
        .discard_compose_drafts(&fx.account.id, &["draft-test".into()])
        .unwrap();
    assert_eq!(fx.replay().sent, 1);
    assert!(fx.on_server(SERVER_DRAFTS).is_empty());

    fx.store.undo(&fx.account.id).unwrap();
    assert_eq!(
        fx.store
            .outbox(&fx.account.id)
            .unwrap()
            .iter()
            .filter(|entry| entry.state == OutboxState::Pending)
            .map(|entry| entry.kind)
            .collect::<Vec<_>>(),
        [OutboxKind::AppendDraft],
    );
    assert_eq!(fx.replay().sent, 1);
    assert_eq!(fx.on_server(SERVER_DRAFTS), [(2, "Weekly notes".into())]);
}

#[test]
fn server_draft_undo_after_expunge_replaces_the_saved_copy_without_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    queue_draft_body(&hub, "Original");
    assert_eq!(fx.replay().sent, 1);

    assert_undo_replaces_server_draft(&fx);
    let state = fx.server.state.lock().unwrap();
    assert!(String::from_utf8_lossy(&state.mailboxes[1].messages[0].raw).contains("Original"));
}

#[test]
fn server_draft_undo_after_expunge_keeps_all_stored_files_past_the_send_limit() {
    use crate::compose::ResolvedFile;
    use std::fmt::Write as _;

    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    queue_draft_body(&hub, "Original");
    assert_eq!(fx.replay().sent, 1);

    let mut draft = fx.store.load_compose("draft-test").unwrap().unwrap();
    let mut review = fx.store.load_compose_review("draft-test").unwrap().unwrap();
    // This revision already has every file saved. Sending it would still
    // require removing an attachment, but undo should restore the draft.
    let mut declared = String::from("attachments:");
    for number in 1..=21 {
        let path = format!("attachment-{number}.txt");
        write!(declared, "\n  - path: {path}").unwrap();
        draft.files.push(ResolvedFile {
            path: path.clone(),
            display_name: path,
            bytes: b"saved bytes".to_vec(),
            inline: false,
        });
    }
    assert!(review.text.contains("attachments: []"));
    review.text = review.text.replace("attachments: []", &declared);
    fx.store
        .save_compose_parts(&draft, Some(&draft.files), Some(&review))
        .unwrap();

    assert_undo_replaces_server_draft(&fx);
    let state = fx.server.state.lock().unwrap();
    let mime = String::from_utf8_lossy(&state.mailboxes[1].messages[0].raw);
    assert!(mime.contains("attachment-21.txt"));
}

#[test]
fn server_draft_undo_after_expunge_uses_saved_fields_when_review_cannot_parse() {
    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    queue_draft_body(&hub, "Original");
    assert_eq!(fx.replay().sent, 1);

    let draft = fx.store.load_compose("draft-test").unwrap().unwrap();
    let mut review = fx.store.load_compose_review("draft-test").unwrap().unwrap();
    assert!(review.text.contains("subject:"));
    review.text = review.text.replacen("subject:", "subject: [", 1);
    assert!(draft.files.is_empty());
    fx.store
        .save_compose_parts(&draft, None, Some(&review))
        .unwrap();

    assert_undo_replaces_server_draft(&fx);
    let state = fx.server.state.lock().unwrap();
    let mime = String::from_utf8_lossy(&state.mailboxes[1].messages[0].raw);
    assert!(mime.contains("Original"));
}

#[test]
fn server_draft_undo_saves_even_while_an_older_append_is_in_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    queue_draft_body(&hub, "Original");
    fx.server.writes.lock().unwrap().lose_reply_to = Some("APPEND");
    assert!(fx.replay().interrupted.is_some());

    fx.store
        .discard_compose_drafts(&fx.account.id, &["draft-test".into()])
        .unwrap();
    fx.store.undo(&fx.account.id).unwrap();
    queue_draft_body(&hub, "Original");

    fx.make_due();
    assert_eq!(fx.replay().sent, 1);
    assert_eq!(fx.on_server(SERVER_DRAFTS), [(1, "Weekly notes".into())]);
}

#[test]
fn server_draft_discard_with_write_back_off_reveals_the_original_on_sync() {
    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    queue_draft_body(&hub, "Original");
    assert_eq!(fx.replay().sent, 1);
    fx.sync();
    assert!(fx.subjects(SERVER_DRAFTS).is_empty());

    fx.store.set_write_back(&fx.account.id, false).unwrap();
    fx.store
        .discard_compose_drafts(&fx.account.id, &["draft-test".into()])
        .unwrap();
    assert!(
        fx.store
            .outbox(&fx.account.id)
            .unwrap()
            .iter()
            .all(|entry| entry.state != OutboxState::Pending)
    );
    fx.sync();
    assert_eq!(fx.subjects(SERVER_DRAFTS), ["Weekly notes"]);
    assert_eq!(fx.on_server(SERVER_DRAFTS), [(1, "Weekly notes".into())]);

    fx.store.undo(&fx.account.id).unwrap();
    assert!(fx.subjects(SERVER_DRAFTS).is_empty());
    fx.store.set_write_back(&fx.account.id, true).unwrap();
    queue_draft_body(&hub, "Original");
    assert_eq!(fx.replay().sent, 0);
    assert_eq!(fx.on_server(SERVER_DRAFTS), [(1, "Weekly notes".into())]);

    fx.store.set_write_back(&fx.account.id, false).unwrap();
    fx.store
        .discard_compose_drafts(&fx.account.id, &["draft-test".into()])
        .unwrap();
    fx.store.undo(&fx.account.id).unwrap();
    assert!(
        crate::outbox::drafts::rescan_mailboxes(fx.store.connection(), &fx.account.id)
            .unwrap()
            .is_empty()
    );
    fx.sync();
    assert!(fx.subjects(SERVER_DRAFTS).is_empty());
}

#[test]
fn server_draft_read_only_cleanup_exhausts_its_budget_and_releases_later_saves() {
    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    queue_draft_body(&hub, "Original");
    assert_eq!(fx.replay().sent, 1);
    queue_draft_body(&hub, "Replacement");

    fx.server.writes.lock().unwrap().read_only_mailbox = Some(SERVER_DRAFTS.into());
    assert_eq!(fx.replay().sent, 0);
    assert_eq!(draft_appends(&fx), 2);
    queue_draft_body(&hub, "Another revision");
    for _ in 1..super::write_back::MAX_ATTEMPTS - 1 {
        fx.make_due();
        let report = fx.replay();
        assert!(report.dropped.is_empty());
        assert_eq!(draft_appends(&fx), 2);
    }
    fx.make_due();
    let report = fx.replay();
    assert_eq!(report.dropped.len(), 1);
    assert_eq!(report.dropped[0].reason, DropReason::DraftCleanup);
    assert_eq!(draft_appends(&fx), 3);

    fx.server.writes.lock().unwrap().read_only_mailbox = None;
    fx.make_due();
    assert_eq!(fx.replay().sent, 1);
    assert_eq!(
        fx.on_server(SERVER_DRAFTS),
        [(1, "Weekly notes".into()), (3, "Weekly notes".into())]
    );
    fx.sync();
    assert_eq!(fx.subjects(SERVER_DRAFTS), ["Weekly notes"]);
}

#[test]
fn server_draft_cleanup_of_an_already_expunged_uid_does_not_stall() {
    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    queue_draft_body(&hub, "Original");
    assert_eq!(fx.replay().sent, 1);
    queue_draft_body(&hub, "Replacement");
    fx.server.writes.lock().unwrap().refuse_store_uid = Some(1);
    assert_eq!(fx.replay().sent, 0);
    fx.server.state.lock().unwrap().mailboxes[1]
        .messages
        .retain(|message| message.uid != 1);

    queue_draft_body(&hub, "Another revision");
    fx.make_due();
    let report = fx.replay();
    assert_eq!(report.sent, 2);
    assert!(report.dropped.is_empty());
    assert_eq!(fx.on_server(SERVER_DRAFTS), [(3, "Weekly notes".into())]);
}

#[test]
fn server_draft_rescan_keeps_the_floor_after_an_interrupted_mailbox_walk() {
    let _windows = super::set_windows(super::Windows {
        first: 2,
        window: 2,
        inbox_head: 2,
        sent_head: 2,
        other_head: 2,
    });
    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    queue_draft_body(&hub, "Original");
    assert_eq!(fx.replay().sent, 1);
    fx.sync();
    for uid in 2..=8 {
        let mime = format!("Subject: Other draft {uid}\r\nMessage-ID: <draft-{uid}@x>\r\n\r\nBody");
        fx.deliver(SERVER_DRAFTS, uid, mime.into_bytes());
    }
    fx.store.set_write_back(&fx.account.id, false).unwrap();
    fx.store
        .discard_compose_drafts(&fx.account.id, &["draft-test".into()])
        .unwrap();

    let store = &fx.store;
    let account = &fx.account.id;
    let checkpoint = |cursor: Option<&crate::SyncCursor>| {
        super::decode_cursor(cursor)
            .into_iter()
            .find(|(name, _)| name == SERVER_DRAFTS)
            .map(|(_, state)| state)
    };
    let cursor = store.sync_cursor_for_pass(account).unwrap();
    assert!(checkpoint(cursor.as_ref()).is_none());
    let known =
        |mailbox: &str, validity, range| store.stored_uids(account, mailbox, validity, range);
    let stopped = fx
        .backend
        .sync_changes(cursor.as_ref(), &known, &mut |delta| {
            store.apply_delta(account, &delta)?;
            if checkpoint(delta.cursor.as_ref()).is_some_and(|state| state.floor.is_some()) {
                return Err(crate::Error::Action(
                    "test stopped after the first window".into(),
                ));
            }
            Ok(())
        });
    assert!(stopped.is_err());
    let saved = checkpoint(store.sync_cursor(account).unwrap().as_ref()).unwrap();
    assert!(saved.floor.is_some());
    let resumed = checkpoint(store.sync_cursor_for_pass(account).unwrap().as_ref()).unwrap();
    assert_eq!(resumed, saved);
    fx.sync();
    assert!(
        checkpoint(store.sync_cursor(account).unwrap().as_ref())
            .unwrap()
            .floor
            .is_none()
    );
    assert!(fx.subjects(SERVER_DRAFTS).contains(&"Weekly notes".into()));
}

#[test]
fn server_draft_cleanup_never_targets_a_header_match_after_uidvalidity_reset() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.db");
    let fx = draft_fixture(Store::open(&path).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    queue_draft_body(&hub, "Original");
    assert_eq!(fx.replay().sent, 1);
    let original = {
        let mut state = fx.server.state.lock().unwrap();
        let folder = &mut state.mailboxes[1];
        folder.uidvalidity += 1;
        folder.messages.pop().unwrap().raw
    };
    let unrelated = b"Subject: Unrelated\r\nMessage-ID: <other@x>\r\n\r\nKeep";
    fx.deliver(SERVER_DRAFTS, 1, unrelated.to_vec());
    fx.deliver(SERVER_DRAFTS, 9, original);
    fx.store
        .discard_compose_drafts(&fx.account.id, &["draft-test".into()])
        .unwrap();
    let report = fx.replay_as_window();
    assert_eq!((report.sent, report.waiting), (0, 0));
    assert_eq!(report.dropped[0].reason, DropReason::DraftCleanup);
    assert_eq!(
        fx.on_server(SERVER_DRAFTS),
        [(1, "Unrelated".into()), (9, "Weekly notes".into())]
    );
    assert!(
        !fx.commands()
            .iter()
            .any(|line| { line.contains(" UID STORE ") || line.contains(" UID EXPUNGE ") })
    );
    let status = fx.store.write_back_status(&fx.account.id, true).unwrap();
    assert_eq!(status.notices.len(), 1);
    assert_eq!(status.notices[0].1, report.dropped[0]);
    drop(hub);
    drop(fx.store);
    let store = Store::open(&path).unwrap();
    assert_eq!(
        store.write_back_status(&fx.account.id, true).unwrap(),
        status
    );
}

#[test]
fn server_draft_with_whitespace_plain_part_uses_rich_html() {
    let fx = draft_fixture(Store::open_in_memory().unwrap());
    let html = "<h1>Route review</h1><p>A <strong>bold</strong> decision with <em>care</em>.</p><p>Open the <a href=\"https://example.test/map\">map</a>.</p><ul><li>Walk north</li><li>Turn west</li></ul><blockquote><p>Bring notes.</p><p>Stay together.</p></blockquote>";
    let mime = format!(
        "From: Reader <c@x>\r\nSubject: Route review\r\nMessage-ID: <rich-draft@x>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/alternative; boundary=alt\r\n\r\n--alt\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n   \r\n--alt\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{html}\r\n--alt--\r\n"
    );
    fx.deliver(SERVER_DRAFTS, 1, mime.into_bytes());
    fx.sync();
    let thread = fx.thread(SERVER_DRAFTS, "Route review");
    let preview = fx
        .store
        .synced_draft_previews(&fx.account.id, SERVER_DRAFTS, std::slice::from_ref(&thread))
        .unwrap();
    let draft = fx
        .account_config()
        .import_server_draft(&fx.store, &thread, "rich-draft")
        .unwrap();
    let body = fx.store.load_compose(&draft).unwrap().unwrap().body;
    let expected = "# Route review\n\nA **bold** decision with *care*.\n\nOpen the [map](https://example.test/map).\n\n- Walk north\n- Turn west\n\n> Bring notes.\n> \n> Stay together.";
    assert_eq!(body, expected);
    assert_eq!(preview[&thread].body, expected);
    assert_eq!(preview[&thread].html_snippet, None);
    let editor = crate::compose::markdown_to_doc(&body);
    assert_eq!(
        fell_render::html_to_document(&crate::compose::doc_to_html(&editor)),
        fell_render::html_to_document(html),
    );
}

#[test]
fn server_draft_marker_tracks_the_latest_revision_after_close_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("mail.db");
    let fx = draft_fixture(Store::open(&db).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    let marker = || {
        let draft = Store::open_existing(&db)
            .unwrap()
            .unsent_compose_drafts(&fx.account.id)
            .unwrap()[0]
            .clone();
        (draft.not_on_server, draft.server_save_failed)
    };
    queue_draft_body(&hub, "First draft");
    assert_eq!(
        marker(),
        (false, false),
        "an ordinary pending save stays quiet"
    );
    assert!(fx.replay().draft_copy_placed);
    assert_eq!(marker(), (false, false));

    fx.server.writes.lock().unwrap().refuse_append = true;
    queue_draft_body(&hub, "Latest draft");
    assert_eq!(marker(), (false, false), "the latest revision is pending");
    fx.store
        .connection()
        .execute(
            "UPDATE server_outbox SET created_unix = created_unix - 60 WHERE state = 'pending'",
            [],
        )
        .unwrap();
    assert_eq!(
        marker(),
        (true, false),
        "the first attempt is taking longer"
    );
    fx.make_due();
    fx.replay();
    assert_eq!(marker(), (true, false), "the latest revision is retrying");
    for _ in 1..super::write_back::MAX_ATTEMPTS {
        fx.make_due();
        fx.replay();
    }
    assert_eq!(
        marker(),
        (true, true),
        "exhausted retries turn the marker red"
    );

    queue_draft_body(&hub, "First revision of the retry");
    queue_draft_body(&hub, "Latest draft");
    assert_eq!(
        marker(),
        (true, false),
        "restoring the failed text retries it without hiding the marker"
    );

    fx.server.writes.lock().unwrap().refuse_append = false;
    queue_draft_body(&hub, "Retried draft");
    assert_eq!(marker(), (true, false), "a new edit retries a failed draft");
    fx.make_due();
    assert!(fx.replay().draft_copy_placed);
    assert_eq!(
        marker(),
        (false, false),
        "the latest APPEND clears the marker"
    );
    fx.store.set_write_back(&fx.account.id, false).unwrap();
    queue_draft_body(&hub, "Keep this one local");
    assert_eq!(marker(), (false, false));
}

#[test]
fn an_html_only_server_draft_previews_the_rendered_reader_text() {
    let fx = draft_fixture(Store::open_in_memory().unwrap());
    let html = "<p>Review <strong>the plan</strong>.</p><p><em>&nbsp;</em></p><ul><li>West pier</li><li>East gate</li></ul><p>Bring the <del>old</del> new map.</p>";
    let mime = format!(
        "From: Reader <c@x>\r\nSubject: Pier route\r\nMessage-ID: <pier-route@x>\r\nMIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{html}"
    );
    fx.deliver(SERVER_DRAFTS, 1, mime.into_bytes());
    fx.sync();
    let thread = fx.thread(SERVER_DRAFTS, "Pier route");
    let previews = fx
        .store
        .synced_draft_previews(&fx.account.id, SERVER_DRAFTS, std::slice::from_ref(&thread))
        .unwrap();
    let expected = "Review the plan. West pier East gate Bring the old new map.";
    assert_eq!(previews[&thread].html_snippet.as_deref(), Some(expected));
    assert_eq!(
        crate::imap::rfc822::snippet(&fell_render::html_to_document(html).plain_text()),
        expected
    );
}

#[test]
fn a_large_html_only_server_draft_uses_its_stored_snippet() {
    let fx = draft_fixture(Store::open_in_memory().unwrap());
    let html = format!(
        "<p>Preview generated by decoding the HTML.</p><table><tr><td>{}</td></tr></table>",
        "x".repeat(crate::store::STORE_PREPARE_BYTES as usize)
    );
    let mime = format!(
        "From: Reader <c@x>\r\nSubject: Large draft\r\nMessage-ID: <large-draft@x>\r\nMIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{html}"
    );
    fx.deliver(SERVER_DRAFTS, 1, mime.into_bytes());
    fx.sync();
    fx.store
        .connection()
        .execute(
            "UPDATE messages SET snippet = 'Stored preview' WHERE message_id = 'large-draft@x'",
            [],
        )
        .unwrap();
    let thread = fx.thread(SERVER_DRAFTS, "Large draft");
    let previews = fx
        .store
        .synced_draft_previews(&fx.account.id, SERVER_DRAFTS, std::slice::from_ref(&thread))
        .unwrap();
    assert_eq!(
        previews[&thread].html_snippet.as_deref(),
        Some("Stored preview")
    );
}

#[test]
fn a_large_html_alternative_keeps_the_editable_plain_preview() {
    let fx = draft_fixture(Store::open_in_memory().unwrap());
    let limit = crate::store::STORE_PREPARE_BYTES as usize;
    let heading = "# Editable text";
    let plain = format!("{heading} {}é", "x".repeat(limit - heading.len() - 2));
    let html = format!("<p>{}</p>", "x".repeat(limit));
    let mime = format!(
        "From: Reader <c@x>\r\nSubject: Multipart draft\r\nMessage-ID: <multipart-draft@x>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/alternative; boundary=alt\r\n\r\n--alt\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{plain}\r\n--alt\r\nContent-Type: text/html\r\n\r\n{html}\r\n--alt--\r\n"
    );
    fx.deliver(SERVER_DRAFTS, 1, mime.into_bytes());
    fx.sync();
    let thread = fx.thread(SERVER_DRAFTS, "Multipart draft");
    let previews = fx
        .store
        .synced_draft_previews(&fx.account.id, SERVER_DRAFTS, std::slice::from_ref(&thread))
        .unwrap();
    assert!(previews[&thread].body.starts_with(heading));
    assert_eq!(previews[&thread].body.len(), limit - 1);
    assert!(!previews[&thread].body.contains('é'));
    assert_eq!(previews[&thread].html_snippet, None);
    let draft = fx
        .account_config()
        .import_server_draft(&fx.store, &thread, "multipart-draft")
        .unwrap();
    let stored = fx.store.load_compose(&draft).unwrap().unwrap();
    assert!(stored.body.trim_end().ends_with('é'));
}

#[test]
fn a_large_uneditable_html_alternative_keeps_the_stored_preview() {
    let fx = draft_fixture(Store::open_in_memory().unwrap());
    let padding = "x".repeat(crate::store::STORE_PREPARE_BYTES as usize);
    let mime = format!(
        "From: Reader <c@x>\r\nSubject: Multipart table\r\nMessage-ID: <multipart-table@x>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/alternative; boundary=alt\r\n\r\n--alt\r\nContent-Type: text/plain\r\n\r\nPlain alternative.\r\n--alt\r\nContent-Type: text/html\r\n\r\n<p>{padding}</p><table><tr><td>West</td></tr></table>\r\n--alt--\r\n"
    );
    fx.deliver(SERVER_DRAFTS, 1, mime.into_bytes());
    fx.sync();
    fx.store
        .connection()
        .execute(
            "UPDATE messages SET snippet = 'Stored preview' WHERE message_id = 'multipart-table@x'",
            [],
        )
        .unwrap();
    let thread = fx.thread(SERVER_DRAFTS, "Multipart table");
    let previews = fx
        .store
        .synced_draft_previews(&fx.account.id, SERVER_DRAFTS, std::slice::from_ref(&thread))
        .unwrap();
    assert_eq!(
        previews[&thread].html_snippet.as_deref(),
        Some("Stored preview")
    );
    assert!(previews[&thread].body.is_empty());
    assert!(matches!(
        fx.account_config()
            .import_server_draft(&fx.store, &thread, "multipart-table"),
        Err(crate::Error::DraftFormattingUnavailable)
    ));
}

fn quoted_server_draft(
    fx: &Fixture,
    subject: &str,
    body: &str,
    cell: &str,
) -> crate::compose::Outgoing {
    use crate::compose::{DraftFields, ReplyParts, StoredCompose, server_draft_payload};

    let draft = StoredCompose {
        id: "quoted".into(),
        account_id: fx.account.id.clone(),
        fields: DraftFields {
            from: fx.account.email.clone(),
            subject: subject.into(),
            ..DraftFields::default()
        },
        body: body.into(),
        files: Vec::new(),
        identities: vec![fx.account.email.clone()],
        managed_signature: None,
        owner: String::new(),
        reply: ReplyParts {
            quote_text: format!("On a day, Ada wrote:\n> Route\t{cell}\n"),
            quote_html: format!(
                "<p>On a day, Ada wrote:</p><blockquote data-fell-structured-quote>\
                 <table data-fell-quote><tbody><tr><td>Route</td><td>{cell}</td></tr></tbody></table>\
                 </blockquote>"
            ),
            ..ReplyParts::default()
        },
    };
    server_draft_payload(&draft, &[]).1
}

#[test]
fn synced_reply_draft_previews_only_verified_editable_markdown() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("mail.db");
    let fx = draft_fixture(Store::open(&db).unwrap());
    let limit = crate::store::STORE_PREPARE_BYTES as usize;
    let long_reply = format!(
        "# Heading {}é\n",
        "x".repeat(limit - "# Heading ".len() - 1)
    );
    let long_cell = "z".repeat(limit);
    for (uid, subject, body, cell) in [
        (1, "Ordinary reply", "Thanks for the **table**.\n", "East"),
        (2, "Large quote", "# Noted\n", long_cell.as_str()),
        (3, "Large reply", long_reply.as_str(), "East"),
        (4, "Quote only", "", "East"),
    ] {
        let outgoing = quoted_server_draft(&fx, subject, body, cell);
        fx.deliver(SERVER_DRAFTS, uid, outgoing.mime);
        fx.sync();
        let thread = fx.thread(SERVER_DRAFTS, subject);
        let reopened = Store::open_existing(&db).unwrap();
        let previews = reopened
            .synced_draft_previews(&fx.account.id, SERVER_DRAFTS, std::slice::from_ref(&thread))
            .unwrap();
        assert_eq!(previews[&thread].html_snippet, None, "{subject}");
        assert_eq!(
            previews[&thread].body,
            body[..body.floor_char_boundary(limit)],
            "{subject}"
        );
        assert_eq!(
            reopened
                .editable_draft_body(&fx.account.id, outgoing.message_id.as_str(), None)
                .unwrap()
                .as_deref(),
            Some(body),
            "{subject}"
        );
    }
}

#[test]
fn synced_reply_draft_previews_keep_html_for_rich_editable_content_or_unverified_quotes() {
    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let body = "Thanks for the **table**.\n";
    let outgoing = quoted_server_draft(&fx, "Quoted table", body, "East");
    let headers = mail_parser::MessageParser::new()
        .parse_headers(&outgoing.mime)
        .unwrap();
    let header = headers
        .headers()
        .get("X-Fell-Quote")
        .unwrap()
        .value()
        .as_text()
        .unwrap();
    let rich = outgoing
        .html
        .replace("<strong>table</strong>", "<del>table</del>");
    assert_ne!(rich, outgoing.html);
    let changed_html = outgoing.html.replace(">East<", ">West<");
    let changed_plain = outgoing.plain.replace("\tEast", "\tWest");
    for (uid, header, plain, html) in [
        (1, Some(header), outgoing.plain.as_str(), rich.as_str()),
        (
            2,
            Some(header),
            outgoing.plain.as_str(),
            changed_html.as_str(),
        ),
        (
            3,
            Some(header),
            changed_plain.as_str(),
            outgoing.html.as_str(),
        ),
        (4, None, outgoing.plain.as_str(), outgoing.html.as_str()),
    ] {
        let subject = format!("Edited reply {uid}");
        let id = format!("edited-reply-{uid}@x");
        let boundary_header =
            header.map_or_else(String::new, |value| format!("X-Fell-Quote: {value}\r\n"));
        let mime = format!(
            "From: Reader <c@x>\r\nSubject: {subject}\r\nMessage-ID: <{id}>\r\n{boundary_header}\
             Content-Type: multipart/alternative; boundary=alt\r\n\r\n\
             --alt\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{plain}\r\n\
             --alt\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{html}\r\n--alt--\r\n",
            plain = plain.replace('\n', "\r\n"),
        );
        if uid == 1 {
            let identities = [crate::Identity {
                address: fx.account.email.clone(),
                name: String::new(),
                signature: None,
            }];
            assert!(matches!(
                super::rfc822::parse_draft(&fx.account.id, &identities, "rich", mime.as_bytes()),
                Err(crate::Error::DraftFormattingUnavailable)
            ));
        }
        fx.deliver(SERVER_DRAFTS, uid, mime.into_bytes());
        fx.sync();
        let thread = fx.thread(SERVER_DRAFTS, &subject);
        let previews = fx
            .store
            .synced_draft_previews(&fx.account.id, SERVER_DRAFTS, std::slice::from_ref(&thread))
            .unwrap();
        assert!(previews[&thread].body.is_empty(), "{subject}");
        assert!(previews[&thread].html_snippet.is_some(), "{subject}");
        assert_eq!(
            fx.store
                .editable_draft_body(&fx.account.id, &id, Some(body))
                .unwrap(),
            None,
            "{subject}"
        );
    }
}

#[test]
fn clearing_a_failed_server_draft_which_never_uploaded_removes_the_warning() {
    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    fx.server.writes.lock().unwrap().refuse_append = true;
    queue_draft_body(&hub, "First draft");
    fx.store
        .connection()
        .execute(
            "UPDATE server_outbox SET attempts = ?1 WHERE kind = 'append_draft'",
            [super::write_back::MAX_ATTEMPTS - 1],
        )
        .unwrap();
    fx.replay();
    let draft = || {
        fx.store
            .unsent_compose_drafts(&fx.account.id)
            .unwrap()
            .remove(0)
    };
    assert!(draft().server_save_failed);

    hub.with_session("draft-test", |session| {
        session.set_subject_from_user(String::new());
        session.set_addresses_from_user("to", "").unwrap();
        session.set_addresses_from_user("bcc", "").unwrap();
    });
    queue_draft_body(&hub, "");
    assert!(!draft().not_on_server);
    assert!(fx.on_server(SERVER_DRAFTS).is_empty());
}

#[test]
fn a_server_draft_blocked_by_a_local_attachment_stays_marked_after_close() {
    for had_copy in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("mail.db");
        let fx = draft_fixture(Store::open(&db).unwrap());
        let hub = draft_hub(&dir.path().join("drafts"), &fx);
        if had_copy {
            queue_draft_body(&hub, "Original");
            assert!(fx.replay().draft_copy_placed);
        }

        queue_draft_body(&hub, "Hi ![chart](chart.png)");
        let read = || {
            Store::open_existing(&db)
                .unwrap()
                .unsent_compose_drafts(&fx.account.id)
                .unwrap()
                .remove(0)
        };
        let failed = read();
        assert!(failed.server_save_failed && failed.not_on_server);
        assert_eq!(failed.matches_saved_text("different text"), Some(false));

        queue_draft_body(&hub, "Hi");
        assert!(fx.replay().draft_copy_placed);
        let confirmed = read();
        assert!(!confirmed.not_on_server && !confirmed.server_save_failed);
    }
}

#[test]
fn undo_after_server_draft_expunge_replaces_the_local_failure() {
    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    let read = || {
        fx.store
            .unsent_compose_drafts(&fx.account.id)
            .unwrap()
            .remove(0)
    };

    queue_draft_body(&hub, "Original");
    assert!(fx.replay().draft_copy_placed);
    fx.store.set_write_back(&fx.account.id, false).unwrap();
    queue_draft_body(&hub, "Updated text");
    fx.store.set_write_back(&fx.account.id, true).unwrap();
    let current = fx.store.load_compose("draft-test").unwrap().unwrap();
    let review = fx.store.load_compose_review("draft-test").unwrap().unwrap();
    crate::outbox::drafts::record_local_failure(
        fx.store.connection(),
        "draft-test",
        Some(current.saved_edit_digest(Some(&review))),
    )
    .unwrap();
    let failed = read();
    assert!(failed.server_save_failed);

    fx.store
        .discard_compose_drafts(&fx.account.id, &["draft-test".into()])
        .unwrap();
    assert_eq!(fx.replay().sent, 1);
    assert!(fx.on_server(SERVER_DRAFTS).is_empty());
    fx.store.undo(&fx.account.id).unwrap();
    assert!(!read().not_on_server, "Undo queued the same revision");
    assert!(fx.replay().draft_copy_placed);

    // A local failure can arrive from the draft writer after Undo queued
    // the restored text. Confirmation still describes the saved copy.
    crate::outbox::drafts::record_local_failure(
        fx.store.connection(),
        "draft-test",
        Some(failed.saved_text_digest.unwrap()),
    )
    .unwrap();
    assert!(!read().not_on_server);
}

#[test]
fn undo_keeps_a_server_draft_with_missing_attachments_local() {
    for (legacy, declared) in [(false, false), (true, false), (false, true)] {
        let dir = tempfile::tempdir().unwrap();
        let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
        let hub = draft_hub(&dir.path().join("drafts"), &fx);

        queue_draft_body(&hub, "Original");
        assert!(fx.replay().draft_copy_placed);
        let incomplete = if declared {
            "Hi"
        } else {
            "Hi ![chart](chart.png)"
        };
        queue_draft_body(&hub, incomplete);
        if declared {
            let stored = fx.store.load_compose("draft-test").unwrap().unwrap();
            let mut review = fx.store.load_compose_review("draft-test").unwrap().unwrap();
            assert!(review.text.contains("attachments: []"));
            review.text = review
                .text
                .replace("attachments: []", "attachments:\n  - path: chart.png");
            fx.store
                .save_compose_parts(&stored, None, Some(&review))
                .unwrap();
        }
        if legacy {
            // Emulate a draft that predates stored review and failure data.
            let conn = fx.store.connection();
            for table in ["compose_review", "server_draft_failures"] {
                conn.execute(&format!("DELETE FROM {table}"), []).unwrap();
            }
        }

        fx.store
            .discard_compose_drafts(&fx.account.id, &["draft-test".into()])
            .unwrap();
        assert_eq!(fx.replay().sent, 1);
        assert!(fx.on_server(SERVER_DRAFTS).is_empty());
        fx.store.undo(&fx.account.id).unwrap();

        let read = || {
            fx.store
                .unsent_compose_drafts(&fx.account.id)
                .unwrap()
                .remove(0)
        };
        let restored = read();
        assert_eq!(restored.body.trim_end(), incomplete);
        assert!(restored.not_on_server && restored.server_save_failed);
        assert_eq!(restored.unavailable_attachments, ["chart.png"]);
        assert_eq!(fx.replay().sent, 0);
        assert!(fx.on_server(SERVER_DRAFTS).is_empty());

        queue_draft_body(&hub, "Attachment reference removed.");
        assert!(fx.replay().draft_copy_placed);
        assert!(!read().not_on_server);
    }
}

#[test]
fn server_draft_close_uses_the_durable_failure_and_leaves_unchanged_edits_local() {
    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    assert!(hub.show("draft-test"));
    hub.note_shown("draft-test");
    set_draft_body(&hub, "Keep this edit".into());
    hub.poll_server_draft("draft-test", 0);
    hub.poll_server_draft("draft-test", 6_000);
    wait_for_draft(&hub);
    fx.server.writes.lock().unwrap().refuse_append = true;
    for _ in 0..super::write_back::MAX_ATTEMPTS {
        fx.make_due();
        fx.replay();
    }
    hub.note_hidden("draft-test");
    wait_for_draft(&hub);
    let notice = hub.take_close_notices().pop().unwrap().resolve(&fx.store);
    assert_eq!(
        notice,
        (crate::compose::SERVER_DRAFT_SAVE_FAILED.into(), true)
    );
    assert!(
        fx.store
            .outbox(&fx.account.id)
            .unwrap()
            .iter()
            .all(|entry| entry.state != OutboxState::Pending)
    );
}

#[test]
fn server_draft_replacement_keeps_its_own_copy_when_the_old_epoch_resets() {
    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    queue_draft_body(&hub, "Original");
    assert_eq!(fx.replay().sent, 1);
    {
        let mut state = fx.server.state.lock().unwrap();
        state.mailboxes[1].uidvalidity += 1;
        state.mailboxes[1].messages.clear();
    }

    queue_draft_body(&hub, "Replacement");
    let report = fx.replay();
    assert_eq!(report.dropped[0].reason, DropReason::DraftCleanup);
    assert!(report.draft_copy_placed);
    assert_eq!(fx.on_server(SERVER_DRAFTS), [(2, "Weekly notes".into())]);

    queue_draft_body(&hub, "Later revision");
    assert_eq!(fx.replay().sent, 1);
    assert_eq!(fx.on_server(SERVER_DRAFTS), [(3, "Weekly notes".into())]);
}

#[test]
fn server_draft_with_an_empty_plain_alternative_uses_html_or_refuses_the_import() {
    let fx = draft_fixture(Store::open_in_memory().unwrap());
    for (uid, subject, html) in [
        (1, "Hello draft", "<p>Hello</p>"),
        (2, "Empty draft", "<p></p>"),
    ] {
        let mime = format!(
            "From: Reader <c@x>\r\nSubject: {subject}\r\nMessage-ID: <alternate-{uid}@x>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/alternative; boundary=alt\r\n\r\n--alt\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n--alt\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{html}\r\n--alt--\r\n"
        );
        fx.deliver(SERVER_DRAFTS, uid, mime.into_bytes());
    }
    fx.sync();
    let config = fx.account_config();
    config
        .import_server_draft(
            &fx.store,
            &fx.thread(SERVER_DRAFTS, "Hello draft"),
            "hello-draft",
        )
        .unwrap();
    assert_eq!(
        fx.store.load_compose("hello-draft").unwrap().unwrap().body,
        "Hello"
    );
    let result = config.import_server_draft(
        &fx.store,
        &fx.thread(SERVER_DRAFTS, "Empty draft"),
        "empty-draft",
    );
    assert!(
        matches!(result, Err(crate::Error::DraftBodyUnavailable)),
        "{result:?}"
    );
    assert!(fx.store.load_compose("empty-draft").unwrap().is_none());
    assert_eq!(fx.subjects(SERVER_DRAFTS), ["Empty draft"]);
}

#[test]
fn server_draft_close_before_debounce_tracks_failure_of_the_queued_revision() {
    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    assert!(hub.show("draft-test"));
    hub.note_shown("draft-test");
    set_draft_body(&hub, "Keep the close edit".into());
    hub.poll_server_draft("draft-test", 0);
    assert_eq!(fx.replay().sent, 0);

    hub.note_hidden("draft-test");
    let notice = hub.take_close_notices().pop().unwrap().after_local_write();
    let receipt = notice.server_save().unwrap();
    assert_eq!(receipt.status(&fx.store), None);

    fx.server.writes.lock().unwrap().refuse_append = true;
    assert!(fx.replay().draft_append_delayed);
    assert_eq!(
        receipt.status(&fx.store),
        Some(crate::compose::DraftSaveStatus::ServerRetrying)
    );
    for _ in 1..super::write_back::MAX_ATTEMPTS {
        fx.make_due();
        fx.replay();
    }
    assert_eq!(
        receipt.status(&fx.store),
        Some(crate::compose::DraftSaveStatus::ServerFailed)
    );
    assert_eq!(
        notice.resolve(&fx.store),
        (crate::compose::SERVER_DRAFT_SAVE_FAILED.into(), true)
    );
    assert!(hub.show("draft-test"));
    hub.note_shown("draft-test");
    hub.note_hidden("draft-test");
    wait_for_draft(&hub);
    assert_eq!(fx.replay().waiting, 0);
    assert_eq!(draft_appends(&fx), super::write_back::MAX_ATTEMPTS as usize);
}

#[test]
fn server_draft_import_reports_missing_source_and_attachment_limit() {
    let fx = draft_fixture(Store::open_in_memory().unwrap());
    let mut mime = b"From: Reader <c@x>\r\nSubject: Files\r\nMessage-ID: <files-draft@x>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=parts\r\n\r\n--parts\r\nContent-Type: text/plain\r\n\r\nHello\r\n".to_vec();
    for _ in 0..=crate::compose::MAX_ATTACHMENT_FILES {
        mime.extend(b"--parts\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=map.txt\r\n\r\na\r\n");
    }
    mime.extend(b"--parts--\r\n");
    fx.deliver(SERVER_DRAFTS, 1, mime);
    fx.sync();
    let config = fx.account_config();
    let thread = fx.thread(SERVER_DRAFTS, "Files");
    let result = config.import_server_draft(&fx.store, &thread, "files-draft");
    assert!(
        matches!(result, Err(crate::Error::DraftAttachmentLimit)),
        "{result:?}"
    );
    assert_eq!(fx.subjects(SERVER_DRAFTS), ["Files"]);

    fx.server.state.lock().unwrap().mailboxes[1]
        .messages
        .clear();
    let result = config.import_server_draft(&fx.store, &thread, "files-draft");
    assert!(
        matches!(result, Err(crate::Error::DraftUnavailable)),
        "{result:?}"
    );
    let missing = ThreadId("missing-thread".into());
    let result = config.import_server_draft(&fx.store, &missing, "files-draft");
    assert!(
        matches!(result, Err(crate::Error::DraftNoLongerInFolder)),
        "{result:?}"
    );
}

#[test]
fn server_draft_refuses_uneditable_formatting_without_linking_the_copy() {
    let fx = draft_fixture(Store::open_in_memory().unwrap());
    for (index, html) in [
        "<p>Do <del>not</del> ship.</p>",
        "<p>Do <strike>not</strike> ship.</p>",
        "<p>Do <s>not</s> ship.</p>",
        "<table><tr><td>West</td><td>East</td></tr></table>",
        "<p>Map:</p><img src='data:image/png;base64,AA=='>",
    ]
    .into_iter()
    .enumerate()
    {
        let subject = format!("Formatting {index}");
        let mime = format!(
            "From: Reader <c@x>\r\nSubject: {subject}\r\nMessage-ID: <format-{index}@x>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/alternative; boundary=parts\r\n\r\n--parts\r\nContent-Type: text/plain\r\n\r\nPlain alternative.\r\n--parts\r\nContent-Type: text/html\r\n\r\n{html}\r\n--parts--\r\n"
        );
        let uid = index as u32 + 1;
        fx.deliver(SERVER_DRAFTS, uid, mime.into_bytes());
        fx.sync();
        let thread = fx.thread(SERVER_DRAFTS, &subject);
        let error = fx
            .account_config()
            .import_server_draft(&fx.store, &thread, "format-draft")
            .unwrap_err();
        assert!(
            matches!(error, crate::Error::DraftFormattingUnavailable),
            "{error}"
        );
        assert!(fx.copy_recorded(SERVER_DRAFTS, uid));
    }
    assert!(fx.store.load_compose("format-draft").unwrap().is_none());
    assert_eq!(draft_appends(&fx), 0);
    assert_eq!(fx.on_server(SERVER_DRAFTS).len(), 5);
}

#[test]
fn server_draft_import_uses_the_preview_uid_even_when_a_thread_has_other_copies() {
    let fx = draft_fixture(Store::open_in_memory().unwrap());
    let root = raw_message("root@x", None, "Survey", "Reader <c@x>", "Wrong draft.", "");
    let newest_row = raw_message(
        "reply@x",
        Some("root@x"),
        "Re: Survey",
        "Reader <c@x>",
        "Previewed draft.",
        "",
    );
    fx.deliver(SERVER_DRAFTS, 2, root);
    fx.deliver(SERVER_DRAFTS, 1, newest_row);
    fx.sync();
    let rows = fx
        .store
        .threads_in_folder(&fx.account.id, SERVER_DRAFTS)
        .unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let thread = rows[0].thread_id.clone();
    let preview = fx
        .store
        .synced_draft_previews(&fx.account.id, SERVER_DRAFTS, std::slice::from_ref(&thread))
        .unwrap()
        .remove(&thread)
        .unwrap();
    assert_eq!(preview.body, "Previewed draft.");
    let source = preview.source.unwrap();
    assert_eq!(source, crate::RemoteId("imap:64:1:Work in progress".into()));

    fx.deliver(
        SERVER_DRAFTS,
        3,
        raw_message(
            "later@x",
            Some("root@x"),
            "Re: Survey",
            "Reader <c@x>",
            "Later draft.",
            "",
        ),
    );
    fx.sync();
    let id = fx
        .account_config()
        .import_server_draft_copy(&fx.store, &source, "selected-draft")
        .unwrap();
    let stored = fx.store.load_compose(&id).unwrap().unwrap();
    assert_eq!(stored.body, "Previewed draft.");
    assert!(!fx.copy_recorded(SERVER_DRAFTS, 1));
    assert!(fx.copy_recorded(SERVER_DRAFTS, 2));
    assert!(fx.copy_recorded(SERVER_DRAFTS, 3));
}

#[test]
fn server_draft_fetch_limits_partial_and_unsolicited_whole_messages() {
    for ignore_windows in [false, true] {
        let fx = draft_fixture(Store::open_in_memory().unwrap());
        let mime = raw_message(
            "large@x",
            None,
            "Large draft",
            "Reader <c@x>",
            "Content.",
            "",
        );
        fx.deliver(SERVER_DRAFTS, 1, mime);
        fx.sync();
        let thread = fx.thread(SERVER_DRAFTS, "Large draft");
        {
            let mut state = fx.server.state.lock().unwrap();
            state.part_ignores_window = ignore_windows;
            state.mailboxes[1].messages[0]
                .raw
                .resize(crate::MAX_MESSAGE_BYTES + 1, b'x');
        }
        let err = fx
            .account_config()
            .import_server_draft(&fx.store, &thread, "large-draft")
            .unwrap_err();
        assert!(matches!(err, crate::Error::DraftMessageLimit), "{err}");
        let windows: Vec<_> = fx
            .commands()
            .into_iter()
            .filter(|cmd| cmd.contains("BODY.PEEK[]<"))
            .collect();
        if ignore_windows {
            assert_eq!(windows.len(), 1, "{windows:?}");
        } else {
            assert!(
                windows
                    .last()
                    .unwrap()
                    .contains(&format!("<{}.1>", crate::MAX_MESSAGE_BYTES)),
                "{windows:?}"
            );
        }
        assert!(fx.copy_recorded(SERVER_DRAFTS, 1));
        assert!(fx.store.load_compose("large-draft").unwrap().is_none());
    }
}

#[test]
fn server_draft_undo_after_stale_cleanup_restores_the_local_draft() {
    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    queue_draft_body(&hub, "Restore this.");
    assert_eq!(fx.replay().sent, 1);
    fx.store
        .discard_compose_drafts(&fx.account.id, &["draft-test".into()])
        .unwrap();
    {
        let mut state = fx.server.state.lock().unwrap();
        state.mailboxes[1].uidvalidity += 1;
        state.mailboxes[1].messages.clear();
    }
    assert_eq!(
        fx.replay_as_window().dropped[0].reason,
        DropReason::DraftCleanup
    );
    fx.store.undo(&fx.account.id).unwrap();
    assert_eq!(
        fx.store
            .unsent_compose_drafts(&fx.account.id)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(fx.replay().sent, 0);
    assert!(fx.on_server(SERVER_DRAFTS).is_empty());
}

#[test]
fn server_draft_confirmed_upload_stays_saved_when_previous_copy_cleanup_fails() {
    use crate::compose::{DraftSaveStatus, SaveReceipt};
    let dir = tempfile::tempdir().unwrap();
    let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
    let hub = draft_hub(&dir.path().join("drafts"), &fx);
    queue_draft_body(&hub, "Original");
    assert_eq!(fx.replay().sent, 1);
    queue_draft_body(&hub, "Replacement");
    let Some(SaveReceipt::Server(digest)) = hub
        .with_session("draft-test", |draft| draft.save_receipt())
        .flatten()
    else {
        panic!("missing receipt");
    };
    fx.server.writes.lock().unwrap().read_only_mailbox = Some(SERVER_DRAFTS.into());
    for _ in 0..super::write_back::MAX_ATTEMPTS {
        fx.make_due();
        let report = fx.replay();
        assert!(!report.draft_append_delayed);
        assert_eq!(
            fx.store
                .server_draft_save_status(&fx.account.id, "draft-test", &digest)
                .unwrap(),
            Some(DraftSaveStatus::Server)
        );
    }
    assert_eq!(fx.on_server(SERVER_DRAFTS).len(), 2);
}

#[test]
fn server_draft_waiting_revision_gets_one_final_lookup_without_another_edit() {
    use crate::compose::{DraftSaveStatus, SaveReceipt};
    for recover in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let fx = draft_fixture(Store::open(dir.path().join("mail.db")).unwrap());
        let hub = draft_hub(&dir.path().join("drafts"), &fx);
        queue_draft_body(&hub, "Unconfirmed");
        {
            let mut writes = fx.server.writes.lock().unwrap();
            writes.lose_reply_to = Some("APPEND");
            writes.refuse_search = true;
        }
        assert!(fx.replay().interrupted.is_some());
        queue_draft_body(&hub, "Waiting");
        let Some(SaveReceipt::Server(digest)) = hub
            .with_session("draft-test", |session| session.save_receipt())
            .flatten()
        else {
            panic!("missing save receipt");
        };
        let status = || {
            fx.store
                .server_draft_save_status(&fx.account.id, "draft-test", &digest)
                .unwrap()
        };
        assert_eq!(status(), Some(DraftSaveStatus::ServerRetrying));
        for _ in 0..super::write_back::MAX_APPEND_CHECKS {
            fx.make_due();
            let report = fx.replay();
            assert!(report.dropped.is_empty());
            assert_eq!(report.sent, 0);
        }
        assert_eq!(status(), Some(DraftSaveStatus::ServerRetrying));
        fx.server.writes.lock().unwrap().refuse_search = !recover;
        let report = fx.replay();
        if recover {
            assert_eq!(report.sent, 2);
            assert_eq!(draft_appends(&fx), 2);
            assert_eq!(fx.on_server(SERVER_DRAFTS), [(2, "Weekly notes".into())]);
        } else {
            assert_eq!(report.sent, 1);
            assert_eq!(
                fx.on_server(SERVER_DRAFTS),
                [(1, "Weekly notes".into()), (2, "Weekly notes".into())]
            );
        }
        assert!(report.dropped.is_empty());
        assert_eq!(report.waiting, 0);
        assert!(report.draft_append_recovered);
        assert_eq!(draft_appends(&fx), 2);
        assert_eq!(status(), Some(DraftSaveStatus::Server));
        let state = fx.server.state.lock().unwrap();
        let latest = state.mailboxes[1]
            .messages
            .iter()
            .find(|message| message.uid == 2)
            .unwrap();
        assert!(String::from_utf8_lossy(&latest.raw).contains("Waiting"));
        drop(state);
        fx.sync();
        assert!(fx.subjects(SERVER_DRAFTS).is_empty());
    }
}

#[test]
fn server_draft_open_reports_the_loopback_login_failure() {
    let fx = draft_fixture(Store::open_in_memory().unwrap());
    let mime = raw_message(
        "login@x",
        None,
        "Login draft",
        "Reader <c@x>",
        "Content.",
        "",
    );
    fx.deliver(SERVER_DRAFTS, 1, mime);
    fx.sync();
    let mut config = fx.account_config();
    config.password = crate::PasswordSource::Inline("wrong fixture password".into());
    let err = config
        .import_server_draft(
            &fx.store,
            &fx.thread(SERVER_DRAFTS, "Login draft"),
            "login-draft",
        )
        .unwrap_err();
    let notice = crate::compose::server_draft_open_notice(&err);
    assert_eq!(notice, "Couldn't open draft · login rejected");
    assert!(fx.copy_recorded(SERVER_DRAFTS, 1));
}
#[test]
fn write_back_failures_and_folder_reset_survive_restart_until_dismissed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.db");
    let mut fx = Fixture::with_store(Store::open(&path).unwrap());
    let config = fx.account_config();
    let account = &fx.account.id;
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store.archive_thread(account, &alpha, "INBOX").unwrap();
    assert_eq!(
        fx.store.write_back_status(account, true).unwrap(),
        Default::default()
    );

    fx.server.writes.lock().unwrap().close_on_login = true;
    fx.clear_commands();
    assert!(config.replay_outbox(&fx.store).is_err());
    assert!(
        fx.commands()
            .iter()
            .any(|cmd| matches!(cmd.as_str(), "LOGIN" | "LOGIN literal"))
    );
    assert_eq!(
        fx.store.write_back_status(account, true).unwrap().retrying,
        1
    );
    assert_eq!(fx.on_server("INBOX").len(), 2);
    drop(fx.store);
    fx.store = Store::open(&path).unwrap();

    assert_eq!(
        fx.store.write_back_status(account, true).unwrap().retrying,
        1
    );
    fx.server.writes.lock().unwrap().close_on_login = false;
    let replay_lock = fx
        .store
        .try_lock_mailbox_operation(".write-back")
        .unwrap()
        .unwrap();
    assert_eq!(fx.replay_as_window(), Default::default());
    assert_eq!(
        fx.store.write_back_status(account, true).unwrap().retrying,
        1
    );
    let bravo = fx.thread("INBOX", "Bravo");
    fx.store.archive_thread(account, &bravo, "INBOX").unwrap();
    assert_eq!(
        fx.store.write_back_status(account, true).unwrap().retrying,
        1
    );
    fx.store.undo(account).unwrap();
    drop(replay_lock);
    fx.server.state.lock().unwrap().mailboxes[0].uidvalidity += 1;
    assert_eq!(
        fx.replay_as_window().dropped[0].reason,
        DropReason::FolderReset
    );
    let status = fx.store.write_back_status(account, true).unwrap();
    assert_eq!((status.retrying, status.notices.len()), (0, 1));
    assert_eq!(status.notices[0].1.reason, DropReason::FolderReset);
    assert_eq!(fx.on_server("INBOX").len(), 2);

    drop(fx.store);
    fx.store = Store::open(&path).unwrap();
    assert_eq!(fx.replay_as_window(), Default::default());
    assert_eq!(fx.store.write_back_status(account, true).unwrap(), status);
    let bravo = fx.thread("INBOX", "Bravo");
    fx.store.archive_thread(account, &bravo, "INBOX").unwrap();
    assert_eq!(
        fx.replay_as_window().dropped[0].reason,
        DropReason::FolderReset
    );
    fx.store
        .acknowledge_write_back(account, &[status.notices[0].0])
        .unwrap();
    let new = fx.store.write_back_status(account, true).unwrap();
    assert_eq!(new.notices.len(), 1);
    assert_ne!(new.notices[0].0, status.notices[0].0);
    fx.store
        .acknowledge_write_back(account, &[new.notices[0].0])
        .unwrap();
    assert_eq!(
        fx.store.write_back_status(account, true).unwrap(),
        Default::default()
    );
}

#[test]
fn a_partial_move_no_preserves_copyuid_and_retries_only_the_remaining_uid() {
    let (_temp, path) = write_back_db("partial-move");
    let mut fx = Fixture::with_store(Store::open(&path).unwrap());
    let account = &fx.account.id;
    let both = [fx.thread("INBOX", "Alpha"), fx.thread("INBOX", "Bravo")];
    fx.store.archive_threads(account, &both, "INBOX").unwrap();
    fx.server.writes.lock().unwrap().partial_move = Some(1);
    fx.clear_commands();

    let report = fx.replay_as_window();
    assert_eq!((report.sent, report.waiting), (1, 1), "{report:?}");
    let rows = fx.store.outbox(account).unwrap();
    assert_eq!(rows[0].state, OutboxState::Done);
    assert_eq!(rows[0].placed_uid, Some(1));
    assert!(rows[0].move_placement_verified);
    assert_eq!((rows[1].state, rows[1].sent), (OutboxState::Pending, false));
    assert_eq!(fx.on_server("Archive"), [(1, "Alpha".into())]);
    assert_eq!(fx.on_server("INBOX"), [(2, "Bravo".into())]);

    drop(fx.store);
    fx.store = Store::open(&path).unwrap();
    fx.make_due();
    assert_eq!(fx.replay_as_window().sent, 1);
    assert_eq!(fx.replay_as_window().sent, 0);
    let moves: Vec<_> = without_tags(&fx.commands())
        .into_iter()
        .filter(|line| line.starts_with("UID MOVE "))
        .collect();
    assert_eq!(
        moves,
        ["UID MOVE 1:2 \"Archive\"", "UID MOVE 2 \"Archive\""]
    );
    assert_eq!(
        fx.on_server("Archive"),
        [(1, "Alpha".into()), (2, "Bravo".into())]
    );
}

#[test]
fn sent_filing_stops_showing_a_retry_when_server_filing_is_selected() {
    let fx = sent_fixture();
    let account = &fx.account.id;
    let mut config = fx.account_config();
    record_reply(&fx, true);
    fx.server.writes.lock().unwrap().refuse_append = true;
    assert!(config.replay_outbox(&fx.store).unwrap().sent_append_delayed);
    assert_eq!(
        fx.store
            .write_back_status(account, config.append_sent())
            .unwrap()
            .retrying,
        1
    );

    config.save_sent = crate::SaveSent::Server;
    assert_eq!(
        fx.store
            .write_back_status(account, config.append_sent())
            .unwrap(),
        Default::default()
    );
    fx.make_due();
    fx.clear_commands();
    assert_eq!(config.replay_outbox(&fx.store).unwrap(), Default::default());
    assert!(fx.commands().is_empty());
}

#[test]
fn a_partial_move_keeps_its_retry_bound_when_the_destination_check_cannot_run() {
    for (disconnected, another_arrival) in [(false, false), (true, false), (true, true)] {
        let (_temp, path) = write_back_db("partial-move-restart");
        let mut fx = Fixture::with_store(Store::open(&path).unwrap());
        let account = &fx.account.id;
        let both = [fx.thread("INBOX", "Alpha"), fx.thread("INBOX", "Bravo")];
        fx.store.archive_threads(account, &both, "INBOX").unwrap();
        {
            let mut writes = fx.server.writes.lock().unwrap();
            writes.partial_move = Some(1);
            writes.close_after_moves = disconnected.then_some(1);
            writes.refuse_select_mailbox = (!disconnected).then_some("Archive".into());
        }
        fx.clear_commands();

        let report = fx.replay_as_window();
        assert_eq!(report.sent, 1, "{report:?}");
        assert_eq!(report.interrupted.is_some(), disconnected);
        let rows = fx.store.outbox(account).unwrap();
        assert!(rows[0].move_placement_verified);
        assert_eq!((rows[1].state, rows[1].sent), (OutboxState::Pending, true));
        assert_eq!(rows[1].attempts, u32::from(!disconnected));
        assert_eq!(rows[1].target_bound, Some((30, 2)));
        assert_eq!(fx.on_server("Archive"), [(1, "Alpha".into())]);
        assert_eq!(fx.on_server("INBOX"), [(2, "Bravo".into())]);

        drop(fx.store);
        fx.store = Store::open(&path).unwrap();
        fx.server.writes.lock().unwrap().refuse_select_mailbox = None;
        if another_arrival {
            fx.deliver(
                "Archive",
                2,
                raw_with_message_id("Message-ID: <another@x>\r\n", "Another arrival"),
            );
            fx.clear_commands();
            let dropped = fx.replay_until_dropped();
            assert_eq!(dropped[0].reason, DropReason::MoveRestored);
            assert!(
                !fx.commands()
                    .iter()
                    .any(|command| command.contains(" UID MOVE "))
            );
            assert_eq!(
                fx.on_server("Archive"),
                [(1, "Alpha".into()), (2, "Another arrival".into())]
            );
            assert_eq!(fx.on_server("INBOX"), [(2, "Bravo".into())]);
            continue;
        }
        fx.make_due();
        assert_eq!(fx.replay_as_window().waiting, 1);
        assert!(!fx.store.outbox(account).unwrap()[1].sent);
        fx.make_due();
        assert_eq!(fx.replay_as_window().sent, 1);
        let moves: Vec<_> = without_tags(&fx.commands())
            .into_iter()
            .filter(|line| line.starts_with("UID MOVE "))
            .collect();
        assert_eq!(
            moves,
            ["UID MOVE 1:2 \"Archive\"", "UID MOVE 2 \"Archive\""]
        );
        assert_eq!(
            fx.on_server("Archive"),
            [(1, "Alpha".into()), (2, "Bravo".into())]
        );
    }
}

#[test]
fn oversized_move_recovery_replies_use_the_retry_budget() {
    for oversized_target in [true, false] {
        let fx = Fixture::new();
        let account = &fx.account.id;
        let alpha = fx.thread("INBOX", "Alpha");
        fx.store.archive_thread(account, &alpha, "INBOX").unwrap();
        fx.server.writes.lock().unwrap().lose_before_move = true;
        assert!(fx.replay_as_window().interrupted.is_some());
        let row = &fx.store.outbox(account).unwrap()[0];
        assert!(row.sent);
        assert_eq!(row.attempts, 0);

        if oversized_target {
            fx.server.writes.lock().unwrap().oversized_select_mailbox = Some("Archive".into());
        } else {
            fx.server.state.lock().unwrap().mailboxes[0].messages[0]
                .flags
                .push("x".repeat(1024 * 1024));
        }
        fx.clear_commands();
        let max_attempts = super::write_back::MAX_ATTEMPTS;
        for attempt in 1..=max_attempts {
            fx.make_due();
            let report = fx.replay_as_window();
            assert!(
                report
                    .interrupted
                    .as_deref()
                    .is_some_and(|error| error.contains("exceeds the")),
                "{report:?}"
            );
            let row = &fx.store.outbox(account).unwrap()[0];
            if attempt < max_attempts {
                assert_eq!((row.state, row.attempts), (OutboxState::Pending, attempt));
                assert!(row.sent);
                assert!(row.retry_unix > crate::outbox::now_unix());
                assert_eq!(report.waiting, 1);
            } else {
                assert_eq!(row.state, OutboxState::Dropped);
                assert_eq!(report.waiting, 0);
                let reason = if oversized_target {
                    DropReason::MoveRestored
                } else {
                    DropReason::UnconfirmedMove
                };
                assert_eq!(report.dropped[0].reason, reason);
                assert_eq!(
                    fx.store.write_back_status(account, true).unwrap().notices[0]
                        .1
                        .reason,
                    reason
                );
            }
        }
        if oversized_target {
            assert_eq!(fx.subjects("INBOX"), ["Alpha", "Bravo"]);
            assert!(fx.subjects("Archive").is_empty());
        } else {
            assert_eq!(fx.subjects("INBOX"), ["Bravo"]);
            assert_eq!(fx.subjects("Archive"), ["Alpha"]);
        }
        assert!(
            without_tags(&fx.commands())
                .iter()
                .all(|command| { command != "LOGOUT" && !command.starts_with("UID MOVE ") })
        );
        assert_eq!(
            fx.on_server("INBOX"),
            [(1, "Alpha".into()), (2, "Bravo".into())]
        );
        assert!(fx.on_server("Archive").is_empty());
        assert_eq!(fx.replay_as_window(), Default::default());
    }
}

#[test]
fn a_move_no_without_copyuid_does_not_duplicate_a_partial_copy() {
    let fx = Fixture::new();
    let account = &fx.account.id;
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store.archive_thread(account, &alpha, "INBOX").unwrap();
    {
        let mut writes = fx.server.writes.lock().unwrap();
        writes.uidplus = false;
        writes.partial_move = Some(1);
        writes.retain_partial_move_source = true;
    }
    fx.clear_commands();

    assert_eq!(fx.replay_as_window().waiting, 1);
    assert!(fx.store.outbox(account).unwrap()[0].sent);
    let dropped = fx.replay_until_dropped();
    assert_eq!(dropped.len(), 1);
    assert_eq!(dropped[0].reason, DropReason::MoveRestored);
    assert_eq!(fx.subjects("INBOX"), ["Alpha", "Bravo"]);
    assert_eq!(fx.replay_as_window(), Default::default());

    fx.store.undo(account).unwrap();
    fx.replay_as_window();
    let notices = fx.store.unconfirmed_server_moves(account).unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].reason, DropReason::UnconfirmedReverse);
    let moves: Vec<_> = without_tags(&fx.commands())
        .into_iter()
        .filter(|line| line.starts_with("UID MOVE "))
        .collect();
    assert_eq!(moves, ["UID MOVE 1 \"Archive\""]);
    assert_eq!(fx.on_server("Archive"), [(1, "Alpha".into())]);
    assert_eq!(
        fx.on_server("INBOX"),
        [(1, "Alpha".into()), (2, "Bravo".into())]
    );
}

#[test]
fn an_upgrade_keeps_a_legacy_guessed_trash_placement() {
    let fx = with_trash_and_junk();
    let account = &fx.account.id;
    let alpha = [fx.thread("INBOX", "Alpha")];
    fx.store.delete_threads(account, &alpha, "INBOX").unwrap();
    fx.store
        .purge_threads(account, &alpha, SERVER_TRASH)
        .unwrap();
    assert_eq!(fx.replay().sent, 1);
    assert_eq!(fx.on_server(SERVER_TRASH), [(1, "Alpha".into())]);
    let db = fx.store.connection();
    db.execute_batch(
        "ALTER TABLE server_outbox DROP COLUMN move_placement_verified;
         UPDATE server_outbox SET move_recovery_end = target_uidnext + 1 WHERE kind = 'move';",
    )
    .unwrap();

    fx.clear_commands();
    let report = fx.replay_as_window();
    assert_eq!(report.dropped.len(), 1);
    assert_eq!(report.dropped[0].reason, DropReason::ServerCopyKept);
    assert!(fx.writes().is_empty());
    assert_eq!(fx.on_server(SERVER_TRASH), [(1, "Alpha".into())]);
}

#[test]
fn an_upgrade_clears_its_existing_delete_mark_on_an_unverified_trash_placement() {
    for held in [false, true] {
        let fx = with_trash_and_junk();
        let account = &fx.account.id;
        let alpha = [fx.thread("INBOX", "Alpha")];
        fx.store.delete_threads(account, &alpha, "INBOX").unwrap();
        fx.store
            .purge_threads(account, &alpha, SERVER_TRASH)
            .unwrap();
        assert_eq!(fx.replay().sent, 1);
        fx.deliver(SERVER_TRASH, 9, raw_with_message_id("other@x", "Other"));
        fx.server
            .state
            .lock()
            .unwrap()
            .mailboxes
            .iter_mut()
            .find(|mailbox| mailbox.name == SERVER_TRASH)
            .unwrap()
            .messages[1]
            .flags
            .push("\\Deleted".into());
        fx.server.writes.lock().unwrap().lose_reply_to = Some("STORE");
        assert!(fx.replay().interrupted.is_some());
        assert!(fx.flags(SERVER_TRASH, 1).contains(&"\\Deleted".into()));
        let mut config = fx.account_config();
        if held {
            fx.store
                .configure_connection(&crate::AccountConfig {
                    port: 1,
                    ..config.clone()
                })
                .unwrap();
            assert_eq!(fx.store.held_write_count(account).unwrap(), 1);
        }
        let db = fx.store.connection();
        db.execute_batch(
            "ALTER TABLE server_outbox DROP COLUMN move_placement_verified;
             UPDATE server_outbox SET move_recovery_end = target_uidnext + 1 WHERE kind = 'move';",
        )
        .unwrap();

        config.write_back = false;
        fx.store.set_write_back(account, false).unwrap();
        let cleanup = fx.store.outbox(account).unwrap().pop().unwrap();
        assert_eq!(cleanup.kind, OutboxKind::UnflagTrash);
        assert_eq!(
            cleanup.state,
            if held {
                OutboxState::Held
            } else {
                OutboxState::Pending
            }
        );
        assert!(cleanup.owns_trash_mark());
        if held {
            fx.store.configure_connection(&config).unwrap();
        }
        fx.clear_commands();

        let report = config.replay_outbox(&fx.store).unwrap();
        assert_eq!(report.dropped[0].reason, DropReason::ServerCopyKept);
        let commands = without_tags(&fx.writes());
        assert!(
            commands
                .iter()
                .all(|command| command == r#"SELECT "Deleted Items""#
                    || command == r#"UID STORE 1 -FLAGS.SILENT (\Deleted)"#)
        );
        assert_eq!(
            commands
                .iter()
                .filter(|command| command.starts_with("UID "))
                .count(),
            1
        );
        assert_eq!(
            fx.on_server(SERVER_TRASH),
            [(1, "Alpha".into()), (9, "Other".into())]
        );
        assert!(!fx.flags(SERVER_TRASH, 1).contains(&"\\Deleted".into()));
        assert!(fx.flags(SERVER_TRASH, 9).contains(&"\\Deleted".into()));
    }
}

#[test]
fn a_server_without_uidplus_can_move_but_cannot_authorize_reverse() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.db");
    let mut fx = Fixture::with_store(Store::open(&path).unwrap());
    let account = &fx.account.id;
    fx.server.writes.lock().unwrap().uidplus = false;
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store.archive_thread(account, &alpha, "INBOX").unwrap();

    let report = fx.replay_as_window();
    assert_eq!((report.sent, report.waiting), (1, 0), "{report:?}");
    let rows = fx.store.outbox(account).unwrap();
    assert!(!rows[0].move_placement_verified);
    assert!(rows[0].placed_uid.is_none());
    assert_eq!(rows[0].state, OutboxState::Done);
    fx.clear_commands();
    fx.store.undo(account).unwrap();

    let log = crate::diagnostics::capture_log(dir.path(), || {
        let report = fx.replay_as_window();
        assert_eq!(report.dropped[0].reason, DropReason::UnconfirmedReverse);
    });
    assert!(
        log.lines()
            .any(|line| line.ends_with(" IMAP MOVE undo unconfirmed"))
    );
    let notice = fx.store.unconfirmed_server_moves(account).unwrap();
    assert_eq!(
        notice,
        [crate::UnconfirmedServerMove {
            id: fx.store.outbox(account).unwrap()[1].id,
            subject: Some("Alpha".into()),
            source_folder: "Archive".into(),
            target_folder: "INBOX".into(),
            reason: DropReason::UnconfirmedReverse,
        }]
    );
    drop(fx.store);
    fx.store = Store::open(&path).unwrap();
    assert_eq!(fx.store.unconfirmed_server_moves(account).unwrap(), notice);
    fx.store
        .dismiss_unconfirmed_server_move(account, notice[0].id)
        .unwrap();
    drop(fx.store);
    fx.store = Store::open(&path).unwrap();
    assert_eq!(fx.replay_as_window(), Default::default());
    assert!(
        fx.store
            .unconfirmed_server_moves(account)
            .unwrap()
            .is_empty()
    );
    assert!(fx.writes().is_empty());
    assert_eq!(fx.on_server("Archive"), [(1, "Alpha".into())]);
}

#[test]
fn a_follow_on_without_a_verified_placement_keeps_a_named_notice() {
    let (_temp, path) = write_back_db("follow-on-notice");
    let mut fx = Fixture::with_store(Store::open(&path).unwrap());
    let account = &fx.account.id;
    fx.server.writes.lock().unwrap().uidplus = false;
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store.archive_thread(account, &alpha, "INBOX").unwrap();
    fx.store
        .move_thread(account, &alpha, "Archive", "Work")
        .unwrap();
    let child = fx.store.outbox(account).unwrap()[1].id;
    fx.clear_commands();

    let report = fx.replay_as_window();
    assert_eq!((report.sent, report.waiting), (1, 0));
    assert!(report.dropped.is_empty(), "the durable notice is enough");
    assert_eq!(
        without_tags(&fx.writes()),
        ["SELECT \"INBOX\"", "UID MOVE 1 \"Archive\""]
    );
    assert_eq!(fx.on_server("Archive"), [(1, "Alpha".into())]);
    assert!(fx.on_server("Work").is_empty());

    drop(fx.store);
    fx.store = Store::open(&path).unwrap();
    assert_eq!(
        fx.store.unconfirmed_server_moves(account).unwrap(),
        [crate::UnconfirmedServerMove {
            id: child,
            subject: Some("Alpha".into()),
            source_folder: "Archive".into(),
            target_folder: "Work".into(),
            reason: DropReason::UnconfirmedMove,
        }]
    );
    fx.store
        .dismiss_unconfirmed_server_move(account, child)
        .unwrap();
    drop(fx.store);
    fx.store = Store::open(&path).unwrap();
    assert!(
        fx.store
            .unconfirmed_server_moves(account)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn an_upgrade_preserves_a_queued_undo_with_a_verified_legacy_placement() {
    let fx = Fixture::new();
    let account = &fx.account.id;
    let alpha = fx.thread("INBOX", "Alpha");
    fx.store.archive_thread(account, &alpha, "INBOX").unwrap();
    assert_eq!(fx.replay().sent, 1);
    fx.store.undo(account).unwrap();
    let db = fx.store.connection();
    db.execute_batch(
        "UPDATE server_outbox SET reverses = 0 WHERE action_id IS NULL;
         UPDATE server_outbox SET move_recovery_end = target_uidnext WHERE state = 'done';
         ALTER TABLE server_outbox DROP COLUMN move_placement_verified;
         ALTER TABLE server_outbox DROP COLUMN notice_subject;
         ALTER TABLE server_outbox DROP COLUMN notice_dismissed;
         ALTER TABLE server_outbox DROP COLUMN notice_reason;",
    )
    .unwrap();
    // Main before this PR (89ceefad) wrote a concrete UID for the reverse,
    // with neither predecessor field set. COPYUID left the forward bound empty.
    let legacy_table = db.prepare("SELECT * FROM server_outbox LIMIT 0").unwrap();
    let mut actual_columns: Vec<_> = legacy_table.column_names().collect();
    let mut legacy_columns: Vec<_> =
        "id account_id kind state action_id message_id source_message_id
        source_restored source_folder source_mailbox uidvalidity uid target_folder target_mailbox
        placed_uidvalidity placed_uid attempts retry_unix error created_unix settled_unix generation
        sent target_uidvalidity target_uidnext move_recovery_end trash_purge_action_id
        trash_purge_expunge reverses follows_move flag_value flag_modseq flag_base flag_superseded
        keyword_parent append_mime draft_id draft_digest append_checks held_endpoint held_server
        held_from held_source_epoch held_target_epoch target_role"
            .split_ascii_whitespace()
            .collect();
    actual_columns.sort_unstable();
    legacy_columns.sort_unstable();
    assert_eq!(actual_columns, legacy_columns);

    let reverse: String = db.query_row(
        "SELECT json_array(kind, state, action_id, message_id, source_message_id, source_folder,
            source_mailbox, uidvalidity, uid, target_folder, target_mailbox,
            placed_uidvalidity, placed_uid, reverses, follows_move, sent, generation)
         FROM server_outbox WHERE action_id IS NULL",
        [],
        |row| row.get(0),
    ).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&reverse).unwrap(),
        serde_json::json!([
            "move", "pending", null, "alpha@x", "alpha@x", "Archive", "Archive", 30, 1, "INBOX",
            "INBOX", null, null, 0, null, 0, 0
        ])
    );
    let forward_bound = db
        .query_row(
            "SELECT target_uidnext, move_recovery_end FROM server_outbox WHERE state = 'done'",
            [],
            |row| Ok((row.get::<_, u32>(0)?, row.get::<_, u32>(1)?)),
        )
        .unwrap();
    assert_eq!(forward_bound, (1, 1));
    // A still-earlier build lacked both Trash purge columns. This separately
    // exercises adding those columns before verifying the legacy placement.
    db.execute_batch(
        "ALTER TABLE server_outbox DROP COLUMN trash_purge_action_id;
         ALTER TABLE server_outbox DROP COLUMN trash_purge_expunge;",
    )
    .unwrap();

    fx.clear_commands();
    let report = fx.replay_as_window();
    assert_eq!((report.sent, report.waiting), (1, 0), "{report:?}");
    assert!(report.dropped.is_empty());
    assert!(fx.on_server("Archive").is_empty());
    assert!(
        fx.on_server("INBOX")
            .iter()
            .any(|(_, subject)| subject == "Alpha")
    );
}
