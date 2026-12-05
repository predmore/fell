//! A subprocess host for ACP harnesses. The UI consumes Fell-owned events.

#![deny(unsafe_code)]

mod acp;
pub mod ai;
mod citations;
pub mod draft_assist;
mod events;
mod fell_tool;
mod harness;
mod launch_path;
mod process;
mod supervisor;
mod workspace;

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use futures::channel::{mpsc as async_mpsc, oneshot};
use serde_json::Value;

pub use citations::{MailCitation, mail_citation_tags, offered_mail_citations};
pub use events::HostEvents;
pub use fell_tool::{FELL_MCP_TOOLS, fell_tool};
pub use harness::{HarnessId, HarnessPreset, LaunchSpec};
pub use launch_path::resolve_program;
pub use supervisor::{SupervisorSpec, supervisor_main};

/// Configuration for a single ACP session and its Fell MCP server.
#[derive(Debug, Clone)]
pub struct SessionSpec {
    pub account: String,
    pub agent_id: String,
    /// Absolute path to `fell-mcp`.
    pub fell_mcp: PathBuf,
    pub store: Option<PathBuf>,
    pub mcp_scope: McpScope,
    /// Fell's untrusted-mail and sending rules, with the currently granted scopes.
    pub rules: String,
    /// Optional Linux subreaper that cleans up the harness and its descendants.
    /// Without it, the harness leads a process group for best-effort cleanup.
    pub supervisor: Option<SupervisorSpec>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum McpScope {
    #[default]
    Account,
    AskThread {
        thread_id: String,
        /// Fell resolved the harness from the panel default at launch.
        panel_default: bool,
    },
}

impl McpScope {
    pub fn ask_thread(&self) -> Option<&str> {
        match self {
            Self::Account => None,
            Self::AskThread { thread_id, .. } => Some(thread_id),
        }
    }

    fn args(self, agent_id: &str) -> Vec<String> {
        match self {
            Self::Account => Vec::new(),
            Self::AskThread {
                thread_id,
                panel_default,
            } => {
                let mut args = vec![
                    "--task-scope".into(),
                    "ask-context".into(),
                    "--task-thread".into(),
                    thread_id,
                ];
                if panel_default {
                    args.extend(["--task-panel-harness".into(), agent_id.into()]);
                }
                args
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TurnId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("agent session is closed")]
pub struct HostClosed;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PermissionId(pub u64);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OptionId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ModeId(pub String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mode {
    pub id: ModeId,
    pub name: String,
    pub description: Option<String>,
}

impl Mode {
    /// Recognize harness modes that advertise skipping their permission prompts.
    pub fn skips_prompts(&self) -> bool {
        permission_bypass(&format!("{} {}", self.id.0, self.name))
    }
}

impl ModeId {
    fn skips_prompts(&self, bypass_modes: &[ModeId]) -> bool {
        permission_bypass(&self.0) || bypass_modes.contains(self)
    }
}

fn permission_bypass(text: &str) -> bool {
    let text = text.to_lowercase();
    [
        "bypass",
        "yolo",
        "dangerous",
        "full access",
        "full-access",
        "auto-approve",
    ]
    .iter()
    .any(|word| text.contains(word))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthMethod {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Prompt {
    pub text: String,
    pub context: Vec<ContextRef>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextRef {
    /// The conversation attached to an Ask question.
    AskThread { account: String, thread_id: String },
    Thread {
        account: String,
        thread_id: String,
        /// The UI's chip label. Fell keeps mail subjects out of ACP prompts.
        subject: String,
    },
    Draft {
        account: String,
        draft_id: String,
        /// The UI's chip label. Fell keeps draft subjects out of ACP prompts.
        subject: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpSource {
    Meta,
    Name,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpTool {
    pub server: String,
    pub tool: String,
    pub source: McpSource,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ToolTruncation {
    pub input: bool,
    pub raw_output: bool,
    pub content: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCallInfo {
    pub id: String,
    pub title: String,
    pub kind: ToolKind,
    pub status: ToolStatus,
    /// Oversized JSON is represented as a string preview of the serialized value.
    pub raw_input: Option<Value>,
    pub raw_output: Option<Value>,
    pub content: String,
    pub truncated: ToolTruncation,
    /// Harness-reported MCP identity and the field it came from.
    pub mcp_tool: Option<McpTool>,
}

/// Patches only the supplied fields of the tool call with this ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCallDelta {
    pub id: String,
    pub title: Option<String>,
    pub kind: Option<ToolKind>,
    pub status: Option<ToolStatus>,
    pub raw_input: Option<Value>,
    pub raw_output: Option<Value>,
    pub content: Option<String>,
    /// Which fields supplied in this update were cut short.
    pub truncated: ToolTruncation,
    pub mcp_tool: Option<McpTool>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    SwitchMode,
    #[default]
    Other,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanEntry {
    pub content: String,
    pub priority: PlanPriority,
    pub status: PlanStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanPriority {
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanStatus {
    Pending,
    InProgress,
    Completed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionOption {
    pub id: OptionId,
    pub name: String,
    pub kind: PermissionKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnEndReason {
    EndTurn,
    Cancelled,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Crashed,
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitInfo {
    Code(i32),
    Signal(i32),
    Unknown,
}

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("agent program was not found: {0}")]
    NotFound(PathBuf),
    #[error("agent program is not executable: {0}")]
    NotExecutable(PathBuf),
    #[error("expected an absolute path to {component}: {path}")]
    InvalidPath {
        component: &'static str,
        path: PathBuf,
    },
    #[error("agent could not start: {0}")]
    Spawn(#[source] io::Error),
    #[error("agent working directory: {0}")]
    Workspace(#[source] io::Error),
    #[error("agent worker could not start: {0}")]
    Worker(#[source] io::Error),
    #[error("agent process: {0}")]
    Process(#[source] io::Error),
    #[error("ACP protocol: {0}")]
    Protocol(String),
    #[error("AI task requested permission")]
    TaskPermission,
    #[error("AI harness skips permission prompts")]
    TaskPermissionMode,
    #[error("AI returned an invalid answer")]
    TaskOutput,
}

#[derive(Debug)]
pub enum HostEvent {
    Initialized {
        agent_name: Option<String>,
        agent_version: Option<String>,
        auth_methods: Vec<AuthMethod>,
    },
    Started {
        agent_name: Option<String>,
        agent_version: Option<String>,
        modes: Vec<Mode>,
        current_mode: Option<ModeId>,
    },
    NeedsAuth {
        methods: Vec<AuthMethod>,
    },
    IgnoredEnvironment {
        name: String,
    },
    TurnStarted {
        turn: TurnId,
    },
    MessageChunk {
        turn: TurnId,
        text: String,
    },
    ThoughtChunk {
        turn: TurnId,
        text: String,
    },
    ToolCall(ToolCallInfo),
    ToolCallUpdate(ToolCallDelta),
    Plan(Vec<PlanEntry>),
    Permission {
        id: PermissionId,
        tool_call: ToolCallInfo,
        options: Vec<PermissionOption>,
    },
    PermissionWithdrawn {
        id: PermissionId,
    },
    ModeChanged {
        mode: ModeId,
    },
    TurnEnded {
        turn: TurnId,
        reason: TurnEndReason,
    },
    Exited {
        status: ExitInfo,
        stderr_tail: String,
    },
    Error(HostError),
}

pub trait AgentHost: Send {
    /// Submit a prompt. It starts when the session is ready and earlier turns have ended.
    /// Each accepted ID gets a `TurnEnded` event, including on shutdown or failure.
    fn prompt(&mut self, prompt: Prompt) -> Result<TurnId, HostClosed>;
    /// Cancel submitted turns and withdraw the active turn's permission requests.
    fn cancel(&mut self);
    /// Choose an offered option, or pass `None` to cancel the permission request.
    fn answer_permission(&mut self, id: PermissionId, option: Option<OptionId>);
    fn set_mode(&mut self, mode: ModeId);
    /// Begin shutdown without blocking the caller.
    fn shutdown(&mut self);
}

enum Command {
    Prompt(TurnId, Prompt),
    Cancel(TurnId),
    Permission(PermissionId, Option<OptionId>),
    SetMode(ModeId),
}

pub struct AcpHost {
    commands: async_mpsc::UnboundedSender<Command>,
    stop: Option<oneshot::Sender<()>>,
    done: mpsc::Receiver<()>,
    stderr: process::StderrTail,
    fell_server: String,
    startup_resolved: Arc<AtomicBool>,
    next_turn: u64,
}

#[derive(Clone, Copy)]
enum SessionMode {
    Panel,
    Headless { max_output_bytes: usize },
}

struct SessionSetup {
    rules: String,
    supervisor: Option<SupervisorSpec>,
    mcp: Option<McpSession>,
}

struct McpSession {
    account: String,
    agent_id: String,
    command: PathBuf,
    store: Option<PathBuf>,
    scope_args: Vec<String>,
    claude_allowed_tool: Option<&'static str>,
}

impl AcpHost {
    /// Start a worker. Harness launch and handshake failures are reported on the event stream.
    pub fn start(
        launch: LaunchSpec,
        session: SessionSpec,
    ) -> Result<(Self, HostEvents), HostError> {
        let scope_args = session.mcp_scope.args(&session.agent_id);
        let setup = SessionSetup {
            rules: session.rules,
            supervisor: session.supervisor,
            mcp: Some(McpSession {
                account: session.account,
                agent_id: session.agent_id,
                command: session.fell_mcp,
                store: session.store,
                scope_args,
                claude_allowed_tool: None,
            }),
        };
        Self::start_session(launch, setup, SessionMode::Panel, None)
    }

    fn start_session(
        launch: LaunchSpec,
        setup: SessionSetup,
        mode: SessionMode,
        task_slot: Option<Arc<ai::TaskSlot>>,
    ) -> Result<(Self, HostEvents), HostError> {
        let (commands, command_rx) = async_mpsc::unbounded();
        let (events, event_rx) = events::channel();
        let (stop, stop_rx) = oneshot::channel();
        let (done_tx, done) = mpsc::channel();
        let environment: harness::Environment = std::env::vars_os().collect();
        let nonce = getrandom::u64().map_err(|error| HostError::Worker(io::Error::other(error)))?;
        let fell_server = format!("fell_{nonce:016x}");
        let startup_resolved = Arc::new(AtomicBool::new(false));
        let config = acp::SessionConfig {
            setup,
            mode,
            mcp_runtime_dir: environment
                .get(std::ffi::OsStr::new("XDG_RUNTIME_DIR"))
                .cloned(),
            fell_server: fell_server.clone(),
            startup_resolved: startup_resolved.clone(),
        };
        let stderr = process::StderrTail::default();
        let worker_stderr = stderr.clone();

        thread::Builder::new()
            .name("fell-agent-acp".into())
            .spawn(move || {
                // A headless task keeps its slot until the worker finishes cleanup.
                let _task_slot = task_slot;
                let mut commands = acp::Commands::new(command_rx);
                async_io::block_on(async {
                    if let Err(error) = process::run(
                        launch,
                        config,
                        environment,
                        &mut commands,
                        &events,
                        stop_rx,
                        &worker_stderr,
                    )
                    .await
                    {
                        let reason = TurnEndReason::Error(error.to_string());
                        events.send_terminal(HostEvent::Error(error));
                        commands.finish(&events, reason).await;
                    }
                });
                drop(events);
                let _ = done_tx.send(());
            })
            .map_err(HostError::Worker)?;

        Ok((
            Self {
                commands,
                stop: Some(stop),
                done,
                stderr,
                fell_server,
                startup_resolved,
                next_turn: 0,
            },
            event_rx,
        ))
    }

    /// The name assigned to Fell's MCP server for this session.
    pub fn fell_server(&self) -> &str {
        &self.fell_server
    }

    /// The latest stderr from the harness, even while it is still starting.
    pub fn stderr_tail(&self) -> String {
        self.stderr.snapshot()
    }

    /// Claim a retry before the worker receives the initialize response.
    /// The response may already have arrived even if the UI hasn't seen it.
    pub fn stop_before_initialize(&mut self) -> bool {
        if self.startup_resolved.swap(true, Ordering::AcqRel) {
            return false;
        }
        self.shutdown();
        true
    }

    /// Begin shutdown and wait up to `timeout` for process reaping and directory cleanup.
    pub fn shutdown_and_wait(&mut self, timeout: Duration) -> bool {
        self.shutdown();
        !matches!(
            self.done.recv_timeout(timeout),
            Err(mpsc::RecvTimeoutError::Timeout)
        )
    }
}

impl AgentHost for AcpHost {
    fn prompt(&mut self, prompt: Prompt) -> Result<TurnId, HostClosed> {
        let turn = TurnId(self.next_turn + 1);
        self.commands
            .unbounded_send(Command::Prompt(turn, prompt))
            .map_err(|_| HostClosed)?;
        self.next_turn = turn.0;
        Ok(turn)
    }

    fn cancel(&mut self) {
        if self.next_turn != 0 {
            let _ = self
                .commands
                .unbounded_send(Command::Cancel(TurnId(self.next_turn)));
        }
    }

    fn answer_permission(&mut self, id: PermissionId, option: Option<OptionId>) {
        let _ = self
            .commands
            .unbounded_send(Command::Permission(id, option));
    }

    fn set_mode(&mut self, mode: ModeId) {
        let _ = self.commands.unbounded_send(Command::SetMode(mode));
    }

    fn shutdown(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.commands.close_channel();
    }
}

impl Drop for AcpHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}
