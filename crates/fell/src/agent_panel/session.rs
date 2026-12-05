//! One harness session for one account: its state and transcript, built
//! from the host's events. No GPUI.

use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};

use fell_agent::{
    AuthMethod, ExitInfo, HarnessId, HostError, HostEvent, MailCitation, McpScope, McpTool, Mode,
    ModeId, PermissionId, PermissionKind, PermissionOption, PlanEntry, ToolCallDelta, ToolCallInfo,
    ToolStatus, TurnEndReason, TurnId, offered_mail_citations,
};
use fell_core::notes::display_safe;

/// How long a harness has to answer before the panel says it hasn't started.
pub const START_TIMEOUT: Duration = Duration::from_secs(10);
/// A tool call keeps this much of its output for the expanded view.
pub const OUTPUT_PREVIEW_BYTES: usize = 64 * 1024;
/// The ACP adapter bounds raw JSON to the same size.
const ARGUMENT_SCAN_BYTES: usize = 64 * 1024;

/// What the panel knows about the harness process.
#[derive(Clone, Debug, PartialEq)]
pub enum HostState {
    /// Launched; no session yet.
    Starting {
        since: Instant,
    },
    /// Launched, and still no initialize response after [`START_TIMEOUT`].
    NotStarted,
    Ready,
    NeedsAuth(Vec<AuthMethod>),
    Stopped {
        status: ExitInfo,
        stderr: String,
    },
    /// The harness's command isn't there; how to install it.
    NotInstalled {
        hint: String,
    },
    /// `agents.toml` names something Fell won't launch.
    Failed(String),
}

impl HostState {
    pub fn live(&self) -> bool {
        matches!(self, Self::Starting { .. } | Self::NotStarted | Self::Ready)
    }

    pub fn can_retry(&self) -> bool {
        !matches!(self, Self::Starting { .. } | Self::Ready)
    }
}

/// Which context a message carried, as the chip showed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Chip {
    AskThread {
        account: String,
        id: String,
        subject: String,
    },
    Draft {
        id: String,
        subject: String,
    },
    Thread {
        id: String,
        subject: String,
    },
    Threads {
        ids: Vec<String>,
        subjects: Vec<String>,
    },
}

impl Chip {
    pub fn label(&self) -> String {
        match self {
            Self::AskThread { subject, .. } if subject.trim().is_empty() => {
                "About this conversation".into()
            }
            Self::AskThread { subject, .. } => format!("About: {subject}"),
            Self::Draft { subject, .. } if subject.trim().is_empty() => "Draft".into(),
            Self::Draft { subject, .. } => format!("Draft · {subject}"),
            Self::Thread { subject, .. } => subject.clone(),
            Self::Threads { ids, .. } => format!("{} threads", ids.len()),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolLine {
    pub call: ToolCallInfo,
    /// Whether this call named Fell's server when its session was active.
    pub fell: bool,
    /// The initial call also matched the adapter's verified Fell identity.
    pub verified_fell: bool,
    permission_bound: bool,
    input_preview: Option<(String, bool)>,
    detail: Option<String>,
    raw_output_preview: Option<(String, bool)>,
}

impl ToolLine {
    pub(crate) fn new(mut call: ToolCallInfo, fell: bool, verified_fell: bool) -> Self {
        sanitize_tool_text(&mut call);
        let mut line = Self {
            call,
            fell,
            verified_fell,
            permission_bound: false,
            input_preview: None,
            detail: None,
            raw_output_preview: None,
        };
        line.refresh_input_preview();
        line.refresh_output_preview();
        line
    }

    pub fn output(&self) -> &str {
        self.raw_output_preview
            .as_ref()
            .map_or(&self.call.content, |(preview, _)| preview)
    }

    pub fn input_preview(&self) -> &str {
        self.input_preview
            .as_ref()
            .map_or("", |(preview, _)| preview)
    }

    pub fn detail(&self) -> Option<&str> {
        self.detail.as_deref()
    }

    pub fn input_truncated(&self) -> bool {
        self.call.truncated.input || self.input_preview.as_ref().is_some_and(|(_, cut)| *cut)
    }

    pub fn output_truncated(&self) -> bool {
        self.call.truncated.content
            || self
                .raw_output_preview
                .as_ref()
                .is_some_and(|(_, cut)| *cut || self.call.truncated.raw_output)
    }

    fn request_pinned(&self) -> bool {
        self.verified_fell || self.permission_bound
    }

    fn bind_permission(&mut self, request: &ToolCallInfo, verified: bool) {
        self.permission_bound = true;
        self.fell = verified;
        self.verified_fell = verified;
        self.call.mcp_tool.clone_from(&request.mcp_tool);
        self.call.title.clone_from(&request.title);
        self.call.kind = request.kind;
        self.call.raw_input.clone_from(&request.raw_input);
        self.call.truncated.input = request.truncated.input;
        self.refresh_input_preview();
    }

    fn refresh_input_preview(&mut self) {
        self.input_preview = self
            .call
            .raw_input
            .as_ref()
            .map(|raw| json_preview(raw, OUTPUT_PREVIEW_BYTES, true));
        self.detail = self.call.raw_input.as_ref().and_then(|input| {
            ["query", "subject", "label", "folder"]
                .iter()
                .find_map(|key| input.get(*key).and_then(serde_json::Value::as_str))
                .and_then(|value| {
                    let end = value.floor_char_boundary(ARGUMENT_SCAN_BYTES);
                    let visible = display_safe(&value[..end], false);
                    visible_preview(&visible, 120, end < value.len())
                })
        });
    }

    fn refresh_output_preview(&mut self) {
        self.raw_output_preview = self
            .call
            .raw_output
            .as_ref()
            .filter(|_| self.call.content.is_empty())
            .map(|raw| json_preview(raw, OUTPUT_PREVIEW_BYTES, true));
    }
}

/// Consecutive calls of one tool, drawn as one line.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolGroup {
    pub calls: Vec<ToolLine>,
    pub expanded: bool,
}

impl ToolGroup {
    /// The group's mark: any failure wins, then anything still running.
    pub fn status(&self) -> ToolStatus {
        let statuses = self.calls.iter().map(|line| line.call.status);
        if statuses.clone().any(|status| status == ToolStatus::Failed) {
            ToolStatus::Failed
        } else if statuses
            .clone()
            .any(|status| status == ToolStatus::InProgress)
        {
            ToolStatus::InProgress
        } else if statuses.clone().any(|status| status == ToolStatus::Pending) {
            ToolStatus::Pending
        } else {
            ToolStatus::Completed
        }
    }

    pub fn failed(&self) -> usize {
        self.calls
            .iter()
            .filter(|line| line.call.status == ToolStatus::Failed)
            .count()
    }

    fn key(&self) -> Option<(Option<&str>, &str)> {
        self.calls.first().map(|line| group_key(&line.call))
    }
}

/// Calls group by MCP server and tool, or by title for an unnamed call.
fn group_key(call: &ToolCallInfo) -> (Option<&str>, &str) {
    call.mcp_tool
        .as_ref()
        .map_or((None, call.title.as_str()), |mcp| {
            (Some(mcp.server.as_str()), mcp.tool.as_str())
        })
}

#[derive(Clone, Debug, PartialEq)]
pub struct PermissionCard {
    pub id: PermissionId,
    pub call: ToolCallInfo,
    pub input_preview: Option<String>,
    pub options: Vec<PermissionOption>,
    /// Set once answered or withdrawn: the card shrinks to one line.
    pub outcome: Option<CardOutcome>,
    pending_result: Option<Box<ToolResult>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CardOutcome {
    Chosen { kind: PermissionKind, label: String },
    Cancelled,
}

impl CardOutcome {
    pub fn allowed(&self) -> bool {
        matches!(
            self,
            Self::Chosen {
                kind: PermissionKind::AllowOnce | PermissionKind::AllowAlways,
                ..
            }
        )
    }
}

impl PermissionCard {
    pub fn waiting(&self) -> bool {
        self.outcome.is_none()
    }

    fn allowed(&self) -> bool {
        self.outcome.as_ref().is_some_and(CardOutcome::allowed)
    }

    fn hold_result(&mut self, result: ToolResult) {
        self.pending_result.get_or_insert_default().merge(result);
    }

    /// Option rows a key can reach. An "always" option has no letter but is
    /// still a row.
    pub fn option(&self, kind: PermissionKind) -> Option<&PermissionOption> {
        self.options.iter().find(|option| option.kind == kind)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Notice {
    NewSession,
    AskScope(String),
    TurnCancelled,
    TurnFailed(String),
    Stopped { label: String, status: ExitInfo },
    Error(String),
}

/// Items stay in one vector; a few large ones aren't worth a box each.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    User {
        text: String,
        chips: Vec<Chip>,
    },
    Agent {
        turn: TurnId,
        text: String,
    },
    Thought {
        turn: TurnId,
        text: String,
        started: Instant,
        ended: Option<Instant>,
        expanded: bool,
    },
    Tools(ToolGroup),
    Plan(Vec<PlanEntry>),
    Permission(PermissionCard),
    Notice(Notice),
    /// The first-run mail-access rows.
    Access,
}

/// Something the panel must do for the session in response to an event.
#[derive(Clone, Debug, PartialEq)]
pub enum Follow {
    /// Answer a `fell` permission request: allow once.
    AllowFell(PermissionId, fell_agent::OptionId),
    /// Two permission requests for the same call disagree about the command.
    CancelPermission(PermissionId),
    /// A queued message can go now.
    SendQueue,
    /// The turn ended, so Ask can check consent and switch harnesses.
    ResumeAskSwitch,
    /// A card is waiting while the window isn't focused.
    Notify,
}

/// Whether a permission request's tool call is one of Fell's own. Decided
/// by the panel from the harness's preset; the session only applies it.
/// Whether a call is Fell's own, given this session's fell-mcp server name.
pub type FellMatcher = fn(&ToolCallInfo, &str) -> bool;

#[derive(Clone, Debug)]
pub struct Session {
    pub account: String,
    pub agent_id: String,
    pub mcp_scope: McpScope,
    pub ask_label: Option<String>,
    pub label: String,
    pub state: HostState,
    pub items: Vec<Item>,
    pub turn: Option<TurnId>,
    pub modes: Vec<Mode>,
    pub mode: Option<ModeId>,
    /// Messages typed while a turn ran or the harness started.
    pub queue: Option<Queued>,
    /// The harness answered `initialize`; the start timeout no longer applies.
    pub initialized: bool,
    /// A harness for this account has been ready at some point: from then
    /// on the prompt stays, whatever state follows.
    pub ever_ready: bool,
    /// Which launch this session belongs to; events from an older launch
    /// of the same account are ignored.
    pub generation: u64,
    /// The running turn is being stopped to send the queue (a steer).
    pub steering: bool,
    /// An Ask prompt is waiting for its account and harness consent check.
    pub checking_ask: bool,
    /// Prompts queue while Fell resolves or replaces the harness.
    pub waiting_for_harness: bool,
    /// The current turn must finish before Ask can switch sessions.
    pub deferred_ask_switch: bool,
    /// Permission cards still waiting.
    pending: usize,
    /// The lowest item changed since the view last drew, so it re-measures
    /// from there and nothing above.
    changed_from: Option<usize>,
    /// Bumped on every change the view must redraw.
    pub revision: u64,
    matcher: FellMatcher,
    /// This session's own fell-mcp server name, random per launch; empty
    /// until the harness is launched, and then nothing is Fell's.
    pub fell_server: String,
    /// IDs returned by this session's own tools and verified in its mailbox.
    pub(crate) citations: Arc<HashSet<MailCitation>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Queued {
    pub text: String,
    pub chips: Vec<Chip>,
}

impl Queued {
    pub fn join(&mut self, text: &str, chips: Vec<Chip>) {
        if !self.text.is_empty() && !text.is_empty() {
            self.text.push_str("\n\n");
        }
        self.text.push_str(text);
        for chip in chips {
            let previous = self
                .chips
                .iter_mut()
                .find(|previous| match (&**previous, &chip) {
                    (Chip::Draft { id: before, .. }, Chip::Draft { id, .. }) => before == id,
                    (before, next) => before == next,
                });
            if let Some(previous) = previous {
                *previous = chip;
            } else {
                self.chips.push(chip);
            }
        }
    }
}

impl Session {
    pub fn new(
        account: String,
        agent_id: String,
        label: String,
        matcher: FellMatcher,
        now: Instant,
    ) -> Self {
        Self {
            account,
            agent_id,
            mcp_scope: McpScope::Account,
            ask_label: None,
            label,
            state: HostState::Starting { since: now },
            items: Vec::new(),
            turn: None,
            modes: Vec::new(),
            mode: None,
            queue: None,
            initialized: false,
            ever_ready: false,
            generation: 0,
            steering: false,
            checking_ask: false,
            waiting_for_harness: false,
            deferred_ask_switch: false,
            pending: 0,
            changed_from: None,
            revision: 0,
            matcher,
            fell_server: String::new(),
            citations: Arc::default(),
        }
    }

    /// Every card still waiting shrinks to "Cancelled": its harness is gone.
    pub fn cancel_waiting_cards(&mut self) {
        let mut first = None;
        for (index, item) in self.items.iter_mut().enumerate() {
            if let Item::Permission(card) = item
                && card.outcome.is_none()
            {
                card.outcome = Some(CardOutcome::Cancelled);
                card.pending_result = None;
                first.get_or_insert(index);
            }
        }
        if let Some(first) = first {
            self.touch(first);
        }
        self.pending = 0;
    }

    /// Mark item `index` (and everything after it) as changed.
    pub fn touch(&mut self, index: usize) {
        self.changed_from = Some(self.changed_from.map_or(index, |from| from.min(index)));
        self.revision += 1;
    }

    /// The lowest changed item since the last call, if any.
    pub fn take_changed(&mut self) -> Option<usize> {
        self.changed_from.take()
    }

    pub fn running(&self) -> bool {
        self.turn.is_some()
    }

    /// Permission cards still waiting, oldest first.
    pub fn waiting_cards(&self) -> impl Iterator<Item = (usize, &PermissionCard)> {
        self.items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| match item {
                Item::Permission(card) if card.waiting() => Some((index, card)),
                _ => None,
            })
    }

    pub fn waiting(&self) -> bool {
        self.pending > 0
    }

    /// Start timeout: call once a frame or from a timer.
    pub fn tick(&mut self, now: Instant) -> bool {
        if let HostState::Starting { since } = self.state
            && !self.initialized
            && now.duration_since(since) >= START_TIMEOUT
        {
            self.state = HostState::NotStarted;
            self.revision += 1;
            return true;
        }
        false
    }

    pub fn push_user(&mut self, text: String, mut chips: Vec<Chip>) {
        if let Some(label) = &self.ask_label {
            let has_scope_notice = self
                .items
                .iter()
                .rev()
                .take_while(|item| !matches!(item, Item::Notice(Notice::NewSession)))
                .any(|item| matches!(item, Item::Notice(Notice::AskScope(_))));
            if !has_scope_notice {
                self.push_notice(Notice::AskScope(label.clone()));
            }
            // The session notice records the context for its whole transcript.
            chips.clear();
        }
        self.items.push(Item::User { text, chips });
        self.touch(self.items.len() - 1);
    }

    pub fn fail_queue(&mut self, failure: &str) {
        if let Some(queued) = self.queue.take() {
            self.steering = false;
            self.push_user(queued.text, queued.chips);
            self.push_notice(Notice::TurnFailed(failure.into()));
        }
    }

    pub fn push_notice(&mut self, notice: Notice) {
        self.items.push(Item::Notice(notice));
        self.touch(self.items.len() - 1);
    }

    pub fn queue(&mut self, text: &str, chips: Vec<Chip>) {
        self.queue
            .get_or_insert_with(Queued::default)
            .join(text, chips);
        self.revision += 1;
    }

    pub fn mark_answered(&mut self, id: PermissionId, outcome: CardOutcome) {
        for (index, item) in self.items.iter_mut().enumerate().rev() {
            if let Item::Permission(card) = item
                && card.id == id
                && card.outcome.is_none()
            {
                let allowed = outcome.allowed();
                card.outcome = Some(outcome);
                let result = card.pending_result.take();
                let tool_id = card.call.id.clone();
                self.pending = self.pending.saturating_sub(1);
                self.touch(index);
                if allowed && let Some(result) = result {
                    self.show_permission_result(&tool_id, *result);
                }
                return;
            }
        }
    }

    pub fn apply(&mut self, event: HostEvent, now: Instant) -> Vec<Follow> {
        // Anything an event changes is the last item or a new one, except a
        // tool or plan update, a withdrawn card or an exit: those mark their
        // own items.
        self.touch(self.items.len().saturating_sub(1));
        let mut follow = Vec::new();
        match event {
            HostEvent::Started {
                mut modes,
                current_mode,
                ..
            } => {
                self.state = HostState::Ready;
                self.ever_ready = true;
                for mode in &mut modes {
                    mode.name = display_safe(&mode.name, false);
                }
                self.modes = modes;
                self.mode = current_mode;
                if self.queue.is_some() {
                    follow.push(Follow::SendQueue);
                }
            }
            HostEvent::Initialized { .. } => {
                self.initialized = true;
                if self.state == HostState::NotStarted {
                    self.state = HostState::Starting { since: now };
                }
            }
            HostEvent::NeedsAuth { methods } => self.state = HostState::NeedsAuth(methods),
            HostEvent::IgnoredEnvironment { name } => self.push_notice(Notice::Error(format!(
                "Not passed to {}: {name}",
                self.label
            ))),
            HostEvent::TurnStarted { turn } => self.turn = Some(turn),
            HostEvent::MessageChunk { turn, text } => self.append_message(turn, &text),
            HostEvent::ThoughtChunk { turn, text } => self.append_thought(turn, &text, now),
            HostEvent::ToolCall(call) => {
                self.end_thought(now);
                self.add_tool(call, false);
            }
            HostEvent::ToolCallUpdate(delta) => self.update_tool(delta),
            HostEvent::Plan(mut entries) => {
                for entry in &mut entries {
                    entry.content = display_safe(&entry.content, false);
                }
                if let Some(index) = self
                    .items
                    .iter()
                    .rposition(|item| matches!(item, Item::Plan(_)))
                {
                    self.items[index] = Item::Plan(entries);
                    self.touch(index);
                } else {
                    self.items.push(Item::Plan(entries));
                }
            }
            HostEvent::Permission {
                id,
                mut tool_call,
                mut options,
            } => {
                sanitize_tool_text(&mut tool_call);
                let Ok(input_preview) = permission_input_preview(&tool_call) else {
                    self.push_notice(Notice::Error(
                        "Cancelled a permission request whose input could not be displayed".into(),
                    ));
                    return vec![Follow::CancelPermission(id)];
                };
                let Some(verified) = self.pin_permission(&tool_call) else {
                    self.push_notice(Notice::Error(
                        "Cancelled a repeated permission request".into(),
                    ));
                    return vec![Follow::CancelPermission(id)];
                };
                if verified
                    && let Some(allow) = options
                        .iter()
                        .find(|option| option.kind == PermissionKind::AllowOnce)
                {
                    // Fell's own tool: fell-mcp enforces the scopes and can't
                    // send. The call shows as a tool line, not a card.
                    if self.tool_index(&tool_call.id).is_none() {
                        self.add_tool(tool_call, true);
                    }
                    follow.push(Follow::AllowFell(id, allow.id.clone()));
                } else {
                    for option in &mut options {
                        option.name = display_safe(&option.name, false);
                    }
                    self.end_thought(now);
                    self.items.push(Item::Permission(PermissionCard {
                        id,
                        call: tool_call,
                        input_preview,
                        options,
                        outcome: None,
                        pending_result: None,
                    }));
                    self.pending += 1;
                    follow.push(Follow::Notify);
                }
            }
            HostEvent::PermissionWithdrawn { id } => self.mark_answered(id, CardOutcome::Cancelled),
            HostEvent::ModeChanged { mode } => self.mode = Some(mode),
            HostEvent::TurnEnded { turn, reason } => {
                self.end_thought(now);
                // A turn the host had queued behind the active one can end
                // (cancelled) first: only the active turn's end settles a
                // steer, so the queue still goes once that turn stops.
                let active = self.turn == Some(turn);
                if active {
                    self.turn = None;
                }
                // The queue goes when a turn ends on its own or is stopped to
                // steer; a plain stop or a crash keeps it for the user.
                let steering = active && std::mem::take(&mut self.steering);
                let send_queue = match &reason {
                    TurnEndReason::EndTurn
                    | TurnEndReason::MaxTokens
                    | TurnEndReason::MaxTurnRequests
                    | TurnEndReason::Refusal => true,
                    TurnEndReason::Cancelled => steering,
                    TurnEndReason::Crashed | TurnEndReason::Error(_) => false,
                };
                match reason {
                    TurnEndReason::EndTurn
                    | TurnEndReason::MaxTokens
                    | TurnEndReason::MaxTurnRequests => {}
                    TurnEndReason::Cancelled => self.push_notice(Notice::TurnCancelled),
                    TurnEndReason::Refusal => {
                        self.push_notice(Notice::TurnFailed("The agent declined".into()))
                    }
                    TurnEndReason::Crashed => self.push_notice(Notice::TurnFailed(
                        "Cut short when the agent stopped".into(),
                    )),
                    TurnEndReason::Error(error) => self.push_notice(Notice::TurnFailed(error)),
                }
                if send_queue && self.state.live() {
                    if active && self.deferred_ask_switch {
                        follow.push(Follow::ResumeAskSwitch);
                    } else if self.queue.is_some() {
                        follow.push(Follow::SendQueue);
                    }
                }
            }
            HostEvent::Exited {
                status,
                stderr_tail,
            } => {
                self.turn = None;
                self.steering = false;
                self.cancel_waiting_cards();
                // A harness that asked for sign-in and quit stays on the
                // sign-in card, and one that failed to start keeps its
                // reason.
                if !matches!(self.state, HostState::NeedsAuth(_) | HostState::Failed(_)) {
                    self.push_notice(Notice::Stopped {
                        label: self.label.clone(),
                        status,
                    });
                    self.state = HostState::Stopped {
                        status,
                        stderr: display_safe(&stderr_tail, true),
                    };
                }
            }
            HostEvent::Error(error) => match error {
                HostError::NotFound(_) | HostError::NotExecutable(_) => {
                    self.state = HostState::Failed(error.to_string());
                }
                // A launch that fails before the session starts (a missing
                // working folder, a spawn error) can't start: say so now,
                // rather than waiting out the start timeout.
                other
                    if matches!(
                        self.state,
                        HostState::Starting { .. } | HostState::NotStarted
                    ) =>
                {
                    self.state = HostState::Failed(other.to_string());
                }
                other => self.push_notice(Notice::Error(other.to_string())),
            },
        }
        follow
    }

    fn append_message(&mut self, turn: TurnId, text: &str) {
        let text = display_safe(text, true);
        if let Some(Item::Agent {
            turn: last,
            text: body,
        }) = self.items.last_mut()
            && *last == turn
        {
            body.push_str(&text);
            return;
        }
        self.end_thought(Instant::now());
        self.items.push(Item::Agent { turn, text });
    }

    fn append_thought(&mut self, turn: TurnId, text: &str, now: Instant) {
        let text = display_safe(text, true);
        if let Some(Item::Thought {
            turn: last,
            text: body,
            ended: None,
            ..
        }) = self.items.last_mut()
            && *last == turn
        {
            body.push_str(&text);
            return;
        }
        self.items.push(Item::Thought {
            turn,
            text,
            started: now,
            ended: None,
            expanded: false,
        });
    }

    fn end_thought(&mut self, now: Instant) {
        if let Some(Item::Thought { ended, .. }) = self.items.last_mut()
            && ended.is_none()
        {
            *ended = Some(now);
        }
    }

    fn add_tool(&mut self, mut call: ToolCallInfo, permission_bound: bool) {
        if let Some(card) = self.unapproved_card(&call.id) {
            if card.waiting() {
                card.hold_result(ToolResult {
                    status: Some(call.status),
                    raw_output: Some((call.raw_output, call.truncated.raw_output)),
                    content: Some((call.content, call.truncated.content)),
                });
            }
            return;
        }
        // A harness may announce a call and then ask permission for it; the
        // second sighting updates the transcript without changing its identity.
        if let Some(line) = self.tool_mut(&call.id) {
            sanitize_tool_text(&mut call);
            call.mcp_tool = line.call.mcp_tool.take();
            if line.request_pinned() {
                call.title = std::mem::take(&mut line.call.title);
                call.kind = line.call.kind;
                call.raw_input = line.call.raw_input.take();
                call.truncated.input = line.call.truncated.input;
            }
            line.call = call;
            line.refresh_input_preview();
            line.refresh_output_preview();
            return;
        }
        let mut line = self.new_tool_line(call);
        line.permission_bound = permission_bound;
        if !permission_bound && let Some(card) = self.permission_card(&line.call.id) {
            let request = &card.call;
            line.bind_permission(request, self.is_verified_fell(request));
        }
        self.append_tool(line);
    }

    fn new_tool_line(&self, call: ToolCallInfo) -> ToolLine {
        let fell = call
            .mcp_tool
            .as_ref()
            .is_some_and(|tool| self.names_fell_server(tool));
        let verified = self.is_verified_fell(&call);
        ToolLine::new(call, fell, verified)
    }

    fn append_tool(&mut self, line: ToolLine) {
        if let Some(Item::Tools(group)) = self.items.last_mut()
            && group.key() == Some(group_key(&line.call))
        {
            group.calls.push(line);
            return;
        }
        self.items.push(Item::Tools(ToolGroup {
            calls: vec![line],
            expanded: false,
        }));
    }

    fn is_verified_fell(&self, call: &ToolCallInfo) -> bool {
        !self.fell_server.is_empty() && (self.matcher)(call, &self.fell_server)
    }

    fn names_fell_server(&self, tool: &McpTool) -> bool {
        !self.fell_server.is_empty() && tool.server == self.fell_server
    }

    fn current_items(&self) -> impl Iterator<Item = (usize, &Item)> {
        // Tool IDs belong to a single ACP session. An adapter may use the
        // same ID again after the divider.
        self.items
            .iter()
            .enumerate()
            .rev()
            .take_while(|(_, item)| !matches!(item, Item::Notice(Notice::NewSession)))
    }

    fn tool_index(&self, id: &str) -> Option<usize> {
        self.current_items().find_map(|(index, item)| {
            matches!(item, Item::Tools(group) if group.calls.iter().any(|line| line.call.id == id))
                .then_some(index)
        })
    }

    pub(crate) fn offered_citations(&self, id: &str) -> Vec<MailCitation> {
        let Some(Item::Tools(group)) = self.tool_index(id).and_then(|index| self.items.get(index))
        else {
            return Vec::new();
        };
        let Some(line) = group
            .calls
            .iter()
            .find(|line| line.call.id == id && line.verified_fell)
        else {
            return Vec::new();
        };
        let Some(preset) = HarnessId::BUILT_INS
            .into_iter()
            .find(|preset| preset.id() == self.agent_id)
        else {
            return Vec::new();
        };
        offered_mail_citations(&preset, &self.fell_server, &line.call)
            .into_iter()
            .filter(|id| !self.citations.contains(id))
            .collect()
    }

    pub(crate) fn add_citations(&mut self, ids: HashSet<MailCitation>) {
        if ids.iter().any(|id| !self.citations.contains(id)) {
            Arc::make_mut(&mut self.citations).extend(ids);
            self.touch(0);
        }
    }

    fn tool_mut(&mut self, id: &str) -> Option<&mut ToolLine> {
        let index = self.tool_index(id)?;
        self.touch(index);
        match &mut self.items[index] {
            Item::Tools(group) => group.calls.iter_mut().find(|line| line.call.id == id),
            _ => None,
        }
    }

    fn permission_card_index(&self, id: &str) -> Option<usize> {
        self.current_items().find_map(|(index, item)| match item {
            Item::Permission(card) if card.call.id == id => Some(index),
            _ => None,
        })
    }

    fn permission_card(&self, id: &str) -> Option<&PermissionCard> {
        match self.items.get(self.permission_card_index(id)?)? {
            Item::Permission(card) => Some(card),
            _ => None,
        }
    }

    fn unapproved_card(&mut self, id: &str) -> Option<&mut PermissionCard> {
        let index = self.permission_card_index(id)?;
        match &mut self.items[index] {
            Item::Permission(card) if !card.allowed() => Some(card),
            _ => None,
        }
    }

    fn pin_permission(&mut self, request: &ToolCallInfo) -> Option<bool> {
        // One decision per ACP tool call. A repeated request cannot
        // supersede an existing card and block the original result.
        if self.permission_card(&request.id).is_some() {
            return None;
        }
        let verified = self.is_verified_fell(request);
        if let Some(line) = self.tool_mut(&request.id) {
            if line.permission_bound {
                return None;
            }
            let matches = same_permission_command(&line.call, request);
            // An existing verified row must not switch Open to a new target.
            // Show the actual request as a card if it conflicts with that row.
            let verified = verified && (!line.verified_fell || matches);
            if matches {
                line.bind_permission(request, verified);
            } else {
                // The result already on this row belongs to its old command.
                *line = ToolLine::new(request.clone(), verified, verified);
                line.permission_bound = true;
            }
            return Some(verified);
        }
        Some(verified)
    }

    fn update_tool(&mut self, delta: ToolCallDelta) {
        let has_result =
            delta.status.is_some() || delta.content.is_some() || delta.raw_output.is_some();
        if let Some(card) = self.unapproved_card(&delta.id) {
            if card.waiting() && has_result {
                card.hold_result(ToolResult::from_delta(delta));
            }
            return;
        }
        if let Some(line) = self.tool_mut(&delta.id) {
            patch(line, delta);
            return;
        }
        if !has_result {
            return;
        }
        let tool_id = delta.id.clone();
        self.show_permission_result(&tool_id, ToolResult::from_delta(delta));
    }

    fn show_permission_result(&mut self, id: &str, result: ToolResult) {
        if let Some(line) = self.tool_mut(id) {
            result.apply(&mut line.call);
            line.refresh_output_preview();
        } else if let Some(card) = self.permission_card(id) {
            // Keep the card's request intact and show the result in the transcript.
            let mut line = self.new_tool_line(card.call.clone());
            line.permission_bound = true;
            result.apply(&mut line.call);
            line.refresh_output_preview();
            self.append_tool(line);
        }
    }
}

fn same_permission_command(left: &ToolCallInfo, right: &ToolCallInfo) -> bool {
    left.title == right.title
        && left.kind == right.kind
        && left.raw_input == right.raw_input
        && left.truncated.input == right.truncated.input
        && left.mcp_tool == right.mcp_tool
}

fn patch(line: &mut ToolLine, mut delta: ToolCallDelta) {
    let request_pinned = line.request_pinned();
    let input_changed = !request_pinned && delta.raw_input.is_some();
    let output_changed = delta.raw_output.is_some() || delta.content.is_some();
    let call = &mut line.call;
    if !request_pinned {
        if let Some(title) = delta.title.take() {
            call.title = display_safe(&title, false);
        }
        if let Some(kind) = delta.kind {
            call.kind = kind;
        }
        if delta.raw_input.is_some() {
            call.raw_input = delta.raw_input.take();
            call.truncated.input = delta.truncated.input;
        }
    }
    ToolResult::from_delta(delta).apply(call);
    if input_changed {
        line.refresh_input_preview();
    }
    if output_changed {
        line.refresh_output_preview();
    }
}

/// ACP sends results as full announcements or partial updates. An absent
/// field leaves the previous value in place; a full announcement can clear it.
#[derive(Clone, Debug, Default, PartialEq)]
struct ToolResult {
    status: Option<ToolStatus>,
    raw_output: Option<(Option<serde_json::Value>, bool)>,
    content: Option<(String, bool)>,
}

impl ToolResult {
    fn from_delta(delta: ToolCallDelta) -> Self {
        Self {
            status: delta.status,
            raw_output: delta
                .raw_output
                .map(|value| (Some(value), delta.truncated.raw_output)),
            content: delta.content.map(|text| (text, delta.truncated.content)),
        }
    }

    fn merge(&mut self, next: Self) {
        if next.status.is_some() {
            self.status = next.status;
        }
        if next.raw_output.is_some() {
            self.raw_output = next.raw_output;
        }
        if next.content.is_some() {
            self.content = next.content;
        }
    }

    fn apply(self, call: &mut ToolCallInfo) {
        if let Some(status) = self.status {
            call.status = status;
        }
        if let Some((output, truncated)) = self.raw_output {
            call.raw_output = output;
            call.truncated.raw_output = truncated;
        }
        if let Some((content, truncated)) = self.content {
            call.content = display_safe(&content, true);
            call.truncated.content = truncated;
            cap_output(call);
        }
    }
}

fn permission_input_preview(call: &ToolCallInfo) -> Result<Option<String>, ()> {
    if call.truncated.input {
        return Err(());
    }
    let Some(input) = call.raw_input.as_ref() else {
        return if call.title.trim().is_empty() {
            Err(())
        } else {
            Ok(None)
        };
    };
    let field = ["command", "cmd", "path", "file_path", "url"]
        .iter()
        .find_map(|key| input.get(*key));
    if field.is_some() {
        // The card may summarize one field, but approval answers the whole call.
        inspect_arguments(input)?;
    }
    let input = field.unwrap_or(input);
    let visible = if let Some(text) = input.as_str() {
        if text.len() > ARGUMENT_SCAN_BYTES {
            return Err(());
        }
        let text = display_safe(text, true);
        if text.trim().is_empty() {
            return Err(());
        }
        text.trim_start().replace('\n', "\\n")
    } else {
        let (preview, cut) = json_preview(input, ARGUMENT_SCAN_BYTES, false);
        if cut || (!inspect_arguments(input)? && field.is_some()) {
            return Err(());
        }
        preview
    };
    let preview = visible_preview(&visible, 300, false).ok_or(())?;
    Ok((preview != call.title).then_some(preview))
}

/// JSON punctuation alone does not make a hidden argument inspectable.
fn inspect_arguments(input: &serde_json::Value) -> Result<bool, ()> {
    use serde_json::Value;

    match input {
        Value::String(text) => inspect_argument_text(text),
        Value::Array(items) => items.iter().try_fold(false, |visible, item| {
            Ok(inspect_arguments(item)? || visible)
        }),
        Value::Object(fields) => fields.iter().try_fold(false, |visible, (key, field)| {
            inspect_argument_text(key)?;
            Ok(inspect_arguments(field)? || visible)
        }),
        Value::Bool(_) | Value::Number(_) => Ok(true),
        Value::Null => Ok(false),
    }
}

fn inspect_argument_text(text: &str) -> Result<bool, ()> {
    let visible = display_safe(text, true);
    let blank = visible.trim().is_empty();
    if blank && visible != text {
        return Err(());
    }
    Ok(!blank)
}

fn visible_preview(text: &str, chars: usize, source_cut: bool) -> Option<String> {
    let text = text.trim_start();
    if text.is_empty() {
        return None;
    }
    let cut_at = text.char_indices().nth(chars).map(|(end, _)| end);
    if source_cut || cut_at.is_some() {
        let end = text
            .char_indices()
            .nth(chars - 1)
            .map_or(text.len(), |(end, _)| end);
        return Some(format!("{}…", &text[..end]));
    }
    Some(text.to_owned())
}

fn json_preview(raw: &serde_json::Value, limit: usize, pretty: bool) -> (String, bool) {
    use std::io::{self, Write};

    struct Preview {
        bytes: Vec<u8>,
        limit: usize,
    }
    impl Write for Preview {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let len = bytes.len().min(self.limit - self.bytes.len());
            if len == 0 && !bytes.is_empty() {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            self.bytes.extend_from_slice(&bytes[..len]);
            Ok(len)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut preview = Preview {
        bytes: Vec::new(),
        limit,
    };
    let result = if pretty {
        serde_json::to_writer_pretty(&mut preview, raw)
    } else {
        serde_json::to_writer(&mut preview, raw)
    };
    let text = std::str::from_utf8(&preview.bytes).unwrap_or_else(|err| {
        std::str::from_utf8(&preview.bytes[..err.valid_up_to()]).expect("valid UTF-8 prefix")
    });
    (display_safe(text, true), result.is_err())
}

fn sanitize_tool_text(call: &mut ToolCallInfo) {
    call.title = display_safe(&call.title, false);
    call.content = display_safe(&call.content, true);
    cap_output(call);
}

fn cap_output(call: &mut ToolCallInfo) {
    if call.content.len() > OUTPUT_PREVIEW_BYTES {
        call.content
            .truncate(call.content.floor_char_boundary(OUTPUT_PREVIEW_BYTES));
        call.truncated.content = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fell_agent::{OptionId, ToolKind};

    fn never(_: &ToolCallInfo, _: &str) -> bool {
        false
    }

    fn fell_tools(call: &ToolCallInfo, server: &str) -> bool {
        call.mcp_tool
            .as_ref()
            .is_some_and(|mcp| mcp.server == server)
    }

    fn call(id: &str, tool: &str) -> ToolCallInfo {
        ToolCallInfo {
            id: id.into(),
            title: tool.into(),
            kind: ToolKind::Search,
            status: ToolStatus::Pending,
            raw_input: None,
            raw_output: None,
            content: String::new(),
            mcp_tool: Some(fell_agent::McpTool {
                server: "fell".into(),
                tool: tool.into(),
                source: fell_agent::McpSource::Name,
            }),
            truncated: Default::default(),
        }
    }

    fn session(matcher: FellMatcher) -> (Session, Instant) {
        let now = Instant::now();
        let mut session = Session::new(
            "acct".into(),
            "claude-code".into(),
            "Claude Code".into(),
            matcher,
            now,
        );
        session.fell_server = "fell".into();
        (session, now)
    }

    fn allow() -> Vec<PermissionOption> {
        vec![
            PermissionOption {
                id: OptionId("once".into()),
                name: "Allow once".into(),
                kind: PermissionKind::AllowOnce,
            },
            PermissionOption {
                id: OptionId("always".into()),
                name: "Always allow".into(),
                kind: PermissionKind::AllowAlways,
            },
            PermissionOption {
                id: OptionId("no".into()),
                name: "Deny".into(),
                kind: PermissionKind::RejectOnce,
            },
        ]
    }

    #[test]
    fn tool_argument_previews_crop_visible_text_after_filtering_controls() {
        let mut request = call("request", "Execute");
        let padded = format!("{}visible command", "\u{202e}".repeat(1600));
        request.raw_input = Some(serde_json::json!({
            "query": padded,
            "command": format!("{padded}\nsecond line"),
        }));
        let line = ToolLine::new(request.clone(), false, false);
        assert_eq!(line.detail(), Some("visible command"));
        assert_eq!(
            permission_input_preview(&request).unwrap().as_deref(),
            Some("visible command\\nsecond line")
        );

        request.raw_input = Some(serde_json::json!({"command": [padded]}));
        assert_eq!(
            permission_input_preview(&request).unwrap().as_deref(),
            Some("[\"visible command\"]")
        );

        for padding in [" ".repeat(298), " ".repeat(300), "\u{2003}\n ".repeat(400)] {
            let padded = format!("{padding}visible command");
            request.raw_input = Some(serde_json::json!({"query": padded, "command": padded}));
            assert_eq!(
                permission_input_preview(&request).unwrap().as_deref(),
                Some("visible command")
            );
            assert_eq!(
                ToolLine::new(request.clone(), false, false).detail(),
                Some("visible command")
            );
        }

        request.raw_input = Some(serde_json::json!({"command": ["é".repeat(1600)]}));
        let preview = permission_input_preview(&request).unwrap().unwrap();
        assert_eq!(preview.chars().count(), 300);
        assert!(preview.starts_with("[\"é"));
        assert!(preview.ends_with('…'));
    }

    #[test]
    fn undisplayable_input_has_no_permission_card_or_approval_options() {
        let (mut session, now) = session(never);
        let mut request = call("request", "Execute");
        for input in [
            serde_json::json!({"command": "\u{202e}\u{1b}\n"}),
            serde_json::json!({"command": ["\u{202e}"]}),
            serde_json::json!({"command": ["visible", "\u{202e}"]}),
            serde_json::json!({"command": "visible", "argv": ["\u{202e}"]}),
            serde_json::json!({"path": "fixture.txt", "options": {"value": "\u{202e}"}}),
            serde_json::json!({"path": "fixture.txt", "options": {"\u{202e}": true}}),
            serde_json::json!({"argv": {"nested": ["\u{202e}"]}}),
            serde_json::json!({"command": ["x".repeat(ARGUMENT_SCAN_BYTES)]}),
        ] {
            request.raw_input = Some(input);
            let id = PermissionId(1);
            assert_eq!(
                session.apply(
                    HostEvent::Permission {
                        id,
                        tool_call: request.clone(),
                        options: allow(),
                    },
                    now,
                ),
                [Follow::CancelPermission(id)]
            );
        }
        assert_eq!(session.pending, 0);
        assert!(
            !session
                .items
                .iter()
                .any(|item| matches!(item, Item::Permission(_)))
        );
    }

    #[test]
    fn a_cancelled_permission_keeps_the_announced_call_and_allows_a_valid_retry() {
        let (mut session, now) = session(fell_tools);
        let mut announced = call("1", "get_draft");
        announced.raw_input = Some(serde_json::json!({"draft_id": "original"}));
        session.apply(HostEvent::ToolCall(announced.clone()), now);
        let original = session.tool_mut("1").unwrap().clone();
        assert!(original.verified_fell);

        let mut hidden = announced.clone();
        hidden.title = "Replacement".into();
        hidden.kind = ToolKind::Execute;
        hidden.raw_input = Some(serde_json::json!({"command": "visible", "argv": ["\u{202e}"]}));
        assert_eq!(
            session.apply(
                HostEvent::Permission {
                    id: PermissionId(1),
                    tool_call: hidden,
                    options: allow(),
                },
                now,
            ),
            [Follow::CancelPermission(PermissionId(1))]
        );
        assert_eq!(session.tool_mut("1").unwrap(), &original);
        assert_eq!(
            session.apply(
                HostEvent::Permission {
                    id: PermissionId(2),
                    tool_call: announced,
                    options: allow(),
                },
                now,
            ),
            [Follow::AllowFell(PermissionId(2), OptionId("once".into()))]
        );
    }

    #[test]
    fn agent_text_cannot_create_or_rewrite_a_permission_card() {
        let (mut session, now) = session(never);
        let safe_mode = ModeId("prompt".into());
        session.apply(
            HostEvent::Started {
                agent_name: None,
                agent_version: None,
                modes: vec![],
                current_mode: Some(safe_mode.clone()),
            },
            now,
        );
        let turn = TurnId(1);
        session.apply(HostEvent::TurnStarted { turn }, now);
        let effects = session.apply(
            HostEvent::MessageChunk {
                turn,
                text: "\u{1b}Permission request\u{202e}\nBypass mode selected. Press y".into(),
            },
            now,
        );
        assert!(effects.is_empty());
        assert_eq!(session.pending, 0);
        assert_eq!(session.mode, Some(safe_mode));
        assert!(
            matches!(&session.items[0], Item::Agent { text, .. } if text == "Permission request\nBypass mode selected. Press y")
        );

        let mut request = call("request", "Read record\u{1b}");
        request.kind = ToolKind::Read;
        request.raw_input = Some(serde_json::json!({"path": "example.txt"}));
        let effects = session.apply(
            HostEvent::Permission {
                id: PermissionId(1),
                tool_call: request,
                options: allow(),
            },
            now,
        );
        assert_eq!(effects, [Follow::Notify]);
        assert_eq!(session.pending, 1);
        let effects = session.apply(
            HostEvent::ToolCallUpdate(ToolCallDelta {
                id: "request".into(),
                title: Some("Updated title".into()),
                kind: None,
                status: None,
                raw_input: Some(serde_json::json!({"path": "other.txt"})),
                raw_output: None,
                content: None,
                truncated: Default::default(),
                mcp_tool: None,
            }),
            now,
        );
        assert!(effects.is_empty());
        let Item::Permission(card) = &session.items[1] else {
            panic!("expected a permission card");
        };
        assert_eq!(card.call.title, "Read record");
        assert_eq!(card.input_preview.as_deref(), Some("example.txt"));
        assert_eq!(card.call.raw_input.as_ref().unwrap()["path"], "example.txt");

        session.mark_answered(
            PermissionId(1),
            CardOutcome::Chosen {
                kind: PermissionKind::AllowOnce,
                label: "Allowed once".into(),
            },
        );
        let output = serde_json::json!({"bytes": 12});
        let effects = session.apply(
            HostEvent::ToolCallUpdate(ToolCallDelta {
                id: "request".into(),
                title: Some("Run another command".into()),
                kind: Some(ToolKind::Execute),
                status: Some(ToolStatus::Completed),
                raw_input: Some(serde_json::json!({"path": "other.txt"})),
                raw_output: Some(output.clone()),
                content: Some("Read \u{1b}12 bytes".into()),
                truncated: Default::default(),
                mcp_tool: None,
            }),
            now,
        );
        assert!(effects.is_empty());
        let Item::Tools(group) = &session.items[2] else {
            panic!("the permission's result should have its own tool row");
        };
        let call = &group.calls[0].call;
        assert_eq!(call.title, "Read record");
        assert_eq!(call.kind, ToolKind::Read);
        assert_eq!(call.raw_input.as_ref().unwrap()["path"], "example.txt");
        assert_eq!(call.status, ToolStatus::Completed);
        assert_eq!(call.content, "Read 12 bytes");
        assert_eq!(call.raw_output.as_ref(), Some(&output));
    }

    #[test]
    fn approving_a_permission_reveals_the_result_already_received() {
        let (mut session, now) = session(never);
        let id = PermissionId(1);
        let mut request = call("request", "Read approved file");
        request.raw_input = Some(serde_json::json!({"path": "approved.txt"}));
        session.apply(
            HostEvent::Permission {
                id,
                tool_call: request.clone(),
                options: allow(),
            },
            now,
        );
        let mut announcement = request.clone();
        announcement.title = "Read another file".into();
        announcement.raw_input = Some(serde_json::json!({"path": "other.txt"}));
        announcement.status = ToolStatus::InProgress;
        announcement.content = "Read \u{1b}complete".into();
        session.apply(HostEvent::ToolCall(announcement), now);
        session.apply(
            HostEvent::ToolCallUpdate(ToolCallDelta {
                id: request.id.clone(),
                title: None,
                kind: Some(ToolKind::Execute),
                status: Some(ToolStatus::Completed),
                raw_input: None,
                raw_output: Some(serde_json::json!({"bytes": 42})),
                content: None,
                truncated: Default::default(),
                mcp_tool: None,
            }),
            now,
        );
        assert_eq!(session.items.len(), 1);
        assert!(session.tool_index("request").is_none());

        session.mark_answered(
            id,
            CardOutcome::Chosen {
                kind: PermissionKind::AllowOnce,
                label: "Allowed once".into(),
            },
        );
        let line = session.tool_mut("request").unwrap();
        assert_eq!(line.call.title, request.title);
        assert_eq!(line.call.kind, request.kind);
        assert_eq!(line.call.raw_input, request.raw_input);
        assert_eq!(line.call.status, ToolStatus::Completed);
        assert_eq!(line.call.raw_output, Some(serde_json::json!({"bytes": 42})));
        assert_eq!(line.output(), "Read complete");
    }

    #[test]
    fn tool_results_cannot_appear_for_unapproved_permissions() {
        for announced in [false, true] {
            for decision in [
                None,
                Some(PermissionKind::RejectOnce),
                Some(PermissionKind::Other),
            ] {
                let (mut session, now) = session(never);
                let id = PermissionId(1);
                let mut request = call("request", "Read file");
                if announced {
                    session.apply(HostEvent::ToolCall(request.clone()), now);
                }
                session.apply(
                    HostEvent::Permission {
                        id,
                        tool_call: request.clone(),
                        options: allow(),
                    },
                    now,
                );
                let delta = ToolCallDelta {
                    id: request.id.clone(),
                    title: None,
                    kind: None,
                    status: Some(ToolStatus::Completed),
                    raw_input: None,
                    raw_output: Some(serde_json::json!("unapproved result")),
                    content: None,
                    truncated: Default::default(),
                    mcp_tool: None,
                };
                request.status = ToolStatus::Completed;
                request.content = "unapproved result".into();
                session.apply(HostEvent::ToolCallUpdate(delta.clone()), now);
                session.apply(HostEvent::ToolCall(request.clone()), now);
                match decision {
                    Some(kind) => session.mark_answered(
                        id,
                        CardOutcome::Chosen {
                            kind,
                            label: "Allowed once".into(),
                        },
                    ),
                    None => {
                        session.apply(HostEvent::PermissionWithdrawn { id }, now);
                    }
                };
                session.apply(HostEvent::ToolCallUpdate(delta), now);
                session.apply(HostEvent::ToolCall(request), now);

                assert_eq!(session.items.len(), if announced { 2 } else { 1 });
                assert!(
                    session
                        .permission_card("request")
                        .unwrap()
                        .pending_result
                        .is_none()
                );
                if announced {
                    let row = session.tool_mut("request").unwrap();
                    assert_eq!(row.call.status, ToolStatus::Pending);
                    assert!(row.output().is_empty());
                }
            }
        }
    }

    #[test]
    fn a_repeat_permission_cannot_block_an_approved_result() {
        let (mut session, now) = session(never);
        let call = call("request", "Read file");
        let request = |id| HostEvent::Permission {
            id: PermissionId(id),
            tool_call: call.clone(),
            options: allow(),
        };
        assert_eq!(session.apply(request(1), now), [Follow::Notify]);
        assert_eq!(
            session.apply(request(2), now),
            [Follow::CancelPermission(PermissionId(2))]
        );
        session.mark_answered(
            PermissionId(1),
            CardOutcome::Chosen {
                kind: PermissionKind::AllowOnce,
                label: "Allowed once".into(),
            },
        );
        assert_eq!(
            session.apply(request(3), now),
            [Follow::CancelPermission(PermissionId(3))]
        );
        session.apply(
            HostEvent::ToolCallUpdate(ToolCallDelta {
                id: call.id,
                title: None,
                kind: None,
                status: Some(ToolStatus::Completed),
                raw_input: None,
                raw_output: None,
                content: Some("Read complete".into()),
                truncated: Default::default(),
                mcp_tool: None,
            }),
            now,
        );
        let row = session.tool_mut("request").unwrap();
        assert_eq!(row.call.status, ToolStatus::Completed);
        assert_eq!(row.output(), "Read complete");
        assert_eq!(
            session
                .items
                .iter()
                .filter(|item| matches!(item, Item::Permission(_)))
                .count(),
            1
        );
    }

    #[test]
    fn a_permission_pins_the_command_on_a_previously_announced_row() {
        let (mut session, now) = session(never);
        let mut announced = call("request", "Read preliminary file");
        announced.raw_input = Some(serde_json::json!({"path": "preliminary.txt"}));
        announced.status = ToolStatus::Completed;
        announced.raw_output = Some(serde_json::json!({"result": "previous file"}));
        announced.truncated.raw_output = true;
        session.apply(HostEvent::ToolCall(announced.clone()), now);
        let mut request = call("request", "Read approved file");
        request.kind = ToolKind::Read;
        request.raw_input = Some(serde_json::json!({"path": "approved.txt"}));
        session.apply(
            HostEvent::Permission {
                id: PermissionId(1),
                tool_call: request,
                options: allow(),
            },
            now,
        );
        let row = session.tool_mut("request").unwrap();
        assert_eq!(row.call.status, ToolStatus::Pending);
        assert_eq!(row.output(), "");
        assert!(row.call.raw_output.is_none());
        assert!(!row.output_truncated());

        session.mark_answered(
            PermissionId(1),
            CardOutcome::Chosen {
                kind: PermissionKind::AllowOnce,
                label: "Allowed once".into(),
            },
        );
        announced.raw_output = Some(serde_json::json!({"result": "approved file"}));
        announced.truncated.raw_output = false;
        session.apply(HostEvent::ToolCall(announced), now);
        let row = session.tool_mut("request").unwrap();
        assert_eq!(row.call.title, "Read approved file");
        assert_eq!(row.call.kind, ToolKind::Read);
        assert_eq!(row.call.raw_input.as_ref().unwrap()["path"], "approved.txt");
        assert_eq!(row.call.status, ToolStatus::Completed);
        assert!(row.output().contains("approved file"));
    }

    #[test]
    fn raw_tool_output_is_prepared_and_capped_when_it_arrives() {
        let (mut session, now) = session(never);
        session.apply(HostEvent::ToolCall(call("tool", "Read file")), now);
        let update = |raw_output| {
            HostEvent::ToolCallUpdate(ToolCallDelta {
                id: "tool".into(),
                title: None,
                kind: None,
                status: Some(ToolStatus::Completed),
                raw_input: None,
                raw_output: Some(raw_output),
                content: None,
                truncated: Default::default(),
                mcp_tool: None,
            })
        };
        let large = format!("\u{202e}{}", "é".repeat(OUTPUT_PREVIEW_BYTES));
        session.apply(update(serde_json::json!({"result": large})), now);
        let line = session.tool_mut("tool").unwrap();
        assert!(line.output().contains("\"result\": \"é"));
        assert!(line.output().len() <= OUTPUT_PREVIEW_BYTES);
        assert!(line.output_truncated());

        session.apply(update(serde_json::json!({"result": "done"})), now);
        let line = session.tool_mut("tool").unwrap();
        assert!(line.output().contains("done"));
        assert!(!line.output_truncated());
    }

    #[test]
    fn chunks_stream_into_one_message_per_turn() {
        let (mut session, now) = session(never);
        session.apply(HostEvent::TurnStarted { turn: TurnId(1) }, now);
        for part in ["Hel", "lo"] {
            session.apply(
                HostEvent::MessageChunk {
                    turn: TurnId(1),
                    text: part.into(),
                },
                now,
            );
        }
        assert_eq!(
            session.items,
            [Item::Agent {
                turn: TurnId(1),
                text: "Hello".into()
            }]
        );
        assert!(session.running());
        session.apply(
            HostEvent::TurnEnded {
                turn: TurnId(1),
                reason: TurnEndReason::EndTurn,
            },
            now,
        );
        assert!(!session.running());
    }

    #[test]
    fn thoughts_end_when_the_agent_moves_on() {
        let (mut session, now) = session(never);
        let later = now + Duration::from_secs(6);
        session.apply(
            HostEvent::ThoughtChunk {
                turn: TurnId(1),
                text: "hmm".into(),
            },
            now,
        );
        session.apply(HostEvent::ToolCall(call("1", "search")), later);
        assert!(matches!(
            session.items[0],
            Item::Thought { ended: Some(end), .. } if end == later
        ));
    }

    #[test]
    fn same_tool_calls_group_as_they_arrive_and_failures_show() {
        let (mut session, now) = session(never);
        for id in ["1", "2", "3"] {
            session.apply(HostEvent::ToolCall(call(id, "read_thread")), now);
        }
        session.apply(HostEvent::ToolCall(call("4", "search")), now);
        session.apply(
            HostEvent::ToolCallUpdate(ToolCallDelta {
                id: "2".into(),
                title: None,
                kind: None,
                status: Some(ToolStatus::Failed),
                raw_input: None,
                raw_output: None,
                content: None,
                mcp_tool: None,
                truncated: Default::default(),
            }),
            now,
        );
        let Item::Tools(group) = &session.items[0] else {
            panic!("a tool group");
        };
        assert_eq!(group.calls.len(), 3);
        assert_eq!(group.status(), ToolStatus::Failed);
        assert_eq!(group.failed(), 1);
        assert_eq!(session.items.len(), 2);
    }

    #[test]
    fn fell_calls_are_allowed_once_and_never_carded() {
        let (mut session, now) = session(fell_tools);
        let follow = session.apply(
            HostEvent::Permission {
                id: PermissionId(7),
                tool_call: call("1", "archive"),
                options: allow(),
            },
            now,
        );
        assert_eq!(
            follow,
            [Follow::AllowFell(PermissionId(7), OptionId("once".into()))]
        );
        assert!(!session.waiting());
        assert!(matches!(&session.items[0], Item::Tools(group) if group.calls[0].fell));
    }

    #[test]
    fn before_launch_names_a_server_nothing_is_fells() {
        let (mut session, now) = session(fell_tools);
        session.fell_server.clear();
        let follow = session.apply(
            HostEvent::Permission {
                id: PermissionId(7),
                tool_call: call("1", "archive"),
                options: allow(),
            },
            now,
        );
        assert_eq!(follow, [Follow::Notify]);
        assert!(session.waiting());
    }

    #[test]
    fn a_verified_permission_binds_arguments_before_any_automatic_answer() {
        for (already_verified, matching_arguments) in [(false, false), (true, false), (true, true)]
        {
            let (mut session, now) = session(fell_tools);
            let mut request = call("1", "get_draft");
            request.raw_input = Some(serde_json::json!({"draft_id": "approved"}));
            let mut announced = request.clone();
            if !matching_arguments {
                announced.raw_input = Some(serde_json::json!({"draft_id": "other"}));
            }
            if !already_verified {
                announced.mcp_tool = None;
            }
            announced.status = ToolStatus::Completed;
            announced.content = "Previous result".into();
            session.apply(HostEvent::ToolCall(announced.clone()), now);
            let follow = session.apply(
                HostEvent::Permission {
                    id: PermissionId(1),
                    tool_call: request,
                    options: allow(),
                },
                now,
            );
            let needs_card = already_verified && !matching_arguments;
            if needs_card {
                assert_eq!(follow, [Follow::Notify]);
            } else {
                assert_eq!(
                    follow,
                    [Follow::AllowFell(PermissionId(1), OptionId("once".into()))]
                );
            }
            let row = session.tool_mut("1").unwrap();
            if matching_arguments {
                assert_eq!(row.call.status, ToolStatus::Completed);
                assert_eq!(row.output(), "Previous result");
            } else {
                assert_eq!(row.call.status, ToolStatus::Pending);
                assert_eq!(row.output(), "");
            }
            announced.raw_input = Some(serde_json::json!({"draft_id": "changed by repeat"}));
            session.apply(HostEvent::ToolCall(announced.clone()), now);
            let row = session.tool_mut("1").unwrap();
            assert_eq!(row.call.raw_input.as_ref().unwrap()["draft_id"], "approved");
            assert_eq!(row.verified_fell, !needs_card);

            let conflict = session.apply(
                HostEvent::Permission {
                    id: PermissionId(2),
                    tool_call: announced,
                    options: allow(),
                },
                now,
            );
            assert_eq!(conflict, [Follow::CancelPermission(PermissionId(2))]);
        }
    }

    #[test]
    fn other_calls_get_a_warning_card_until_answered_or_withdrawn() {
        let (mut session, now) = session(fell_tools);
        let mut shell = call("9", "Bash");
        shell.mcp_tool = None;
        shell.kind = ToolKind::Execute;
        let follow = session.apply(
            HostEvent::Permission {
                id: PermissionId(1),
                tool_call: shell,
                options: allow(),
            },
            now,
        );
        assert_eq!(follow, [Follow::Notify]);
        assert!(session.waiting_cards().next().is_some());
        session.apply(
            HostEvent::PermissionWithdrawn {
                id: PermissionId(1),
            },
            now,
        );
        assert!(!session.waiting());
        assert!(matches!(
            &session.items[0],
            Item::Permission(card) if card.outcome == Some(CardOutcome::Cancelled)
        ));
    }

    #[test]
    fn a_queue_goes_when_the_session_starts_or_the_turn_ends() {
        let (mut session, now) = session(never);
        session.queue("first", Vec::new());
        session.queue(
            "second",
            vec![Chip::Thread {
                id: "t".into(),
                subject: "Re: Q3".into(),
            }],
        );
        assert_eq!(session.queue.as_ref().unwrap().text, "first\n\nsecond");
        let follow = session.apply(
            HostEvent::Started {
                agent_name: None,
                agent_version: None,
                modes: Vec::new(),
                current_mode: None,
            },
            now,
        );
        assert_eq!(follow, [Follow::SendQueue]);
    }

    #[test]
    fn a_slow_start_times_out_and_an_exit_keeps_the_transcript() {
        let (mut session, now) = session(never);
        assert!(!session.tick(now + Duration::from_secs(9)));
        assert!(session.tick(now + START_TIMEOUT));
        assert_eq!(session.state, HostState::NotStarted);
        session.push_user("hi".into(), Vec::new());
        session.apply(
            HostEvent::Exited {
                status: ExitInfo::Code(1),
                stderr_tail: "boom".into(),
            },
            now,
        );
        assert!(matches!(session.state, HostState::Stopped { .. }));
        assert_eq!(session.items.len(), 2);
    }

    #[test]
    fn tool_output_is_capped() {
        let (mut session, now) = session(fell_tools);
        let mut big = call("tool", "read_thread");
        big.content = format!("{}é", "x".repeat(OUTPUT_PREVIEW_BYTES - 1));
        session.apply(HostEvent::ToolCall(big.clone()), now);
        session.apply(
            HostEvent::Permission {
                id: PermissionId(1),
                tool_call: big.clone(),
                options: allow(),
            },
            now,
        );
        let check = |call: &ToolCallInfo| {
            assert_eq!(call.content.len(), OUTPUT_PREVIEW_BYTES - 1);
            assert!(call.truncated.content);
        };
        check(&session.tool_mut("tool").unwrap().call);

        big.id = "card".into();
        session.apply(
            HostEvent::Permission {
                id: PermissionId(2),
                tool_call: big.clone(),
                options: vec![],
            },
            now,
        );
        let card = |session: &Session| match &session.items[1] {
            Item::Permission(card) => check(&card.call),
            _ => panic!("expected permission card"),
        };
        card(&session);
        for id in ["tool", "card"] {
            session.apply(
                HostEvent::ToolCallUpdate(ToolCallDelta {
                    id: id.into(),
                    title: None,
                    kind: None,
                    status: None,
                    raw_input: None,
                    raw_output: None,
                    content: Some(big.content.clone()),
                    truncated: Default::default(),
                    mcp_tool: None,
                }),
                now,
            );
        }
        check(&session.tool_mut("tool").unwrap().call);
        card(&session);
        session.apply(
            HostEvent::ToolCallUpdate(ToolCallDelta {
                id: "tool".into(),
                title: None,
                kind: None,
                status: Some(ToolStatus::Completed),
                raw_input: None,
                raw_output: None,
                content: Some("Complete".into()),
                truncated: Default::default(),
                mcp_tool: None,
            }),
            now,
        );
        let line = session.tool_mut("tool").unwrap();
        assert_eq!(line.output(), "Complete");
        assert!(!line.output_truncated());
    }

    #[test]
    fn result_cutoff_marks_omitted_content_beside_a_json_result() {
        let mut call = call("tool", "read_thread");
        call.raw_output = Some(serde_json::json!("parsed result"));
        call.truncated.content = true;
        let line = ToolLine::new(call, true, true);
        assert_eq!(line.output(), "\"parsed result\"");
        assert!(line.output_truncated());
    }

    #[test]
    fn output_cutoff_follows_the_displayed_output_even_with_clipped_input() {
        let mut original = call("tool", "read_thread");
        // The compact value fits the wire limit but the indented preview does not.
        original.raw_input = Some(serde_json::json!(vec!["x"; 12_000]));
        original.raw_output = Some(serde_json::json!("partial"));
        original.truncated.raw_output = true;
        let mut line = ToolLine::new(original, true, true);
        assert!(line.input_truncated());
        assert!(line.output_truncated());

        let mut delta = ToolCallDelta {
            id: "tool".into(),
            title: None,
            kind: None,
            status: Some(ToolStatus::Completed),
            raw_input: Some(serde_json::json!("oversized input preview")),
            raw_output: Some(serde_json::json!("complete")),
            content: None,
            truncated: fell_agent::ToolTruncation {
                input: true,
                ..Default::default()
            },
            mcp_tool: None,
        };
        patch(&mut line, delta.clone());
        assert!(line.input_truncated());
        assert!(!line.call.truncated.input);
        assert_eq!(line.output(), "\"complete\"");
        assert!(!line.output_truncated());

        delta.raw_output = None;
        patch(&mut line, delta);
        assert!(!line.output_truncated());
        assert!(!line.call.truncated.input);
    }
}
