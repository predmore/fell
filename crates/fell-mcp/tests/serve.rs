use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use fell_core::{Account, AccountId, AgentGrant, BackendKind, Store};
use serde_json::{Value, json};

const TIMEOUT: Duration = Duration::from_secs(10);

struct Server {
    child: Child,
    input: ChildStdin,
    output: Receiver<Value>,
}

impl Server {
    fn start(root: &Path) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_fell-mcp"));
        command
            .args(["serve", "--account", "demo", "--agent", "codex"])
            .env_clear()
            .env("HOME", root)
            .env("FELL_LOG", "debug")
            .env("FELL_DRAFT_SOCK", root.join("runtime/draft.sock"))
            .env("FELL_DRAFT_ROOT", root.join("drafts"))
            .env("FELL_COMPOSE_INDEX", root.join("data/compose-stores"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        for (name, dir) in [
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_RUNTIME_DIR", "runtime"),
        ] {
            let path = root.join(dir);
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&path)
                .unwrap();
            command.env(name, path);
        }
        assert_eq!(
            root.join("runtime")
                .metadata()
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let mut child = command.spawn().unwrap();
        let input = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, output) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let response =
                    serde_json::from_str(&line.unwrap()).expect("one JSON frame per line");
                if tx.send(response).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            input,
            output,
        }
    }

    fn send(&mut self, request: Value) {
        writeln!(self.input, "{request}").unwrap();
    }

    fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let response = self
            .output
            .recv_timeout(TIMEOUT)
            .expect("fell-mcp did not answer");
        assert_eq!(response["id"], id, "{response}");
        response["result"].clone()
    }

    fn tools_changed(&self) {
        assert_eq!(
            self.output
                .recv_timeout(TIMEOUT)
                .expect("idle fell-mcp did not report a grant change"),
            json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"})
        );
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn an_idle_server_announces_grants_revocation_and_undo() {
    let sandbox = tempfile::tempdir().unwrap();
    let db = sandbox.path().join("data/fell/mail.db");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    let store = Store::open(db).unwrap();
    let account = AccountId("demo".into());
    store
        .upsert_account(&Account {
            id: account.clone(),
            display_name: "Demo".into(),
            email: "demo@example.com".into(),
            backend_kind: BackendKind::Bridge,
        })
        .unwrap();
    let initial = AgentGrant::enabled(true, false, false);
    store.set_agent_grant(&account, "codex", initial).unwrap();
    let first = store.list_agent_grants().unwrap().pop().unwrap();

    let mut server = Server::start(sandbox.path());
    let init = server.request(1, "initialize", json!({"protocolVersion": "2025-06-18"}));
    assert_eq!(init["protocolVersion"], "2025-06-18");
    assert_eq!(init["capabilities"]["tools"]["listChanged"], true);
    server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let tools = server.request(2, "tools/list", json!({}));
    let has_tool = |list: &Value, name: &str| {
        list["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == name)
    };
    assert!(has_tool(&tools, "list_folders"));
    assert!(!has_tool(&tools, "archive"));

    // The UI uses this same revision-checked write on its own connection.
    let triage = store
        .update_agent_grant(&first, AgentGrant::enabled(true, true, false))
        .unwrap()
        .unwrap();
    server.tools_changed();
    assert!(has_tool(
        &server.request(3, "tools/list", json!({})),
        "archive"
    ));

    let revoked = store
        .update_agent_grant(&triage, AgentGrant::DISABLED)
        .unwrap()
        .unwrap();
    server.tools_changed();
    assert_eq!(
        server.request(4, "tools/list", json!({}))["tools"],
        json!([])
    );
    let call = json!({"name": "list_folders", "arguments": {}});
    assert_eq!(
        server.request(5, "tools/call", call.clone())["isError"],
        true
    );

    store
        .update_agent_grant(&revoked, initial)
        .unwrap()
        .unwrap();
    server.tools_changed();
    assert_eq!(server.request(6, "tools/list", json!({})), tools);
    assert_eq!(server.request(7, "tools/call", call)["isError"], false);
}

#[test]
fn debug_log_excludes_draft_text_and_tool_inputs() {
    let sandbox = tempfile::tempdir().unwrap();
    let db = sandbox.path().join("data/fell/mail.db");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    let store = Store::open(db).unwrap();
    let account = AccountId("demo".into());
    store
        .upsert_account(&Account {
            id: account.clone(),
            display_name: "Demo".into(),
            email: "demo@example.com".into(),
            backend_kind: BackendKind::Bridge,
        })
        .unwrap();
    store
        .set_agent_grant(&account, "codex", AgentGrant::enabled(true, false, true))
        .unwrap();

    let mut server = Server::start(sandbox.path());
    server.request(1, "initialize", json!({"protocolVersion": "2025-06-18"}));
    let body = "user: synthetic private draft text with `<p>`";
    let token = "synthetic-token-in-tool-input";
    let created = server.request(
        2,
        "tools/call",
        json!({"name": "create_draft", "arguments": {"to": ["reader@example.test"], "body": body}}),
    );
    assert_eq!(created["isError"], false, "{created}");
    let response: Value =
        serde_json::from_str(created["content"][0]["text"].as_str().unwrap()).unwrap();
    let edited = server.request(
        3,
        "tools/call",
        json!({"name": "edit_draft", "arguments": {
            "draft_id": response["compose_id"], "base_revision": 1,
            "edits": [{"old": "no matching line", "new": token}]
        }}),
    );
    assert_eq!(edited["isError"], true, "{edited}");
    let error: Value =
        serde_json::from_str(edited["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(
        error["untrusted_email_content"]["error"]
            .as_str()
            .unwrap()
            .contains(body),
        "{error}"
    );

    let long_body = format!("{body}\n{}", "x".repeat(256 * 1024));
    let replaced = server.request(
        4,
        "tools/call",
        json!({"name": "replace_draft_body", "arguments": {
            "draft_id": response["compose_id"], "body": long_body
        }}),
    );
    assert_eq!(replaced["isError"], false);
    let replacement: Value =
        serde_json::from_str(replaced["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(replacement["content_omitted"], true);
    assert_eq!(
        replacement["untrusted_email_content"]["previous_body"],
        format!("{body}\n")
    );
    let rejected = server.request(
        5,
        "tools/call",
        json!({"name": "edit_draft", "arguments": {
            "draft_id": response["compose_id"], "base_revision": 1,
            "edits": [{"old": "no matching line", "new": token}]
        }}),
    );
    assert_eq!(rejected["isError"], true);
    let text = rejected["content"][0]["text"].as_str().unwrap();
    assert!(text.len() < 1024);
    assert!(!text.contains(body));
    let rejection: Value = serde_json::from_str(text).unwrap();
    assert_eq!(rejection["ok"], false);
    assert_eq!(rejection["transmitted"], false);
    assert_eq!(rejection["content_omitted"], true);
    assert_eq!(rejection["draft_id"], response["compose_id"]);
    assert_eq!(rejection["cwd"], response["cwd"]);
    assert_eq!(
        rejection["untrusted_email_content"]["error"],
        "the text you tried to edit has changed"
    );

    let too_large = server.request(
        6,
        "tools/call",
        json!({"name": "replace_draft_body", "arguments": {
            "draft_id": response["compose_id"], "body": "must not overwrite the large body"
        }}),
    );
    assert_eq!(too_large["isError"], true);
    let refused: Value =
        serde_json::from_str(too_large["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(
        refused["untrusted_email_content"]["error"]
            .as_str()
            .unwrap()
            .contains("the previous body is too large to return as a backup")
    );
    let folder = Path::new(response["cwd"].as_str().unwrap());
    assert!(
        std::fs::read_to_string(folder.join("draft.md"))
            .unwrap()
            .contains(&long_body)
    );

    let path = sandbox.path().join("state/fell/logs/fell.log");
    let log = std::fs::read_to_string(&path).unwrap();
    assert!(log.contains("MCP tool completed"));
    assert!(log.contains("MCP tool failed"));
    assert!(!log.contains(body));
    assert!(!log.contains(token));
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
}
