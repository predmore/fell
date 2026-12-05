//! Re-exec this test as the scripted ACP harness so Cargo always supplies
//! both executable paths, even when testing fell-mcp on its own.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::pin::pin;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use async_io::{Timer, block_on};
use fell_agent::{
    AcpHost, AgentHost, HostEvent, HostEvents, LaunchSpec, Prompt, SessionSpec, TurnEndReason,
};
use fell_core::message::Address;
use fell_core::{
    Account, AccountId, AgentGrant, BackendKind, Message, MessageHeaders, MessageId, RemoteId,
    Store, ThreadId,
};
use futures::StreamExt;
use futures::future::{Either, select};
use serde_json::{Value, json};

const MCP: &str = env!("CARGO_BIN_EXE_fell-mcp");
const ACCOUNT: &str = "acp-test";
const AGENT: &str = "scripted";
const TIMEOUT: Duration = Duration::from_secs(15);

fn main() {
    let mut args = std::env::args_os().skip(1);
    match args.next().as_deref().and_then(|arg| arg.to_str()) {
        Some("--fake-harness") => fake_harness(),
        Some("--isolated") => run(Path::new(&args.next().unwrap())),
        _ => {
            let root = tempfile::tempdir().unwrap();
            let mut isolate = Command::new(std::env::current_exe().unwrap());
            isolate
                .arg("--isolated")
                .arg(root.path())
                .env_clear()
                .env("HOME", root.path());
            for (name, dir) in [
                ("XDG_CONFIG_HOME", "config"),
                ("XDG_DATA_HOME", "data"),
                ("XDG_CACHE_HOME", "cache"),
                ("XDG_STATE_HOME", "state"),
                ("XDG_RUNTIME_DIR", "run"),
                ("TMPDIR", "tmp"),
            ] {
                let path = root.path().join(dir);
                std::fs::DirBuilder::new()
                    .mode(0o700)
                    .create(&path)
                    .unwrap();
                isolate.env(name, path);
            }
            assert!(
                isolate.status().unwrap().success(),
                "ACP/MCP integration failed"
            );
        }
    }
}

fn run(root: &Path) {
    let db = root.join("mail fixture.db");
    let store = Store::open(&db).unwrap();
    let account = AccountId(ACCOUNT.into());
    let thread = seed(&store, &account);
    let (mut host, mut events) = AcpHost::start(
        LaunchSpec {
            program: std::env::current_exe().unwrap(),
            args: vec!["--fake-harness".into()],
            cwd: None,
            session_access: false,
            pass_env: Vec::new(),
        },
        SessionSpec {
            account: ACCOUNT.into(),
            agent_id: AGENT.into(),
            fell_mcp: MCP.into(),
            store: Some(db),
            mcp_scope: fell_agent::McpScope::Account,
            rules: "Only the user sends mail.".into(),
            supervisor: None,
        },
    )
    .unwrap();
    assert!(matches!(
        next(&host, &mut events),
        HostEvent::Initialized { .. }
    ));
    assert!(matches!(
        next(&host, &mut events),
        HostEvent::Started { .. }
    ));
    assert_eq!(prompt(&mut host, &mut events, "list"), json!([]));

    store
        .set_agent_grant(&account, AGENT, AgentGrant::enabled(true, false, false))
        .unwrap();
    let read = prompt(&mut host, &mut events, "wait and list");
    assert!(has_tool(&read, "search"));
    assert!(!has_tool(&read, "archive"));
    let search = prompt(&mut host, &mut events, "search");
    assert_eq!(search["hits"][0]["thread_id"], thread.as_str());

    store
        .set_agent_grant(&account, AGENT, AgentGrant::enabled(true, true, false))
        .unwrap();
    let triage = prompt(&mut host, &mut events, "wait and list");
    assert!(has_tool(&triage, "archive"));

    let all_scopes = AgentGrant::enabled(true, true, true).with_annotation(true);
    store.set_agent_grant(&account, AGENT, all_scopes).unwrap();
    let full = prompt(&mut host, &mut events, "wait and list");
    let mut names = full
        .as_array()
        .unwrap()
        .iter()
        .map(|name| name.as_str().unwrap())
        .collect::<Vec<_>>();
    names.sort_unstable();
    assert_eq!(names, fell_agent::FELL_MCP_TOOLS);
    let requested = prompt(&mut host, &mut events, "request send");
    assert_eq!(requested["transmitted"], false);
    assert_eq!(requested["opened"], false);
    assert_eq!(store.unsent_compose_drafts(&account).unwrap().len(), 1);

    assert!(host.shutdown_and_wait(TIMEOUT));
    let event = next(&host, &mut events);
    assert!(
        matches!(
            event,
            HostEvent::Exited {
                status: fell_agent::ExitInfo::Code(0),
                ..
            }
        ),
        "{event:?}"
    );
    println!("ACP harness saw live grants and drove fell-mcp over stdio");
}

fn seed(store: &Store, account: &AccountId) -> ThreadId {
    store
        .upsert_account(&Account {
            id: account.clone(),
            display_name: "ACP test".into(),
            email: "fixture@example.test".into(),
            backend_kind: BackendKind::Bridge,
        })
        .unwrap();
    let id = MessageId::new("<invoice@example.test>");
    store
        .upsert_message(&Message {
            account_id: account.clone(),
            thread_id: ThreadId::from_message_id(&id),
            headers: MessageHeaders {
                message_id: id,
                proton_conversation_id: None,
                in_reply_to: None,
                references: Vec::new(),
                from: Address {
                    name: None,
                    email: "sender@example.test".into(),
                },
                subject: "Invoice".into(),
                date_unix: 100,
            },
            remote_id: RemoteId("invoice".into()),
            snippet: "An invoice for April".into(),
            body_text: Some("An invoice for April".into()),
            folders: vec!["INBOX".into()],
            labels: Vec::new(),
            arrived_via: Vec::new(),
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            unread: true,
            starred: false,
            has_attachment: false,
            archived: false,
            snooze_until: None,
            list_id: None,
            reply_to: None,
            attachment_names: Vec::new(),
            parts: None,
        })
        .unwrap()
}

fn next(host: &AcpHost, events: &mut HostEvents) -> HostEvent {
    match block_on(select(pin!(events.next()), Timer::after(TIMEOUT))) {
        Either::Left((Some(event), _)) => event,
        _ => panic!("no ACP event\n{}", host.stderr_tail()),
    }
}

fn prompt(host: &mut AcpHost, events: &mut HostEvents, text: &str) -> Value {
    let turn = host
        .prompt(Prompt {
            text: text.into(),
            context: Vec::new(),
        })
        .unwrap();
    assert!(matches!(next(host, events), HostEvent::TurnStarted { turn: id } if id == turn));
    let event = next(host, events);
    let HostEvent::MessageChunk { turn: id, text } = event else {
        panic!(
            "expected the harness report, got {event:?}\n{}",
            host.stderr_tail()
        );
    };
    assert_eq!(id, turn);
    assert!(
        matches!(next(host, events), HostEvent::TurnEnded { turn: id, reason: TurnEndReason::EndTurn } if id == turn)
    );
    serde_json::from_str(&text).unwrap()
}

fn has_tool(list: &Value, name: &str) -> bool {
    list.as_array().unwrap().iter().any(|tool| tool == name)
}

fn fake_harness() {
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    let init = read(&mut input).unwrap();
    assert_eq!(init["method"], "initialize");
    reply(&mut output, &init, json!({"protocolVersion": 1}));

    let new = read(&mut input).unwrap();
    assert_eq!(new["method"], "session/new");
    let entries = new["params"]["mcpServers"].as_array().unwrap();
    let [server] = entries.as_slice() else {
        panic!("expected just Fell, got {entries:?}")
    };
    // The harness has no desktop session; Fell hands fell-mcp its runtime
    // folder through the server entry.
    assert!(std::env::var_os("XDG_RUNTIME_DIR").is_none());
    let runtime = server["env"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "XDG_RUNTIME_DIR")
        .and_then(|entry| entry["value"].as_str())
        .map(std::path::PathBuf::from)
        .unwrap();
    let runtime = runtime.as_path();
    let name = server["name"].as_str().unwrap();
    assert!(
        name.strip_prefix("fell_")
            .is_some_and(|suffix| suffix.len() == 16)
    );
    assert_eq!(server["command"], MCP);
    assert_eq!(
        server["args"],
        json!([
            "serve",
            "--account",
            ACCOUNT,
            "--agent",
            AGENT,
            "--store",
            runtime.parent().unwrap().join("mail fixture.db")
        ])
    );
    let env = server["env"].as_array().unwrap().iter().map(|entry| {
        (
            entry["name"].as_str().unwrap(),
            entry["value"].as_str().unwrap(),
        )
    });
    let mut child = McpChild(
        Command::new(server["command"].as_str().unwrap())
            .args(
                server["args"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|arg| arg.as_str().unwrap()),
            )
            // The test-utils build of fell-core requires explicit draft locations.
            .env("FELL_DRAFT_SOCK", runtime.join("editor.sock"))
            .env("FELL_DRAFT_ROOT", runtime.join("drafts"))
            .env("FELL_COMPOSE_INDEX", runtime.join("compose-index"))
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut mcp_in = child.0.stdin.take().unwrap();
    let mut mcp_out = BufReader::new(child.0.stdout.take().unwrap());
    let mut rpc = |method: &str, params: Value| exchange(&mut mcp_in, &mut mcp_out, method, params);
    let init = rpc(
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "fake ACP harness", "version": "1"}}),
    );
    assert_eq!(init["capabilities"]["tools"]["listChanged"], true);
    write(
        &mut mcp_in,
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    );
    reply(&mut output, &new, json!({"sessionId": "scripted"}));

    while let Some(request) = read(&mut input) {
        assert_eq!(request["method"], "session/prompt");
        // The first prompt leads with Fell's rules; the action is the
        // last block.
        let blocks = request["params"]["prompt"].as_array().unwrap();
        let action = blocks.last().unwrap()["text"].as_str().unwrap();
        if action == "wait and list" {
            // Intentionally send no MCP request until the idle notification arrives.
            assert_eq!(
                read(&mut mcp_out).unwrap(),
                json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"})
            );
        }
        let mut rpc =
            |method: &str, params: Value| exchange(&mut mcp_in, &mut mcp_out, method, params);
        let report = match action {
            "list" | "wait and list" => Value::Array(
                rpc("tools/list", json!({}))["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|tool| tool["name"].clone())
                    .collect(),
            ),
            "search" => tool_result(rpc(
                "tools/call",
                json!({"name": "search", "arguments": {"query": "invoice", "mode": "keyword"}}),
            )),
            "request send" => {
                let draft = tool_result(rpc(
                    "tools/call",
                    json!({"name": "create_draft", "arguments": {"to": ["reader@example.test"], "subject": "Review", "body": "mail fixture"}}),
                ));
                let error = exchange_frame(
                    &mut mcp_in,
                    &mut mcp_out,
                    "tools/call",
                    json!({"name": "send", "arguments": {"draft_id": draft["compose_id"]}}),
                );
                assert_eq!(error["error"]["code"], -32602);
                tool_result(exchange(
                    &mut mcp_in,
                    &mut mcp_out,
                    "tools/call",
                    json!({"name": "request_send", "arguments": {"draft_id": draft["compose_id"], "send": true, "confirm": true}}),
                ))
            }
            _ => panic!("unexpected action {action}"),
        };
        write(
            &mut output,
            json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "scripted", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": report.to_string()}}}}),
        );
        reply(&mut output, &request, json!({"stopReason": "end_turn"}));
    }
    drop(mcp_in);
    assert!(child.0.wait().unwrap().success());
}

struct McpChild(Child);

impl Drop for McpChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn exchange(
    writer: &mut impl Write,
    reader: &mut impl BufRead,
    method: &str,
    params: Value,
) -> Value {
    let mut frame = exchange_frame(writer, reader, method, params);
    assert!(frame.get("result").is_some(), "{frame}");
    frame["result"].take()
}

fn exchange_frame(
    writer: &mut impl Write,
    reader: &mut impl BufRead,
    method: &str,
    params: Value,
) -> Value {
    write(
        writer,
        json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}),
    );
    let frame = read(reader).unwrap();
    assert_eq!(frame["id"], 1, "{frame}");
    frame
}

fn tool_result(value: Value) -> Value {
    assert_eq!(value["isError"], false, "{value}");
    serde_json::from_str(value["content"][0]["text"].as_str().unwrap()).unwrap()
}

fn reply(out: &mut impl Write, request: &Value, result: Value) {
    write(
        out,
        json!({"jsonrpc": "2.0", "id": request["id"], "result": result}),
    );
}

fn read(reader: &mut impl BufRead) -> Option<Value> {
    let mut line = String::new();
    (reader.read_line(&mut line).unwrap() != 0).then(|| serde_json::from_str(&line).unwrap())
}

fn write(writer: &mut impl Write, frame: Value) {
    writeln!(writer, "{frame}").unwrap();
    writer.flush().unwrap();
}
