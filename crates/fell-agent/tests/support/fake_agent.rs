//! Scripted ACP fixture. Build with --features test-agent for integration tests.

#![deny(unsafe_code)]

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use agent_client_protocol as sdk;
use blocking::Unblock;
use fell_agent::{
    AcpHost, AgentHost, HostEvent, LaunchSpec, Prompt, SessionSpec, SupervisorSpec, supervisor_main,
};
use futures::StreamExt;
use futures::channel::mpsc;
use futures::lock::Mutex;
use rustix::io::{FdFlags, fcntl_setfd};
use rustix::process::{Signal, getpid, kill_process};
use sdk::v1::{ConnectionTo, Responder, schema as wire};
use serde::Deserialize;
use serde_json::{Value, json};

const SESSION_ID: &str = "fake-session";

#[derive(Default, Deserialize)]
#[serde(default)]
struct Script {
    auth_required: bool,
    list_auth_method: bool,
    new_error: bool,
    bypass_permissions: bool,
    startup_mode: Option<StartupMode>,
    standard_prompt: bool,
    wait_for_initialize: bool,
    wait_for_new: bool,
    startup_stderr: usize,
    slow_input_burst: Option<usize>,
    ignore_term_and_eof: bool,
    grandchild: bool,
    term_notice: Option<PathBuf>,
    detached_pid: Option<PathBuf>,
    turns: Vec<Vec<Action>>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StartupMode {
    Read,
    Permissive,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Action {
    Update {
        update: wire::SessionUpdate,
    },
    Permission {
        tool_call: wire::ToolCallUpdate,
        options: Vec<wire::PermissionOption>,
        #[serde(default)]
        cancel: bool,
        #[serde(default)]
        extra: usize,
    },
    WaitForCancel,
    RequestFsAndTerminal,
    Burst {
        count: usize,
    },
    JunkNotifications {
        count: usize,
    },
    OversizedLine,
    Crash {
        code: i32,
        stderr_bytes: usize,
    },
    Terminate,
    End {
        reason: wire::StopReason,
    },
    Error,
}

struct Report(std::sync::Mutex<File>);

impl Report {
    fn open(path: impl AsRef<Path>) -> Self {
        let file = OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)
            .unwrap();
        Self(std::sync::Mutex::new(file))
    }

    fn log(&self, what: &str, data: Value) {
        writeln!(
            self.0.lock().unwrap(),
            "{}",
            json!({"what": what, "data": data})
        )
        .unwrap();
    }
}

fn main() -> sdk::Result<()> {
    let mut os_args = std::env::args_os().skip(1);
    let first = os_args.next().expect("script path or fixture mode");
    if first == "--supervisor" {
        supervisor_main(os_args);
    }
    if first == "--detached" {
        detach(Path::new(&os_args.next().unwrap()));
    }
    let mut args = os_args.map(|arg| arg.into_string().unwrap());
    if first == "--grandchild" {
        let mut signals = ignore_term();
        println!("{}", std::process::id());
        if let Some(path) = args.next() {
            assert!(async_io::block_on(signals.next()).unwrap().is_ok());
            fs::write(path, "SIGTERM").unwrap();
        }
        park_forever();
    }
    if first == "--parent" {
        return parent_mode(
            args.next().unwrap(),
            args.next().unwrap(),
            &args.next().unwrap(),
            args.next().map(PathBuf::from),
        );
    }
    let report = Report::open(args.next().expect("report path"));
    let script_path = PathBuf::from(first);
    let script: Script = serde_json::from_reader(File::open(&script_path).unwrap()).unwrap();
    let signals = script.ignore_term_and_eof.then(ignore_term);
    let grandchild = script
        .grandchild
        .then(|| start_grandchild(script.term_notice.as_deref()));
    if let Some(path) = &script.detached_pid {
        assert!(
            Command::new(std::env::current_exe().unwrap())
                .arg("--detached")
                .arg(path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
        );
    }
    report.log(
        "boot",
        json!({
            "pid": std::process::id(),
            "grandchild": grandchild,
            "fds": fs::read_dir("/proc/self/fd").unwrap().flatten()
                .filter_map(|entry| fs::read_link(entry.path()).ok())
                .filter_map(|path| path.into_os_string().into_string().ok())
                .collect::<Vec<_>>(),
            "cwd": std::env::current_dir().unwrap(),
            "argv": args.collect::<Vec<_>>(),
            "environment": {
                "path": std::env::var("PATH").ok(),
                "secret": std::env::var("FELL_TEST_SECRET").ok(),
                "runtime": std::env::var("XDG_RUNTIME_DIR").ok(),
                "dbus": std::env::var("DBUS_SESSION_BUS_ADDRESS").ok(),
                "wayland": std::env::var("WAYLAND_DISPLAY").ok(),
                "explicit": std::env::var("ACP_TEST_PASSED").ok(),
            },
        }),
    );

    run(script, report, script_path, signals)
}

fn run(
    script: Script,
    report: Report,
    script_path: PathBuf,
    _signals: Option<async_signal::Signals>,
) -> sdk::Result<()> {
    let ignore_eof = script.ignore_term_and_eof;
    if script.startup_stderr != 0 {
        write_stderr(script.startup_stderr);
    }
    if let Some(count) = script.slow_input_burst {
        slow_input(count, &script_path);
        return Ok(());
    }
    let result = async_io::block_on(serve(script, Arc::new(report), &script_path));
    if ignore_eof {
        park_forever();
    }
    result
}

fn slow_input(count: usize, script_path: &Path) {
    let mut stdin = std::io::stdin().lock();
    let request = read_rpc(&mut stdin);
    assert_eq!(request["method"], "initialize");
    write_rpc_result(&request, json!({"protocolVersion": 1}));
    let request = read_rpc(&mut stdin);
    assert_eq!(request["method"], "session/new");
    write_rpc_result(&request, json!({"sessionId": SESSION_ID}));

    // Read only a pipe buffer of a prompt that's much larger than the pipe.
    // The test releases the rest of the read after receiving all the updates.
    assert!(!stdin.fill_buf().unwrap().is_empty());
    write_notifications(
        count,
        "session/update",
        json!({
            "sessionId": SESSION_ID,
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": "x"},
            },
        }),
    )
    .unwrap();
    std::io::stdout().flush().unwrap();
    async_io::block_on(wait_for_gate(&script_path.with_extension("resume-stdin")));
    let request = read_rpc(&mut stdin);
    assert_eq!(request["method"], "session/prompt");
    write_rpc_result(&request, json!({"stopReason": "end_turn"}));
    assert!(stdin.fill_buf().unwrap().is_empty());
}

fn read_rpc(stdin: &mut impl BufRead) -> Value {
    let mut line = String::new();
    stdin.read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

fn write_rpc_result(request: &Value, result: Value) {
    println!(
        "{}",
        json!({"jsonrpc": "2.0", "id": request["id"], "result": result})
    );
}

#[allow(unsafe_code)]
fn detach(pid_file: &Path) -> ! {
    // SAFETY: This dedicated fixture mode is single-threaded. Each fork
    // parent exits immediately, and the final child starts a new session.
    unsafe {
        for _ in 0..2 {
            match libc::fork() {
                -1 => libc::_exit(1),
                0 => {}
                _ => libc::_exit(0),
            }
        }
        assert!(libc::setsid() > 0);
    }
    let _signals = ignore_term();
    let ready = pid_file.with_extension("ready");
    fs::write(&ready, std::process::id().to_string()).unwrap();
    fs::rename(ready, pid_file).unwrap();
    park_forever()
}

fn ignore_term() -> async_signal::Signals {
    async_signal::Signals::new([async_signal::Signal::Term]).unwrap()
}

fn park_forever() -> ! {
    loop {
        std::thread::park();
    }
}

#[expect(
    clippy::zombie_processes,
    reason = "the test process adopts and reaps the grandchild"
)]
fn start_grandchild(term_notice: Option<&Path>) -> u32 {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .arg("--grandchild")
        .args(term_notice)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut ready)
        .unwrap();
    assert_eq!(ready.trim().parse::<u32>().unwrap(), child.id());
    // The integration test adopts and reaps this fixture after the host kills the group.
    child.id()
}

fn parent_mode(
    script: String,
    report: String,
    action: &str,
    program: Option<PathBuf>,
) -> sdk::Result<()> {
    let helper = std::env::current_exe().unwrap();
    let host_only = File::create(Path::new(&report).with_extension("host-only")).unwrap();
    fcntl_setfd(&host_only, FdFlags::empty()).unwrap();
    let (mut host, mut events) = AcpHost::start(
        LaunchSpec {
            program: program.unwrap_or_else(|| helper.clone()),
            args: vec![script, report.clone()],
            cwd: None,
            session_access: false,
            pass_env: vec!["ACP_TEST_PASSED".into()],
        },
        SessionSpec {
            account: "parent-test".into(),
            agent_id: "fake".into(),
            fell_mcp: helper,
            store: None,
            mcp_scope: fell_agent::McpScope::Account,
            rules: "rules".into(),
            supervisor: Some(SupervisorSpec {
                subcommand: Some("--supervisor".into()),
            }),
        },
    )
    .unwrap();
    let started = async_io::block_on(async {
        while let Some(event) = events.next().await {
            match event {
                HostEvent::Started { .. } => return true,
                HostEvent::Error(error) if action == "start-error" => {
                    println!("{error}");
                    return false;
                }
                HostEvent::Error(error) => panic!("{error}"),
                HostEvent::Exited {
                    status,
                    stderr_tail,
                } => {
                    panic!("harness exited during handshake with {status:?}: {stderr_tail}");
                }
                _ => {}
            }
        }
        panic!("worker exited during handshake");
    });
    if !started {
        return Ok(());
    }
    let first = fs::read_to_string(&report).unwrap();
    let boot: Value = serde_json::from_str(first.lines().next().unwrap()).unwrap();
    println!("{}", boot["data"]["pid"]);
    if action == "crash" {
        park_forever();
    }
    let mut command = String::new();
    std::io::stdin().read_line(&mut command).unwrap();
    assert_eq!(command.trim_end(), action);
    match action {
        "stop" => host.shutdown(),
        "exit" => {
            host.prompt(Prompt {
                text: "exit".into(),
                context: vec![],
            })
            .unwrap();
        }
        _ => panic!("unexpected host fixture action {action}"),
    }
    async_io::block_on(async {
        while let Some(event) = events.next().await {
            match event {
                HostEvent::TurnEnded { reason, .. } => println!("{reason:?}"),
                HostEvent::Exited { status, .. } => {
                    println!("{status:?}");
                    return;
                }
                HostEvent::Error(error) => panic!("{error}"),
                _ => {}
            }
        }
        panic!("worker closed without reporting harness status");
    });
    Ok(())
}

async fn wait_for_gate(path: &Path) {
    while !path.exists() {
        async_io::Timer::after(Duration::from_millis(10)).await;
    }
}

fn write_stderr(count: usize) {
    let mut stderr = std::io::stderr().lock();
    stderr.write_all(&vec![b'e'; count]).unwrap();
    stderr.write_all(b"\nlast stderr line\n").unwrap();
    stderr.flush().unwrap();
}

async fn serve(script: Script, report: Arc<Report>, script_path: &Path) -> sdk::Result<()> {
    let initialize_log = report.clone();
    let session_log = report.clone();
    let mode_log = report.clone();
    let initialize_gate = script_path.with_extension("initialize");
    let new_gate = script_path.with_extension("new");
    let (cancel_tx, cancel_rx) = mpsc::unbounded();
    let cancels = Arc::new(Mutex::new(cancel_rx));
    let mut turns = script.turns.into_iter();
    let running = Arc::new(AtomicBool::new(false));
    sdk::Agent
        .v1()
        .name("fell-fake-acp-agent")
        .on_receive_request(
            async move |request: wire::InitializeRequest, responder, _| {
                initialize_log.log("initialize", serde_json::to_value(&request).unwrap());
                if script.wait_for_initialize {
                    wait_for_gate(&initialize_gate).await;
                }
                let capabilities = if script.standard_prompt {
                    wire::SessionCapabilities::new()
                        .system_prompt(wire::SessionSystemPromptCapabilities::new())
                } else {
                    wire::SessionCapabilities::new()
                };
                let auth_methods = if script.list_auth_method {
                    vec![wire::AuthMethod::Agent(
                        wire::AuthMethodAgent::new("login", "Log in")
                            .description("Run the harness login"),
                    )]
                } else {
                    Vec::new()
                };
                responder.respond(
                    wire::InitializeResponse::new(request.protocol_version)
                        .agent_info(wire::Implementation::new("fake-acp", "1.2.3"))
                        .agent_capabilities(
                            wire::AgentCapabilities::new().session_capabilities(capabilities),
                        )
                        .auth_methods(auth_methods),
                )
            },
            sdk::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: wire::NewSessionRequest, responder, cx| {
                session_log.log("new", serde_json::to_value(&request).unwrap());
                if script.wait_for_new {
                    wait_for_gate(&new_gate).await;
                }
                if script.auth_required {
                    return responder.respond_with_error(sdk::Error::auth_required());
                }
                if script.new_error {
                    return responder.respond_with_error(sdk::Error::new(
                        sdk::ErrorCode::INTERNAL_ERROR,
                        "fixture session error",
                    ));
                }
                let mut modes = vec![
                    wire::SessionMode::new("read", "Read"),
                    wire::SessionMode::new("plan", "Plan"),
                ];
                if script.bypass_permissions || script.startup_mode.is_some() {
                    modes.push(wire::SessionMode::new("permissive", "Bypass permissions"));
                }
                if let Some(startup_mode) = script.startup_mode {
                    let id = match startup_mode {
                        StartupMode::Read => "read",
                        StartupMode::Permissive => "permissive",
                    };
                    cx.send_notification(wire::SessionNotification::new(
                        SESSION_ID,
                        wire::SessionUpdate::CurrentModeUpdate(wire::CurrentModeUpdate::new(id)),
                    ))?;
                }
                let current_mode = if script.bypass_permissions {
                    "permissive"
                } else {
                    "read"
                };
                responder.respond(
                    wire::NewSessionResponse::new(SESSION_ID)
                        .modes(wire::SessionModeState::new(current_mode, modes)),
                )
            },
            sdk::on_receive_request!(),
        )
        .on_receive_notification(
            async move |request: wire::CancelNotification, _| {
                assert_eq!(&*request.session_id.0, SESSION_ID);
                let _ = cancel_tx.unbounded_send(());
                Ok(())
            },
            sdk::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: wire::SetSessionModeRequest, responder, _| {
                assert_eq!(&*request.session_id.0, SESSION_ID);
                mode_log.log("mode", json!(request.mode_id));
                responder.respond(wire::SetSessionModeResponse::new())
            },
            sdk::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: wire::PromptRequest, responder, cx: ConnectionTo<sdk::Client>| {
                assert_eq!(&*request.session_id.0, SESSION_ID);
                assert!(
                    !running.swap(true, Ordering::SeqCst),
                    "overlapping session/prompt"
                );
                report.log("prompt", serde_json::to_value(&request).unwrap());
                let actions = turns.next().expect("unexpected prompt");
                cx.spawn(run_turn(
                    cx.clone(),
                    responder,
                    actions,
                    running.clone(),
                    cancels.clone(),
                    report.clone(),
                ))
            },
            sdk::on_receive_request!(),
        )
        .connect_to(sdk::ByteStreams::new(
            Unblock::new(std::io::stdout()),
            Unblock::new(std::io::stdin()),
        ))
        .await
}

async fn run_turn(
    cx: ConnectionTo<sdk::Client>,
    responder: Responder<wire::PromptResponse>,
    actions: Vec<Action>,
    running: Arc<AtomicBool>,
    cancels: Arc<Mutex<mpsc::UnboundedReceiver<()>>>,
    report: Arc<Report>,
) -> sdk::Result<()> {
    for action in actions {
        match action {
            Action::Update { update } => {
                cx.send_notification(wire::SessionNotification::new(SESSION_ID, update))?
            }
            Action::Permission {
                tool_call,
                options,
                cancel,
                extra,
            } => {
                let request = wire::RequestPermissionRequest::new(SESSION_ID, tool_call, options);
                let pending: Vec<_> = (0..extra)
                    .map(|_| cx.send_request(request.clone()))
                    .collect();
                let sent = cx.send_request(request);
                if cancel {
                    sent.cancellation_handle().cancel()?;
                }
                let answer = sent.block_task().await?;
                report.log("permission", serde_json::to_value(answer.outcome).unwrap());
                if !pending.is_empty() {
                    cx.send_notification(wire::SessionNotification::new(
                        SESSION_ID,
                        wire::SessionUpdate::AgentMessageChunk(wire::ContentChunk::new(
                            "extra permission resolved".into(),
                        )),
                    ))?;
                    for sent in pending {
                        let answer = sent.block_task().await?;
                        report.log("permission", serde_json::to_value(answer.outcome).unwrap());
                    }
                }
            }
            Action::WaitForCancel => {
                cancels.lock().await.next().await.unwrap();
                report.log("cancel", Value::Null);
            }
            Action::RequestFsAndTerminal => {
                let read = cx
                    .send_request(wire::ReadTextFileRequest::new(
                        SESSION_ID,
                        "/does-not-exist",
                    ))
                    .block_task()
                    .await;
                let write = cx
                    .send_request(wire::WriteTextFileRequest::new(
                        SESSION_ID,
                        PathBuf::from("/does-not-exist"),
                        "test fixture",
                    ))
                    .block_task()
                    .await;
                let term = cx
                    .send_request(wire::CreateTerminalRequest::new(
                        SESSION_ID,
                        "/does-not-exist",
                    ))
                    .block_task()
                    .await;
                report.log(
                    "rejected",
                    json!([
                        read.unwrap_err().code,
                        write.unwrap_err().code,
                        term.unwrap_err().code
                    ]),
                );
            }
            Action::Burst { count } => {
                write_notifications(
                    count,
                    "session/update",
                    json!({
                        "sessionId": SESSION_ID,
                        "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "x"}}
                    }),
                )?;
                report.log("burst", json!(count));
            }
            Action::JunkNotifications { count } => {
                write_notifications(
                    count,
                    "fixture/unknown",
                    json!({
                        "sessionId": SESSION_ID,
                        "junk": "x".repeat(32 * 1024)
                    }),
                )?;
            }
            Action::OversizedLine => {
                // Deliberately break framing after the typed prompt was received.
                let mut stdout = std::io::stdout().lock();
                let bytes = [b'x'; 8192];
                for _ in 0..1025 {
                    if stdout.write_all(&bytes).is_err() {
                        break;
                    }
                }
                let _ = stdout.flush();
            }
            Action::Crash { code, stderr_bytes } => {
                write_stderr(stderr_bytes);
                std::process::exit(code);
            }
            Action::Terminate => {
                kill_process(getpid(), Signal::TERM).unwrap();
                park_forever();
            }
            Action::End { reason } => {
                running.store(false, Ordering::SeqCst);
                return responder.respond(wire::PromptResponse::new(reason));
            }
            Action::Error => {
                running.store(false, Ordering::SeqCst);
                return responder.respond_with_error(sdk::Error::new(
                    sdk::ErrorCode::INTERNAL_ERROR,
                    "fixture prompt error",
                ));
            }
        }
    }
    running.store(false, Ordering::SeqCst);
    responder.respond(wire::PromptResponse::new(wire::StopReason::EndTurn))
}

fn write_notifications(count: usize, method: &str, params: Value) -> sdk::Result<()> {
    // Write straight to the pipe so the fixture itself never queues the burst.
    let line = format!(
        "{}\n",
        json!({"jsonrpc": "2.0", "method": method, "params": params})
    );
    let mut stdout = std::io::stdout().lock();
    for _ in 0..count {
        stdout
            .write_all(line.as_bytes())
            .map_err(sdk::Error::into_internal_error)?;
    }
    Ok(())
}
