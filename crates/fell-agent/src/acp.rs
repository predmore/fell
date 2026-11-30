mod tool;
mod transport;

use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::path::Path;
use std::pin::pin;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use agent_client_protocol as sdk;
use async_io::Async;
use futures::channel::{mpsc, oneshot};
use futures::future::{BoxFuture, Either, Fuse, FusedFuture, select};
use futures::{FutureExt, StreamExt};
use sdk::v1::{ConnectionTo, Responder, schema as wire};
use serde_json::Value;

use self::tool::{tool_call, tool_update};
use self::transport::transport;

use crate::{
    AuthMethod, Command, ContextRef, HostError, HostEvent, Mode, ModeId, OptionId, PermissionId,
    PermissionKind, PermissionOption, PlanEntry, PlanPriority, PlanStatus, Prompt, SessionSpec,
    ToolCallInfo, TurnEndReason, TurnId,
};

const EVENT_BACKLOG: usize = 256;
const MAX_ITEMS: usize = 32;
const MAX_PERMISSIONS: usize = 8;
const MAX_ID: usize = 1024;
const LABEL_LIMIT: usize = 4096;
const TEXT_LIMIT: usize = 64 * 1024;

type AgentConnection = ConnectionTo<sdk::Agent>;
type PermissionResponder = Responder<wire::RequestPermissionResponse>;
type PendingCall<T> = Fuse<BoxFuture<'static, sdk::Result<T>>>;

#[derive(Clone)]
pub(crate) struct ConnectionState {
    events: mpsc::UnboundedSender<HostEvent>,
    session: Arc<Mutex<State>>,
    active_turn: Arc<AtomicU64>,
}

#[derive(Default)]
struct State {
    session_id: Option<wire::SessionId>,
    current_mode: Option<ModeId>,
    turn: Option<TurnId>,
    cancelling: bool,
    next_permission: u64,
    permissions: Vec<PendingPermission>,
    overflow: Option<oneshot::Sender<()>>,
}

struct PendingPermission {
    id: PermissionId,
    offered: Vec<OptionId>,
    answer: oneshot::Sender<wire::RequestPermissionOutcome>,
}

impl ConnectionState {
    pub(crate) fn new(
        events: mpsc::UnboundedSender<HostEvent>,
        active_turn: Arc<AtomicU64>,
    ) -> Self {
        Self {
            events,
            session: Arc::new(Mutex::new(State::default())),
            active_turn,
        }
    }

    fn emit(&self, state: &mut State, event: HostEvent) {
        if self.events.len() < EVENT_BACKLOG && self.events.unbounded_send(event).is_ok() {
            return;
        }
        if let Some(overflow) = state.overflow.take() {
            let _ = overflow.send(());
        }
    }

    fn start_turn(&self, turn: TurnId) {
        let mut state = self.session.lock().unwrap();
        state.turn = Some(turn);
        self.active_turn.store(turn.0, Relaxed);
        self.emit(&mut state, HostEvent::TurnStarted { turn });
    }

    pub(crate) fn finish_turn(&self, reason: TurnEndReason) {
        let mut state = self.session.lock().unwrap();
        self.withdraw_permissions(&mut state);
        state.cancelling = false;
        if let Some(turn) = state.turn.take() {
            self.active_turn.store(0, Relaxed);
            let _ = self
                .events
                .unbounded_send(HostEvent::TurnEnded { turn, reason });
        }
    }

    fn cancel(
        &self,
        cx: &AgentConnection,
        session_id: &wire::SessionId,
        turn: TurnId,
    ) -> sdk::Result<()> {
        let mut state = self.session.lock().unwrap();
        // The requested turn may have finished while this command was queued.
        if state.turn == Some(turn) && !state.cancelling {
            state.cancelling = true;
            cx.send_notification(wire::CancelNotification::new(session_id.clone()))?;
            self.withdraw_permissions(&mut state);
        }
        Ok(())
    }

    fn withdraw_permissions(&self, state: &mut State) {
        for pending in state.permissions.drain(..) {
            let _ = pending
                .answer
                .send(wire::RequestPermissionOutcome::Cancelled);
            let _ = self
                .events
                .unbounded_send(HostEvent::PermissionWithdrawn { id: pending.id });
        }
    }

    fn answer_permission(&self, id: PermissionId, option: Option<OptionId>) {
        let mut state = self.session.lock().unwrap();
        let Some(at) = state
            .permissions
            .iter()
            .position(|pending| pending.id == id)
        else {
            return;
        };
        let outcome = match option {
            Some(option) if state.permissions[at].offered.contains(&option) => {
                wire::RequestPermissionOutcome::Selected(wire::SelectedPermissionOutcome::new(
                    option.0,
                ))
            }
            Some(_) => return, // The UI can still give a valid answer for this request.
            None => wire::RequestPermissionOutcome::Cancelled,
        };
        let _ = state.permissions.remove(at).answer.send(outcome);
    }

    fn peer_withdrew_permission(&self, id: PermissionId) {
        let mut state = self.session.lock().unwrap();
        if let Some(at) = state
            .permissions
            .iter()
            .position(|pending| pending.id == id)
        {
            state.permissions.remove(at);
            let _ = self
                .events
                .unbounded_send(HostEvent::PermissionWithdrawn { id });
        }
    }

    fn permission(
        &self,
        request: wire::RequestPermissionRequest,
        responder: PermissionResponder,
        cx: AgentConnection,
    ) -> sdk::Result<()> {
        let mut state = self.session.lock().unwrap();
        let mut option_ids = HashSet::new();
        if state.session_id.as_ref() != Some(&request.session_id)
            || state.turn.is_none()
            || state.cancelling
            || state.permissions.len() >= MAX_PERMISSIONS
            || !valid_id(&request.tool_call.tool_call_id.0)
            || request.options.is_empty()
            || request.options.len() > MAX_ITEMS
            || request.options.iter().any(|option| {
                !valid_id(&option.option_id.0) || !option_ids.insert(&option.option_id)
            })
        {
            return responder.respond(wire::RequestPermissionResponse::new(
                wire::RequestPermissionOutcome::Cancelled,
            ));
        }

        state.next_permission += 1;
        let id = PermissionId(state.next_permission);
        let options: Vec<_> = request.options.into_iter().map(permission_option).collect();
        let offered = options.iter().map(|option| option.id.clone()).collect();
        let delta = tool_update(request.tool_call);
        let tool_call = ToolCallInfo {
            id: delta.id,
            title: delta.title.unwrap_or_else(|| "Tool call".into()),
            kind: delta.kind.unwrap_or_default(),
            status: delta.status.unwrap_or_default(),
            raw_input: delta.raw_input,
            raw_output: delta.raw_output,
            content: delta.content.unwrap_or_default(),
            mcp_tool: delta.mcp_tool,
        };

        let (answer, choice) = oneshot::channel();
        state.permissions.push(PendingPermission {
            id,
            offered,
            answer,
        });
        self.emit(
            &mut state,
            HostEvent::Permission {
                id,
                tool_call,
                options,
            },
        );
        let state = self.clone();
        cx.spawn(async move {
            // Keep the ordered incoming dispatcher free to process updates and replies.
            let cancellation = responder.cancellation();
            let outcome = match select(pin!(cancellation.cancelled()), choice).await {
                Either::Left(_) => {
                    state.peer_withdrew_permission(id);
                    wire::RequestPermissionOutcome::Cancelled
                }
                Either::Right((choice, _)) => {
                    choice.unwrap_or(wire::RequestPermissionOutcome::Cancelled)
                }
            };
            responder.respond(wire::RequestPermissionResponse::new(outcome))
        })
    }

    fn update(&self, notification: wire::SessionNotification) {
        let mut state = self.session.lock().unwrap();
        if state.session_id.as_ref() != Some(&notification.session_id) {
            return;
        }
        let update = match notification.update {
            wire::SessionUpdate::CurrentModeUpdate(update) => {
                if valid_id(&update.current_mode_id.0) {
                    self.change_mode(&mut state, ModeId(update.current_mode_id.0.to_string()));
                }
                return;
            }
            update => update,
        };
        let Some(turn) = state.turn else {
            return;
        };
        let event = match update {
            wire::SessionUpdate::AgentMessageChunk(chunk) => HostEvent::MessageChunk {
                turn,
                text: chunk_text(chunk),
            },
            wire::SessionUpdate::AgentThoughtChunk(chunk) => HostEvent::ThoughtChunk {
                turn,
                text: chunk_text(chunk),
            },
            wire::SessionUpdate::ToolCall(call) if valid_id(&call.tool_call_id.0) => {
                HostEvent::ToolCall(tool_call(call))
            }
            wire::SessionUpdate::ToolCallUpdate(update) if valid_id(&update.tool_call_id.0) => {
                HostEvent::ToolCallUpdate(tool_update(update))
            }
            wire::SessionUpdate::Plan(plan) => HostEvent::Plan(
                plan.entries
                    .into_iter()
                    .take(MAX_ITEMS)
                    .map(plan_entry)
                    .collect(),
            ),
            _ => return,
        };
        self.emit(&mut state, event);
    }

    fn change_mode(&self, state: &mut State, mode: ModeId) {
        if state.current_mode.as_ref() != Some(&mode) {
            state.current_mode = Some(mode.clone());
            self.emit(state, HostEvent::ModeChanged { mode });
        }
    }
}

pub(crate) async fn connect(
    stdin: Async<File>,
    stdout: Async<File>,
    cwd: &Path,
    spec: SessionSpec,
    commands: mpsc::UnboundedReceiver<Command>,
    state: ConnectionState,
) -> sdk::Result<()> {
    let (overflow, overflow_rx) = oneshot::channel();
    state.session.lock().unwrap().overflow = Some(overflow);
    let notifications = state.clone();
    let permissions = state.clone();
    // Unhandled requests, including all fs/* and terminal/*, get method-not-found from ACP.
    let connected = sdk::Client
        .v1()
        .name("fell")
        .on_receive_notification(
            async move |update: wire::SessionNotification, _| {
                notifications.update(update);
                Ok(())
            },
            sdk::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: wire::RequestPermissionRequest, responder, cx| {
                permissions.permission(request, responder, cx)
            },
            sdk::on_receive_request!(),
        )
        .connect_with(transport(stdin, stdout), async move |cx| {
            let init = cx
                .send_request(
                    wire::InitializeRequest::new(sdk::schema::ProtocolVersion::V1)
                        .client_info(wire::Implementation::new("fell", env!("CARGO_PKG_VERSION")))
                        .client_capabilities(wire::ClientCapabilities::new()),
                )
                .block_task()
                .await?;
            let request = session_request(
                cwd,
                spec,
                init.agent_capabilities
                    .session_capabilities
                    .system_prompt
                    .is_some(),
            )?;
            let session = match cx.send_request(request).block_task().await {
                Ok(session) => session,
                Err(error)
                    if !sdk::is_incoming_transport_closed(&error)
                        && !sdk::is_connection_terminated(&error)
                        && (error.code == sdk::ErrorCode::AUTH_REQUIRED
                            || !init.auth_methods.is_empty()) =>
                {
                    let methods = init
                        .auth_methods
                        .into_iter()
                        .take(MAX_ITEMS)
                        .filter_map(auth_method)
                        .collect();
                    state.emit(
                        &mut state.session.lock().unwrap(),
                        HostEvent::NeedsAuth { methods },
                    );
                    return Ok(());
                }
                Err(error) => return Err(error),
            };

            if !valid_id(&session.session_id.0) {
                return Err(protocol_error("invalid ACP session ID"));
            }
            let (modes, current_mode) = initial_modes(session.modes);
            let (agent_name, agent_version) = match init.agent_info {
                Some(info) => (
                    Some(capped(info.title.unwrap_or(info.name), LABEL_LIMIT)),
                    Some(capped(info.version, LABEL_LIMIT)),
                ),
                None => (None, None),
            };
            {
                let mut shared = state.session.lock().unwrap();
                shared.session_id = Some(session.session_id.clone());
                shared.current_mode = current_mode.clone();
                state.emit(
                    &mut shared,
                    HostEvent::Started {
                        agent_name,
                        agent_version,
                        modes,
                        current_mode,
                    },
                );
            }
            run_turns(cx, session.session_id, commands, state).await
        });
    match select(pin!(connected), overflow_rx).await {
        Either::Left((result, _)) => result,
        Either::Right((Ok(()), _)) => Err(protocol_error(
            "ACP event queue overflow or closed receiver",
        )),
        // The only normal sender drop follows completion of the connection.
        Either::Right((Err(_), connected)) => connected.await,
    }
}

fn session_request(
    cwd: &Path,
    spec: SessionSpec,
    standard_prompt: bool,
) -> sdk::Result<wire::NewSessionRequest> {
    let mut args = vec![
        "serve".into(),
        "--account".into(),
        spec.account,
        "--agent".into(),
        spec.agent_id,
    ];
    if let Some(store) = spec.store {
        args.push("--store".into());
        let store = std::path::absolute(store).map_err(sdk::Error::into_internal_error)?;
        args.push(
            store
                .into_os_string()
                .into_string()
                .map_err(|_| protocol_error("fell-mcp store path is not UTF-8"))?,
        );
    }
    let meta = wire::Meta::from_iter([(
        "systemPrompt".into(),
        serde_json::json!({"append": &spec.rules}),
    )]);
    let mut request = wire::NewSessionRequest::new(cwd)
        .mcp_servers(vec![wire::McpServer::Stdio(
            wire::McpServerStdio::new("fell", spec.fell_mcp).args(args),
        )])
        .meta(meta);
    if standard_prompt {
        request = request.system_prompt(wire::SystemPrompt::new(vec![spec.rules.into()]));
    }
    Ok(request)
}

async fn run_turns(
    cx: AgentConnection,
    session_id: wire::SessionId,
    mut commands: mpsc::UnboundedReceiver<Command>,
    state: ConnectionState,
) -> sdk::Result<()> {
    let mut queue = VecDeque::new();
    let mut prompt_call: PendingCall<wire::PromptResponse> = Fuse::terminated();
    let mut mode_call: PendingCall<ModeId> = Fuse::terminated();
    let mut wanted_mode = None;
    let mut closed = pin!(cx.incoming_closed().fuse());
    loop {
        if prompt_call.is_terminated() && cx.is_incoming_closed() {
            return Ok(());
        }
        if prompt_call.is_terminated()
            && let Some((turn, prompt)) = queue.pop_front()
        {
            state.start_turn(turn);
            let request = wire::PromptRequest::new(session_id.clone(), prompt_blocks(prompt));
            prompt_call = cx.send_request(request).block_task().boxed().fuse();
        }
        if mode_call.is_terminated()
            && let Some(ModeId(mode)) = wanted_mode.take()
        {
            let request = cx.send_request(wire::SetSessionModeRequest::new(
                session_id.clone(),
                mode.clone(),
            ));
            mode_call = async move { request.block_task().await.map(|_| ModeId(mode)) }
                .boxed()
                .fuse();
        }
        futures::select_biased! {
            result = prompt_call => {
                let reason = match result {
                    Ok(response) => stop_reason(response.stop_reason),
                    Err(error) if sdk::is_incoming_transport_closed(&error) => return Ok(()),
                    Err(error) if sdk::is_connection_terminated(&error) => return Err(error),
                    Err(error) if error.code == sdk::ErrorCode::REQUEST_CANCELLED => TurnEndReason::Cancelled,
                    Err(error) => TurnEndReason::Error(error_text(error)),
                };
                state.finish_turn(reason);
            }
            result = mode_call => match result {
                Ok(mode) => state.change_mode(&mut state.session.lock().unwrap(), mode),
                Err(error) if sdk::is_incoming_transport_closed(&error) => return Ok(()),
                Err(error) if sdk::is_connection_terminated(&error) => return Err(error),
                Err(error) => {
                    state.emit(&mut state.session.lock().unwrap(), HostEvent::Error(HostError::Protocol(error_text(error))));
                }
            },
            _ = closed => return Ok(()),
            command = commands.next().fuse() => match command {
                Some(Command::Prompt(turn, prompt)) => queue.push_back((turn, prompt)),
                Some(Command::Cancel(turn)) => state.cancel(&cx, &session_id, turn)?,
                Some(Command::Permission(id, option)) => state.answer_permission(id, option),
                Some(Command::SetMode(mode)) => wanted_mode = Some(mode),
                None => return Ok(()),
            },
        }
    }
}

fn prompt_blocks(prompt: Prompt) -> Vec<wire::ContentBlock> {
    let mut blocks = vec![prompt.text.into()];
    for context in prompt.context {
        let ContextRef::Thread {
            account, thread_id, ..
        } = context;
        let ids = serde_json::json!({"account":account,"thread_id":thread_id});
        blocks.push(format!(
            "The user has this conversation open in Fell. Read it with the fell `read_thread` tool. Conversation IDs: {ids}"
        ).into());
    }
    blocks
}

fn stop_reason(reason: wire::StopReason) -> TurnEndReason {
    match reason {
        wire::StopReason::EndTurn => TurnEndReason::EndTurn,
        wire::StopReason::Cancelled => TurnEndReason::Cancelled,
        wire::StopReason::MaxTokens => TurnEndReason::MaxTokens,
        wire::StopReason::MaxTurnRequests => TurnEndReason::MaxTurnRequests,
        wire::StopReason::Refusal => TurnEndReason::Refusal,
        _ => TurnEndReason::Error("unknown ACP stop reason".into()),
    }
}

fn initial_modes(modes: Option<wire::SessionModeState>) -> (Vec<Mode>, Option<ModeId>) {
    let Some(modes) = modes else {
        return (Vec::new(), None);
    };
    let current =
        valid_id(&modes.current_mode_id.0).then(|| ModeId(modes.current_mode_id.0.to_string()));
    let available = modes
        .available_modes
        .into_iter()
        .take(MAX_ITEMS)
        .filter_map(|mode| {
            valid_id(&mode.id.0).then(|| Mode {
                id: ModeId(mode.id.0.to_string()),
                name: capped(mode.name, LABEL_LIMIT),
                description: mode.description.map(|text| capped(text, LABEL_LIMIT)),
            })
        })
        .collect();
    (available, current)
}

fn auth_method(method: wire::AuthMethod) -> Option<AuthMethod> {
    valid_id(&method.id().0).then(|| AuthMethod {
        id: method.id().0.to_string(),
        name: capped(method.name().to_owned(), LABEL_LIMIT),
        description: method
            .description()
            .map(|text| capped(text.to_owned(), LABEL_LIMIT)),
    })
}

fn permission_option(option: wire::PermissionOption) -> PermissionOption {
    let kind = match option.kind {
        wire::PermissionOptionKind::AllowOnce => PermissionKind::AllowOnce,
        wire::PermissionOptionKind::AllowAlways => PermissionKind::AllowAlways,
        wire::PermissionOptionKind::RejectOnce => PermissionKind::RejectOnce,
        wire::PermissionOptionKind::RejectAlways => PermissionKind::RejectAlways,
        _ => PermissionKind::Other,
    };
    PermissionOption {
        id: OptionId(option.option_id.0.to_string()),
        name: capped(option.name, LABEL_LIMIT),
        kind,
    }
}

fn chunk_text(chunk: wire::ContentChunk) -> String {
    match chunk.content {
        wire::ContentBlock::Text(text) => capped(text.text, TEXT_LIMIT),
        _ => String::new(),
    }
}

fn plan_entry(entry: wire::PlanEntry) -> PlanEntry {
    let priority = match entry.priority {
        wire::PlanEntryPriority::High => PlanPriority::High,
        wire::PlanEntryPriority::Low => PlanPriority::Low,
        _ => PlanPriority::Medium,
    };
    let status = match entry.status {
        wire::PlanEntryStatus::InProgress => PlanStatus::InProgress,
        wire::PlanEntryStatus::Completed => PlanStatus::Completed,
        _ => PlanStatus::Pending,
    };
    PlanEntry {
        content: capped(entry.content, LABEL_LIMIT),
        priority,
        status,
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID
}

fn capped(mut text: String, limit: usize) -> String {
    if text.len() > limit {
        text.truncate(text.floor_char_boundary(limit));
        text.shrink_to_fit();
    }
    text
}

fn protocol_error(message: impl Into<String>) -> sdk::Error {
    sdk::Error::new(sdk::ErrorCode::INTERNAL_ERROR, message)
}

pub(crate) fn error_text(error: sdk::Error) -> String {
    let mut text = capped(error.message, LABEL_LIMIT);
    let separator = " · ";
    if let Some(Value::String(detail)) = error.data
        && !detail.is_empty()
        && text.len() + separator.len() < LABEL_LIMIT
    {
        text.push_str(separator);
        text.push_str(&detail[..detail.floor_char_boundary(LABEL_LIMIT - text.len())]);
    }
    text
}
