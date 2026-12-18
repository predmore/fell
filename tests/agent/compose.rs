//! The MCP client drives the inbox's real draft socket. Only the editor
//! action is allowed to take the remaining step to the loopback SMTP sink.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use fell_core::compose::DraftHub;
use fell_core::notes::NoteDecision;
use fell_core::{AccountId, AgentGrant, MessageId, Store};
use gpui::{TestAppContext, WindowHandle};
use serde_json::{Value, json};

use super::ComposeView;
use crate::{draft_host, fixtures};

const AGENT: &str = "scripted";
const PARENT: &str = "thread-a-3@fell.test";
const RECIPIENT: &str = "ruben@harbor.test";
const EDIT: &str = "Thursday works. See you by the pier.";

#[test]
fn agent_triage_suggestion_changes_mail_only_when_accepted_and_can_be_undone() {
    let root = tempfile::tempdir().unwrap();
    let db = root.path().join("mail.db");
    let store = Store::open(&db).unwrap();
    let account = fixtures::fixture_account();
    fixtures::seed_if_empty(&store, &account).unwrap();
    store
        .set_agent_grant(
            &account.id,
            AGENT,
            AgentGrant::enabled(true, false, false).with_annotation(true),
        )
        .unwrap();
    let message = || {
        store
            .message(&account.id, &MessageId::new(PARENT))
            .unwrap()
            .unwrap()
    };
    let thread = message().thread_id;
    Mcp::new(&db, &account.id).call(
        "annotate_thread",
        json!({
            "thread_id": thread.as_str(),
            "suggested_actions": ["mark_read"],
            "reason": "The decision about Sent copies is final."
        }),
    );
    let notes = || store.thread_notes(&account.id, &thread).unwrap();
    let note = notes().remove(0);
    let decision = NoteDecision::Accept(note.suggestions[0].position);
    assert!(message().unread);
    store
        .resolve_thread_note(&account.id, &thread, "INBOX", note.id, decision, false)
        .unwrap();
    assert!(!message().unread);
    assert!(notes()[0].suggestions.is_empty());
    store.undo(&account.id).unwrap();
    assert!(message().unread);
    assert_eq!(notes()[0].suggestions, note.suggestions);
}

#[test]
fn agent_reply_waits_for_editor_send_and_records_one_threaded_copy() {
    let mut sink = None;
    let Some(root) = fell_core::test_support::in_isolated_process_with(|command| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let capture = PathBuf::from(
            command
                .get_envs()
                .find_map(|(key, value)| (key == "FELL_STORE").then(|| value.unwrap()))
                .unwrap(),
        )
        .with_file_name("smtp-data");
        command.env(
            "FELL_DEMO_SMTP_PORT",
            listener.local_addr().unwrap().port().to_string(),
        );
        sink = Some(SmtpSink::start(listener, capture));
        command.spawn().unwrap()
    }) else {
        let deliveries = sink.unwrap().finish();
        assert_eq!(deliveries.len(), 1);
        let wire = &deliveries[0];
        assert!(
            wire.contains("In-Reply-To: <thread-a-3@fell.test>\r\n"),
            "{wire}"
        );
        assert!(
            wire.contains("References: <thread-a-2@fell.test> <thread-a-3@fell.test>\r\n"),
            "{wire}"
        );
        assert!(wire.contains(EDIT), "{wire}");
        assert!(wire.contains("To: ruben@harbor.test\r\n"), "{wire}");
        return;
    };

    let db = root.join("mail.db");
    let store = Store::open(&db).unwrap();
    let account = fixtures::fixture_account();
    fixtures::seed_if_empty(&store, &account).unwrap();
    store
        .set_agent_grant(&account.id, AGENT, AgentGrant::enabled(true, false, true))
        .unwrap();
    let parent = store
        .message(&account.id, &MessageId::new(PARENT))
        .unwrap()
        .unwrap();
    let hub = Arc::new(DraftHub::new());
    let mut app = TestAppContext::single();
    // The MCP client and the draft socket wake GPUI tasks from their own
    // threads. GPUI 0.3's test scheduler records each such wake with a
    // symbolized backtrace while holding its lock, unless parking is allowed,
    // which stalls the app thread long enough to time out request_send.
    app.executor().allow_parking();
    app.update(|cx| draft_host::host_agent_drafts(cx, hub.clone()));
    let _requests = draft_host::inbox_socket(hub.clone(), None)
        .unwrap()
        .unwrap();
    let mut mcp = Mcp::new(&db, &account.id);
    let created = mcp.call(
        "create_draft",
        json!({
            "to": [RECIPIENT],
            "subject": "Re: Sent copies in the thread",
            "body": "Thursday works.",
            "thread_id": parent.thread_id.as_str(),
            "in_reply_to": PARENT,
        }),
    );
    let id = created["compose_id"].as_str().unwrap();
    assert_eq!(created["status"], "review");
    assert!(
        store
            .unsent_compose_drafts(&account.id)
            .unwrap()
            .iter()
            .any(|draft| draft.id == id)
    );

    let view = request_review(&mut app, &db, &account.id, id);
    let draft = mcp.call("get_draft", json!({"compose_id": id}));
    let edited = mcp.call(
        "edit_draft",
        json!({
            "compose_id": id,
            "base_revision": draft["revision"],
            "edits": [{"old": "Thursday works.", "new": EDIT}],
        }),
    );
    assert_eq!(edited["transmitted"], false);
    let snapshot = hub.with_session(id, |session| session.snapshot()).unwrap();
    assert!(snapshot.open && snapshot.agent_authored);
    assert_eq!(
        snapshot.send_requested_by.as_deref(),
        Some("agent:scripted")
    );
    assert!(snapshot.body.contains(EDIT));
    assert!(snapshot.reply_context.is_some());
    let smtp_data = root.join("smtp-data");
    assert!(!smtp_data.exists());

    // Dismiss the request using the normal close action. The same draft can
    // be opened again, with the edit still present and no send claim.
    view.update(&mut app, |view, _, cx| view.run_palette("close", cx))
        .unwrap();
    until(&mut app, |app| app.windows().is_empty().then_some(()));
    assert!(
        hub.with_session(id, |session| session.send_lock().is_none())
            .unwrap()
    );
    assert!(!smtp_data.exists());
    let view = request_review(&mut app, &db, &account.id, id);
    assert!(!smtp_data.exists());

    // Wait for the edited draft to be painted, then accept once using
    // the same action as the command palette.
    until(&mut app, |app| {
        view.update(app, |view, _, _| {
            let painted = view.painted_frame.borrow();
            let frame = painted.as_ref()?;
            hub.with_session(id, |session| {
                (session.frame_is_current(frame) && session.snapshot().send_block.is_none())
                    .then_some(())
            })
            .flatten()
        })
        .unwrap()
    });
    view.update(&mut app, |view, _, cx| {
        view.run_palette("send", cx);
        assert!(view.sending.is_some(), "{}", view.status);
    })
    .unwrap();
    until(&mut app, |app| app.windows().is_empty().then_some(()));
    let sent: Vec<_> = store
        .thread_messages(&account.id, &parent.thread_id)
        .unwrap()
        .into_iter()
        .filter(|message| {
            message
                .body_text
                .as_deref()
                .is_some_and(|body| body.contains(EDIT))
        })
        .collect();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].folders.iter().any(|folder| folder == "Sent"));
    assert_eq!(sent[0].headers.in_reply_to, Some(MessageId::new(PARENT)));
    assert!(
        store
            .unsent_compose_drafts(&account.id)
            .unwrap()
            .iter()
            .all(|draft| draft.id != id)
    );
}

fn request_review(
    app: &mut TestAppContext,
    db: &Path,
    account: &AccountId,
    id: &str,
) -> WindowHandle<ComposeView> {
    thread::scope(|scope| {
        // request_send waits for the compose window to acknowledge that it
        // has painted the draft. Pump GPUI while the MCP client waits.
        let request =
            scope.spawn(|| Mcp::new(db, account).call("request_send", json!({"compose_id": id})));
        until(app, |_| request.is_finished().then_some(()));
        let result = request.join().unwrap();
        assert_eq!(result["opened"], true, "{result}");
        assert_eq!(result["transmitted"], false, "{result}");
        app.windows()
            .iter()
            .find_map(|window| window.downcast())
            .unwrap()
    })
}

fn until<T>(
    app: &mut TestAppContext,
    mut ready: impl FnMut(&mut TestAppContext) -> Option<T>,
) -> T {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        app.run_until_parked();
        if let Some(result) = ready(app) {
            return result;
        }
        assert!(
            Instant::now() < deadline,
            "timed out driving the compose window"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

struct Mcp(fell_mcp::Session);

impl Mcp {
    fn new(db: &Path, account: &AccountId) -> Self {
        let mut server =
            fell_mcp::Session::new(Store::open(db).unwrap(), account.clone(), AGENT).unwrap();
        server.handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#).unwrap();
        server.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        Self(server)
    }

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        let request = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":arguments}});
        let response: Value =
            serde_json::from_str(&self.0.handle_line(&request.to_string()).unwrap()).unwrap();
        let result = &response["result"];
        assert_eq!(result["isError"], false, "{name}: {response}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }
}

struct SmtpSink {
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<Vec<String>>>,
}

impl SmtpSink {
    fn start(listener: TcpListener, capture: PathBuf) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        listener.set_nonblocking(true).unwrap();
        let worker = thread::spawn(move || {
            let mut deliveries = Vec::new();
            loop {
                match listener.accept() {
                    Ok((stream, _)) => receive(stream, &capture, &mut deliveries),
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        if stopping.load(Ordering::Acquire) {
                            return deliveries;
                        }
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(err) => panic!("SMTP sink: {err}"),
                }
            }
        });
        Self {
            stop,
            worker: Some(worker),
        }
    }

    fn finish(mut self) -> Vec<String> {
        self.stop.store(true, Ordering::Release);
        self.worker.take().unwrap().join().unwrap()
    }
}

impl Drop for SmtpSink {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn receive(stream: TcpStream, capture: &Path, deliveries: &mut Vec<String>) {
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut session = BufReader::new(stream);
    session
        .get_mut()
        .write_all(b"220 loopback sink\r\n")
        .unwrap();
    loop {
        let mut line = String::new();
        if session.read_line(&mut line).unwrap() == 0 {
            return;
        }
        let response = match line.trim_end() {
            line if line.starts_with("EHLO ") => "250-loopback\r\n250 AUTH PLAIN\r\n",
            line if line.starts_with("AUTH PLAIN ") => "235 auth accepted\r\n",
            "MAIL FROM:<tessa@harbor.test>" => "250 sender accepted\r\n",
            "RCPT TO:<ruben@harbor.test>" => "250 recipient accepted\r\n",
            "DATA" => {
                session
                    .get_mut()
                    .write_all(b"354 enter message\r\n")
                    .unwrap();
                let mut mime = String::new();
                loop {
                    let mut line = String::new();
                    assert_ne!(session.read_line(&mut line).unwrap(), 0);
                    if line == ".\r\n" {
                        break;
                    }
                    mime.push_str(&line);
                }
                std::fs::write(capture, &mime).unwrap();
                deliveries.push(mime);
                "250 captured\r\n"
            }
            "QUIT" => {
                session.get_mut().write_all(b"221 bye\r\n").unwrap();
                return;
            }
            _ => "550 unexpected command\r\n",
        };
        session.get_mut().write_all(response.as_bytes()).unwrap();
    }
}
