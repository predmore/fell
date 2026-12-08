//! The agent panel's state and keys, independent of how it is drawn. The
//! window owns one [`Panel`]; each account gets its own [`Session`].
//! See docs/agents.md, "The agent panel".

pub mod prompt;
pub mod session;

use std::time::{Duration, Instant};

use fell_agent::{OptionId, PermissionId, PermissionKind};
use fell_core::notes::display_safe;

use crate::model::agents::Control;
pub use prompt::{Edit, Mode, Prompt};
pub use session::{CardOutcome, Chip, Follow, HostState, Item, Notice, Session};

/// Cards and scope rows take keys and clicks only after the cursor (or the
/// pointer) has rested on them this long.
pub const ARMING: Duration = Duration::from_millis(500);

/// The same ceiling as a conversation page count.
const MAX_PAGE_COUNT: usize = 10_000;

fn page_count_of(count: usize) -> usize {
    count.max(1).min(MAX_PAGE_COUNT)
}
/// The prompt grows to this many lines, then scrolls.
pub const PROMPT_MAX_LINES: usize = 8;

/// A key as the panel reads it. The view builds these from GPUI strokes,
/// so modifiers GPUI reports separately (Shift-Enter) arrive whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    /// Text typed in insert mode, or a printable normal-mode key.
    Text(String),
    Enter {
        shift: bool,
        ctrl: bool,
    },
    Escape,
    Backspace,
    Tab {
        shift: bool,
    },
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageDown,
    PageUp,
    Ctrl(char),
    Alt(char),
}

/// Where the panel's cursor is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cursor {
    Prompt,
    /// A transcript item; on a permission card, its header.
    Item(usize),
    /// One option row of the permission card at this item.
    Choice {
        item: usize,
        row: usize,
    },
    /// A mail-access row: on the first-run card at `item`, or in the
    /// block pinned under the header (`None`).
    Access {
        item: Option<usize>,
        row: usize,
    },
    /// The state card under the transcript (no harness, not installed,
    /// sign-in, not started, stopped).
    State,
    /// A row of the harness list shown before any harness is chosen.
    Harness(usize),
}

/// What the window must do for a key or an event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Launch the account's harness.
    Start,
    AskThread,
    ResumeAskSwitch,
    Send {
        text: String,
        chips: Vec<Chip>,
    },
    Cancel,
    Answer {
        id: PermissionId,
        option: Option<OptionId>,
    },
    NewSession,
    Grant(Control),
    OpenThread(String),
    OpenDraft(String),
    /// `Tab`/`Shift-Tab`: the next or previous link in the focused item.
    FocusLink {
        back: bool,
    },
    Copy(String),
    /// `y` on a state card.
    CopyState,
    /// `Enter` on a stopped or not-started card: show or hide stderr.
    ToggleStderr,
    ChooseHarness(usize),
    /// Back to the harness list from a harness that can't start.
    ChooseAnother,
    OpenHarnessSettings,
    /// Leave the panel for the conversation (`h`).
    LeaveLeft,
    /// Fell's one undo.
    Undo,
    FullWidth,
    Latest,
    Page {
        count: usize,
        down: bool,
        half: bool,
    },
    /// The session's mode picker (`Space a m` or a click).
    PickMode,
}

/// What the panel did with a key.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Handled(Vec<Effect>),
    /// Not a panel key: the window's keymap gets it (the leader, `:`, the
    /// `g` folder keys, pane keys).
    Pass,
    /// A mail key: swallowed so a habit can't archive from the panel.
    Dropped,
}

impl Outcome {
    fn one(effect: Effect) -> Self {
        Self::Handled(vec![effect])
    }

    fn done() -> Self {
        Self::Handled(Vec::new())
    }
}

/// What the window knows that the panel needs for a key.
#[derive(Clone, Debug, Default)]
pub struct Context {
    /// The chip a message would carry now.
    pub chip: Option<Chip>,
    /// Text selected with the mouse in the panel.
    pub selection: Option<String>,
    /// Harnesses to list when none is chosen.
    pub harnesses: usize,
}

/// The first-run access rows and the pinned block, in order.
pub const ACCESS_ROWS: [Control; 4] = Control::SCOPES;

#[derive(Clone, Debug, Default)]
pub struct Panel {
    pub open: bool,
    /// Sessions, one per account, in the order they started.
    pub sessions: Vec<Session>,
    /// The account on screen.
    pub account: String,
    pub cursor: Option<Cursor>,
    pub prompt: Prompt,
    /// The `Space a g` block is open under the header.
    pub grants_open: bool,
    /// When the cursor arrived where it is, for arming.
    arrived: Option<Instant>,
    /// The chip was removed for the next message.
    pub chip_dropped: bool,
    /// Chips taken back with a queued message (`Up`): they were captured
    /// when it was first sent, so they stay with it.
    held_chips: Option<Vec<Chip>>,
    /// Where the cursor was before a pinned block took it.
    before_grants: Option<Cursor>,
    /// A typed count waiting for a transcript page key.
    page_count: usize,
}

/// A page moves the viewport and the cursor's screen slot by the same
/// distance. At the ends, the cursor can continue to the viewport edge.
pub fn page_target(
    viewport: f32,
    top: f32,
    max_top: f32,
    cursor_slot: f32,
    distance: f32,
) -> (f32, f32) {
    let target = (top + distance).clamp(0., max_top);
    let slot = cursor_slot.clamp(0., viewport);
    let bottom = (target + viewport).next_down().max(target);
    let cursor = (top + slot + distance).clamp(target, bottom);
    (target - top, cursor)
}

impl Panel {
    pub fn page_count(&self) -> usize {
        self.page_count
    }

    pub fn clear_page_count(&mut self) {
        self.page_count = 0;
    }

    pub fn session(&self) -> Option<&Session> {
        self.sessions
            .iter()
            .rev()
            .find(|session| session.account == self.account)
    }

    pub fn session_mut(&mut self) -> Option<&mut Session> {
        let account = self.account.clone();
        self.sessions
            .iter_mut()
            .rev()
            .find(|session| session.account == account)
    }

    pub fn session_at_generation_mut(
        &mut self,
        account: &str,
        generation: u64,
    ) -> Option<&mut Session> {
        self.sessions
            .iter_mut()
            .rev()
            .find(|session| session.account == account && session.generation == generation)
    }

    pub fn mode_session(&self) -> Option<&Session> {
        self.session()
            .filter(|session| session.state == HostState::Ready && !session.modes.is_empty())
    }

    /// Whether any account's agent waits on the user.
    pub fn waiting(&self) -> bool {
        self.sessions.iter().any(Session::waiting)
    }

    /// Whether the cursor has rested long enough for a card key.
    pub fn armed(&self, now: Instant) -> bool {
        self.arrived
            .is_some_and(|arrived| now.duration_since(arrived) >= ARMING)
    }

    /// The moment the cursor's card arms, for the view's fade.
    pub fn arming_since(&self) -> Option<Instant> {
        self.arrived
    }

    fn place(&mut self, cursor: Cursor, now: Instant) {
        self.page_count = 0;
        if self.cursor != Some(cursor) {
            if cursor != Cursor::Prompt {
                self.prompt.cancel_composition();
            }
            let was_card = self.cursor.is_some_and(|cursor| self.arms(cursor));
            let card = self.arms(cursor);
            // Moving between rows of one card keeps it armed; arriving from
            // elsewhere starts the count again.
            if !(was_card && card && self.same_card(self.cursor, cursor)) {
                self.arrived = Some(now);
            }
        }
        self.cursor = Some(cursor);
    }

    fn arms(&self, cursor: Cursor) -> bool {
        match cursor {
            Cursor::Item(index) => matches!(
                self.session().and_then(|session| session.items.get(index)),
                Some(Item::Permission(card)) if card.waiting()
            ),
            // Only permission cards arm: scope rows answer at once, so
            // turning a scope off always works the moment you ask.
            Cursor::Choice { .. } => true,
            _ => false,
        }
    }

    fn same_card(&self, from: Option<Cursor>, to: Cursor) -> bool {
        let card = |cursor: Cursor| match cursor {
            Cursor::Item(item) | Cursor::Choice { item, .. } => Some(item),
            _ => None,
        };
        from.and_then(card).is_some() && from.and_then(card) == card(to)
    }

    /// The oldest waiting card, where focus goes when one waits.
    fn waiting_card(&self) -> Option<usize> {
        self.session()?
            .waiting_cards()
            .next()
            .map(|(index, _)| index)
    }

    /// `Space a p` or a click on the mark, with the panel closed: opens it
    /// on what needs the user (a waiting card, then the state's card, in
    /// normal mode), otherwise on the prompt in insert mode. Starting has no
    /// card, so it opens on the prompt, where a message queues.
    pub fn open_from_closed(&mut self, now: Instant) {
        self.open = true;
        self.arrived = Some(now);
        match self
            .waiting_card()
            .map(Cursor::Item)
            .or_else(|| self.state_cursor())
        {
            Some(card) => {
                self.prompt.normal_mode();
                self.place(card, now);
            }
            None => {
                self.prompt.insert_mode();
                self.place(Cursor::Prompt, now);
            }
        }
    }

    /// A pane key or `Space a p` on an open panel: back where the cursor
    /// was, in normal mode, unless a card waits.
    pub fn enter(&mut self, now: Instant) {
        // Coming back never finds a card already armed.
        self.arrived = Some(now);
        self.prompt.normal_mode();
        if let Some(card) = self.waiting_card() {
            self.place(Cursor::Item(card), now);
        } else {
            let cursor = self
                .cursor
                .filter(|cursor| self.valid(*cursor))
                .or(self.state_cursor())
                .unwrap_or(Cursor::Prompt);
            self.place(cursor, now);
        }
    }

    /// Is there a prompt to type into? Not before a harness is chosen, and
    /// not while the chosen one isn't installed or can't start, until one
    /// has run: then the prompt stays in every state.
    pub fn has_prompt(&self) -> bool {
        self.session().is_some_and(|session| {
            session.ever_ready
                || !matches!(
                    session.state,
                    HostState::NotInstalled { .. } | HostState::Failed(_)
                )
        })
    }

    /// The state card the cursor lands on when one shows.
    fn state_cursor(&self) -> Option<Cursor> {
        match self.session() {
            None => Some(Cursor::Harness(0)),
            Some(session) => match session.state {
                HostState::Ready | HostState::Starting { .. } => None,
                _ => Some(Cursor::State),
            },
        }
    }

    fn valid(&self, cursor: Cursor) -> bool {
        let items = self.session().map_or(0, |session| session.items.len());
        match cursor {
            Cursor::Prompt => self.has_prompt(),
            Cursor::Item(index) | Cursor::Choice { item: index, .. } => index < items,
            Cursor::Access {
                item: Some(index), ..
            } => index < items,
            Cursor::Access { item: None, .. } => self.grants_open,
            Cursor::State => self.state_cursor() == Some(Cursor::State),
            Cursor::Harness(_) => self.session().is_none(),
        }
    }

    /// A click on a transcript item: the cursor goes there, and a click
    /// expands what `Enter` would.
    pub fn click_item(&mut self, index: usize, now: Instant) {
        if !self.valid(Cursor::Item(index)) {
            return;
        }
        self.prompt.normal_mode();
        self.place(Cursor::Item(index), now);
        self.expand(index);
    }

    /// A click in the prompt: the caret and insert mode.
    pub fn focus_prompt_insert(&mut self) {
        if self.has_prompt() {
            self.page_count = 0;
            self.prompt.cancel_composition();
            self.cursor = Some(Cursor::Prompt);
            self.prompt.insert_mode();
        }
    }

    /// The send button.
    pub fn send_click(&mut self, context: &Context) -> Vec<Effect> {
        self.send(context, false)
    }

    /// A click on a permission option, already armed by the view.
    /// A click on a card's option row. It counts only if the card drawn at
    /// `item` is still the waiting card with that request ID: a card left
    /// from an earlier session never answers the new one's request.
    pub fn answer_click(
        &mut self,
        item: usize,
        id: PermissionId,
        option: OptionId,
        now: Instant,
    ) -> Vec<Effect> {
        let current = self.session().is_some_and(|session| {
            matches!(session.items.get(item), Some(Item::Permission(card)) if card.id == id && card.waiting())
        });
        if !current {
            return Vec::new();
        }
        self.answer(id, Some(option), now)
    }

    /// Back to the harness list: the account's session goes, transcript
    /// and all, since it never started.
    pub fn drop_session(&mut self, now: Instant) {
        let account = self.account.clone();
        self.sessions.retain(|session| session.account != account);
        self.place(Cursor::Harness(0), now);
    }

    /// `Space a g` or a click on the header's scopes.
    pub fn toggle_grants(&mut self, now: Instant) {
        if self.grants_open {
            self.close_grants(now);
        } else {
            self.grants_open = true;
            self.before_grants = self.cursor;
            self.prompt.normal_mode();
            self.place(Cursor::Access { item: None, row: 0 }, now);
        }
    }

    fn close_grants(&mut self, now: Instant) {
        self.grants_open = false;
        let back = self
            .before_grants
            .take()
            .filter(|cursor| self.valid(*cursor));
        let fallback = self.state_cursor().unwrap_or(Cursor::Prompt);
        self.place(back.unwrap_or(fallback), now);
    }

    /// The chips for the next message: those taken back with a queued
    /// message, else the live one unless the user removed it.
    pub fn chips(&self, context: &Context) -> Vec<Chip> {
        match &self.held_chips {
            Some(held) => held.clone(),
            None if self.chip_dropped => Vec::new(),
            None => context.chip.clone().into_iter().collect(),
        }
    }

    /// The active Ask scope or the context attached to the next message.
    /// Several recalled attachments share one label.
    pub fn chip_label(&self, context: &Context) -> Option<String> {
        if let Some(label) = self
            .session()
            .and_then(|session| session.ask_label.as_ref())
        {
            return Some(label.clone());
        }
        let chips = self.chips(context);
        if chips.len() < 2 {
            return chips.first().map(Chip::label);
        }
        let mut threads = 0;
        let mut labels = Vec::new();
        for chip in chips {
            match chip {
                Chip::Thread { .. } | Chip::AskThread { .. } => threads += 1,
                Chip::Threads { ids, .. } => threads += ids.len(),
                Chip::Draft { .. } => labels.push(chip.label()),
            }
        }
        if threads > 0 {
            labels.push(format!("{threads} threads"));
        }
        Some(labels.join(" · "))
    }

    /// The chip's ×, or `Backspace` at the start of an empty prompt.
    pub fn drop_chip(&mut self) {
        self.chip_dropped = true;
        self.held_chips = None;
    }

    pub fn attach_thread_ask(&mut self, account: String, id: String, subject: String) {
        self.held_chips = Some(vec![Chip::AskThread {
            account,
            id,
            subject,
        }]);
        self.chip_dropped = false;
        if self.waiting_card().is_none() {
            self.focus_prompt_insert();
        }
    }

    pub fn discard_thread_ask(&mut self, account: &str) {
        let Some(chips) = &mut self.held_chips else {
            return;
        };
        let before = chips.len();
        chips.retain(|chip| {
            !matches!(chip, Chip::AskThread { account: attached, .. } if attached == account)
        });
        if chips.is_empty() && before > 0 {
            self.drop_chip();
        }
    }

    pub fn thread_ask(&self, account: &str) -> Option<&str> {
        self.pending_thread_ask(account).map(|(id, _)| id)
    }

    fn pending_thread_ask(&self, account: &str) -> Option<(&str, &str)> {
        let queued = self
            .session()
            .filter(|session| session.account == account)
            .and_then(|session| session.queue.as_ref())
            .map_or(&[][..], |queue| queue.chips.as_slice());
        queued
            .iter()
            .chain(self.held_chips.as_deref().unwrap_or_default())
            .find_map(|chip| match chip {
                Chip::AskThread {
                    account: attached,
                    id,
                    subject,
                } if attached == account => Some((id.as_str(), subject.as_str())),
                _ => None,
            })
    }

    pub fn ask_label(&self, account: &str, thread: &str) -> String {
        if let Some((_, subject)) = self
            .pending_thread_ask(account)
            .filter(|(id, _)| *id == thread)
            .filter(|(_, subject)| !subject.trim().is_empty())
        {
            return format!("Only: {subject}");
        }
        self.session()
            .filter(|session| {
                session.account == account && session.mcp_scope.ask_thread() == Some(thread)
            })
            .and_then(|session| session.ask_label.clone())
            .unwrap_or_else(|| "Only this conversation".into())
    }

    pub fn chip_is_removable(&self) -> bool {
        self.thread_ask(&self.account).is_none()
            && self
                .session()
                .is_none_or(|session| session.ask_label.is_none())
    }

    pub fn retry_thread_ask(&self, account: &str) -> Option<&str> {
        self.thread_ask(account).or_else(|| {
            self.session()
                .filter(|session| session.account == account)
                .and_then(|session| session.mcp_scope.ask_thread())
        })
    }

    /// Send what the prompt holds: now, or queued behind a running turn or
    /// a starting harness.
    fn send(&mut self, context: &Context, steer: bool) -> Vec<Effect> {
        // No prompt on screen (a harness that never ran failed): nothing
        // to send, and the draft stays where it is.
        if !self.has_prompt() || self.prompt.marked().is_some() {
            return Vec::new();
        }
        let text = self.prompt.take();
        let has_text = !text.trim().is_empty();
        let chips = if has_text {
            let chips = self.chips(context);
            self.chip_dropped = false;
            self.held_chips = None;
            chips
        } else {
            Vec::new()
        };
        let Some(session) = self.session_mut() else {
            return Vec::new();
        };
        if session.deferred_ask_switch && !session.running() && has_text {
            session.queue(&text, chips);
            return vec![Effect::ResumeAskSwitch];
        }
        let busy = session.running()
            || session.checking_ask
            || session.waiting_for_harness
            || !matches!(session.state, HostState::Ready);
        if steer
            && session.running()
            && (!session.waiting_for_harness || session.deferred_ask_switch)
        {
            // Stop the turn; whatever is typed or queued goes as a steer.
            if has_text {
                session.queue(&text, chips);
            }
            session.steering = session.queue.is_some();
            return vec![Effect::Cancel];
        }
        if busy {
            if has_text {
                session.queue(&text, chips);
            }
            return Vec::new();
        }
        if !has_text {
            return Vec::new();
        }
        if session.queue.is_some() {
            session.queue(&text, chips);
            return self.send_queue().into_iter().collect();
        }
        session.push_user(text.clone(), chips.clone());
        vec![Effect::Send { text, chips }]
    }

    /// The queued block's "Send now", the mouse's steer: stop the running
    /// turn, and the queue goes once it has stopped. Stop alone never sends.
    pub fn send_now(&mut self) -> Vec<Effect> {
        let Some(session) = self.session_mut() else {
            return Vec::new();
        };
        if session.queue.is_none() || (session.waiting_for_harness && !session.deferred_ask_switch)
        {
            return Vec::new();
        }
        if session.running() {
            session.steering = true;
            return vec![Effect::Cancel];
        }
        if session.deferred_ask_switch {
            return vec![Effect::ResumeAskSwitch];
        }
        self.send_queue().into_iter().collect()
    }

    /// The queued block's ×. An earlier Send now goes with it, so text
    /// queued afterwards never inherits that steer.
    pub fn drop_queue(&mut self) {
        if let Some(session) = self.session_mut() {
            session.queue = None;
            session.steering = false;
        }
    }

    pub fn recall_queued_prompt(&mut self) -> bool {
        let Some(mut queued) = self.session_mut().and_then(|session| {
            let queued = session.queue.take()?;
            session.steering = false;
            Some(queued)
        }) else {
            return false;
        };
        self.prompt.cancel_composition();
        if !self.prompt.is_empty() {
            let draft = self.prompt.take();
            queued.join(&draft, self.held_chips.take().unwrap_or_default());
        }
        self.prompt.restore(&queued.text);
        self.held_chips = Some(queued.chips);
        true
    }

    /// A plain stop (`Ctrl-c`, `Space a c`, the stop button): never sends,
    /// even after a Send now that hasn't landed yet.
    pub fn stop(&mut self) -> Vec<Effect> {
        match self.session_mut() {
            Some(session) if session.running() => {
                session.steering = false;
                vec![Effect::Cancel]
            }
            _ => Vec::new(),
        }
    }

    /// The queued block goes as one message (after a turn ends or the
    /// harness starts).
    pub fn send_queue(&mut self) -> Option<Effect> {
        let session = self.session_mut()?;
        if session.running()
            || session.checking_ask
            || session.waiting_for_harness
            || !matches!(session.state, HostState::Ready)
        {
            return None;
        }
        let queued = session.queue.take()?;
        session.push_user(queued.text.clone(), queued.chips.clone());
        Some(Effect::Send {
            text: queued.text,
            chips: queued.chips,
        })
    }

    pub fn key(&mut self, key: Key, context: &Context, now: Instant) -> Outcome {
        if !self.cursor.is_some_and(|cursor| self.valid(cursor)) {
            self.enter(now);
        }
        let Some(cursor) = self.cursor else {
            return Outcome::Pass;
        };
        let count = std::mem::take(&mut self.page_count);
        // Alt-h/l and Ctrl-w belong to the window everywhere but in insert
        // mode's Ctrl-w, which deletes a word.
        match key {
            Key::Alt('h' | 'l') => {
                self.prompt.cancel_composition();
                return Outcome::Pass;
            }
            Key::Alt('k') if cursor == Cursor::Prompt => {
                return self.up_from_prompt(now);
            }
            Key::Alt('j') if cursor != Cursor::Prompt => {
                if self.has_prompt() {
                    self.place(Cursor::Prompt, now);
                }
                return Outcome::done();
            }
            _ => {}
        }
        if cursor == Cursor::Prompt && self.prompt.mode == Mode::Insert {
            return self.insert_key(key, context, now);
        }
        if let Key::Ctrl('c') = key {
            if let Some(text) = &context.selection {
                return Outcome::one(Effect::Copy(text.clone()));
            }
            // In the prompt's normal mode, like Esc: nothing.
            if cursor != Cursor::Prompt && self.session().is_some_and(Session::running) {
                return Outcome::Handled(self.stop());
            }
            return Outcome::done();
        }
        if let Key::Enter { ctrl: true, .. } = key {
            return Outcome::Handled(self.send(context, true));
        }
        if let Key::Escape = key {
            return self.escape(cursor, now);
        }
        // `i`, `a`, `A` go to the prompt in insert mode from anywhere.
        if cursor != Cursor::Prompt
            && self.has_prompt()
            && matches!(&key, Key::Text(text) if matches!(text.as_str(), "i" | "a" | "A"))
        {
            self.place(Cursor::Prompt, now);
            if let Key::Text(text) = key {
                self.prompt.normal_key(&text);
            }
            if self.prompt.mode != Mode::Insert {
                self.prompt.insert_mode();
            }
            return Outcome::done();
        }
        match cursor {
            Cursor::Prompt => self.prompt_normal_key(key, context, now),
            Cursor::Harness(row) => self.harness_key(key, row, context, now),
            Cursor::Access { item, row } => self.access_key(key, item, row, now),
            Cursor::State => self.state_key(key),
            Cursor::Item(_) | Cursor::Choice { .. } => self.transcript_key(key, cursor, count, now),
        }
    }

    fn insert_key(&mut self, key: Key, context: &Context, now: Instant) -> Outcome {
        if self.prompt.marked().is_some() {
            match &key {
                Key::Enter { .. } => return Outcome::done(),
                // Wayland can report single-character IME commits as keys.
                Key::Text(_) => {}
                _ => {
                    self.prompt.cancel_composition();
                    return Outcome::done();
                }
            }
        }
        match key {
            Key::Text(text) => self.prompt.insert(&text),
            Key::Enter { shift: true, .. } => self.prompt.newline(),
            Key::Enter { ctrl, .. } => return Outcome::Handled(self.send(context, ctrl)),
            Key::Escape => self.prompt.normal_mode(),
            Key::Ctrl('c') => {
                if let Some(text) = &context.selection {
                    return Outcome::one(Effect::Copy(text.clone()));
                }
                self.prompt.normal_mode();
            }
            Key::Backspace => {
                if !self.prompt.backspace()
                    && self.prompt.is_empty()
                    && self.chip_is_removable()
                    && !self.chips(context).is_empty()
                {
                    self.drop_chip();
                }
            }
            Key::Ctrl('w') => self.prompt.delete_word(),
            Key::Ctrl('u') => self.prompt.delete_to_line_start(),
            Key::Left => self.prompt.left(),
            Key::Right => self.prompt.right(),
            Key::Up => {
                if !(self.prompt.is_empty() && self.recall_queued_prompt())
                    && !self.prompt.vertical(false)
                {
                    return self.up_from_prompt(now);
                }
            }
            Key::Down => {
                self.prompt.vertical(true);
            }
            Key::Home => self.prompt.set_caret(0),
            Key::End => self.prompt.set_caret(usize::MAX),
            _ => {}
        }
        Outcome::done()
    }

    fn prompt_normal_key(&mut self, key: Key, context: &Context, now: Instant) -> Outcome {
        let name = match &key {
            Key::Text(text) => text.as_str(),
            Key::Left => "left",
            Key::Right => "right",
            Key::Up => "up",
            Key::Down => "down",
            Key::Enter { .. } => return Outcome::Handled(self.send(context, false)),
            Key::Ctrl('w') => return Outcome::Pass,
            _ => return Outcome::Pass,
        };
        if name == "z" {
            return Outcome::one(Effect::FullWidth);
        }
        match self.prompt.normal_key(name) {
            Edit::Handled => Outcome::done(),
            Edit::Up => self.up_from_prompt(now),
            Edit::Ignored => self.pass_or_drop(name),
        }
    }

    /// Up out of the prompt: the newest item, or a waiting card.
    fn up_from_prompt(&mut self, now: Instant) -> Outcome {
        self.prompt.normal_mode();
        if let Some(card) = self.waiting_card() {
            self.place(Cursor::Item(card), now);
        } else if let Some(cursor) = self.state_cursor() {
            self.place(cursor, now);
        } else if let Some(last) = self.session().and_then(|s| s.items.len().checked_sub(1)) {
            self.place(Cursor::Item(last), now);
        }
        Outcome::done()
    }

    fn escape(&mut self, cursor: Cursor, now: Instant) -> Outcome {
        if self.grants_open && matches!(cursor, Cursor::Access { item: None, .. }) {
            self.close_grants(now);
            return Outcome::done();
        }
        match cursor {
            Cursor::Prompt | Cursor::Harness(_) => {}
            Cursor::State if !self.has_prompt() => {}
            Cursor::Item(index) if self.collapse(index) => {}
            _ => {
                if self.has_prompt() {
                    self.prompt.normal_mode();
                    self.place(Cursor::Prompt, now);
                }
            }
        }
        Outcome::done()
    }

    /// Collapse an expanded item; false when there was nothing to collapse.
    fn collapse(&mut self, index: usize) -> bool {
        let Some(session) = self.session_mut() else {
            return false;
        };
        let changed = match session.items.get_mut(index) {
            Some(Item::Tools(group)) if group.expanded => {
                group.expanded = false;
                true
            }
            Some(Item::Thought { expanded, .. }) if *expanded => {
                *expanded = false;
                true
            }
            _ => false,
        };
        if changed {
            session.touch(index);
        }
        changed
    }

    fn transcript_key(&mut self, key: Key, cursor: Cursor, count: usize, now: Instant) -> Outcome {
        let Some(session) = self.session() else {
            return Outcome::Pass;
        };
        let last = session.items.len().saturating_sub(1);
        let (item, choice) = match cursor {
            Cursor::Item(item) => (item, None),
            Cursor::Choice { item, row } => (item, Some(row)),
            _ => return Outcome::Pass,
        };
        let card = match session.items.get(item) {
            Some(Item::Permission(card)) if card.waiting() => Some(card.clone()),
            _ => None,
        };
        match &key {
            Key::Ctrl('d' | 'f') | Key::PageDown => {
                return Outcome::one(Effect::Page {
                    count: page_count_of(count),
                    down: true,
                    half: key == Key::Ctrl('d'),
                });
            }
            Key::Ctrl('u' | 'b') | Key::PageUp => {
                return Outcome::one(Effect::Page {
                    count: page_count_of(count),
                    down: false,
                    half: key == Key::Ctrl('u'),
                });
            }
            _ => {}
        }
        let name = match &key {
            Key::Text(text) => text.clone(),
            Key::Down => "j".into(),
            Key::Up => "k".into(),
            Key::Enter { .. } => "enter".into(),
            Key::Tab { shift } => return Outcome::one(Effect::FocusLink { back: *shift }),
            _ => return Outcome::Pass,
        };
        // The first-run access card: `j` or `Enter` steps into its rows.
        if choice.is_none()
            && matches!(session.items.get(item), Some(Item::Access))
            && matches!(name.as_str(), "j" | "enter")
        {
            self.place(
                Cursor::Access {
                    item: Some(item),
                    row: 0,
                },
                now,
            );
            return Outcome::done();
        }
        // A waiting card's own keys, once armed.
        if let Some(card) = &card {
            let options = card.options.len();
            match (name.as_str(), choice) {
                ("j", None) if options > 0 => {
                    self.place(Cursor::Choice { item, row: 0 }, now);
                    return Outcome::done();
                }
                ("j", Some(row)) if row + 1 < options => {
                    self.place(Cursor::Choice { item, row: row + 1 }, now);
                    return Outcome::done();
                }
                ("k", Some(0)) => {
                    self.place(Cursor::Item(item), now);
                    return Outcome::done();
                }
                ("k", Some(row)) => {
                    self.place(Cursor::Choice { item, row: row - 1 }, now);
                    return Outcome::done();
                }
                ("y" | "n", _) => {
                    let kind = if name == "y" {
                        PermissionKind::AllowOnce
                    } else {
                        PermissionKind::RejectOnce
                    };
                    if !self.armed(now) {
                        return Outcome::done();
                    }
                    let Some(option) = card.option(kind) else {
                        return Outcome::done();
                    };
                    return Outcome::Handled(self.answer(card.id, Some(option.id.clone()), now));
                }
                ("enter", Some(row)) => {
                    if !self.armed(now) {
                        return Outcome::done();
                    }
                    let option = card.options[row].id.clone();
                    return Outcome::Handled(self.answer(card.id, Some(option), now));
                }
                // On the header, Enter does nothing: the rows need a move.
                ("enter", None) => return Outcome::done(),
                _ => {}
            }
        }
        if let [digit @ b'0'..=b'9'] = name.as_bytes()
            && (*digit != b'0' || count != 0)
        {
            self.page_count = count
                .saturating_mul(10)
                .saturating_add(usize::from(digit - b'0'));
            return Outcome::done();
        }
        match name.as_str() {
            "j" => {
                if item >= last {
                    if self.has_prompt() {
                        self.place(Cursor::Prompt, now);
                    }
                } else {
                    self.place(Cursor::Item(item + 1), now);
                }
            }
            "k" => self.place(Cursor::Item(item.saturating_sub(1)), now),
            "G" => return Outcome::one(Effect::Latest),
            "g" => return Outcome::Pass,
            "h" => return Outcome::one(Effect::LeaveLeft),
            "z" => return Outcome::one(Effect::FullWidth),
            "u" => return Outcome::one(Effect::Undo),
            "enter" => {
                self.expand(item);
            }
            "y" => {
                if let Some(text) = self
                    .session()
                    .and_then(|s| s.items.get(item))
                    .and_then(copy_text)
                {
                    return Outcome::one(Effect::Copy(text));
                }
            }
            "o" => {
                if let Some(effect) = self
                    .session()
                    .and_then(|s| s.items.get(item))
                    .and_then(open_target)
                {
                    return Outcome::one(effect);
                }
            }
            other => return self.pass_or_drop(other),
        }
        Outcome::done()
    }

    /// `gg` and the `g` folder keys pass to the window as chords; the
    /// panel's `gg` is handled by [`Panel::first`].
    pub fn first(&mut self, now: Instant) {
        if self
            .session()
            .is_some_and(|session| !session.items.is_empty())
        {
            self.place(Cursor::Item(0), now);
        }
    }

    pub fn latest(&mut self, now: Instant) {
        if let Some(last) = self.session().and_then(|s| s.items.len().checked_sub(1)) {
            self.place(Cursor::Item(last), now);
        }
    }

    pub fn place_transcript_cursor(&mut self, index: usize, now: Instant) {
        if self.valid(Cursor::Item(index)) {
            // The page itself is moving the cursor. A count typed while that
            // finishes belongs to the next page key.
            let count = self.page_count;
            self.place(Cursor::Item(index), now);
            self.page_count = count;
        }
    }

    fn expand(&mut self, index: usize) {
        let Some(session) = self.session_mut() else {
            return;
        };
        match session.items.get_mut(index) {
            Some(Item::Tools(group)) => group.expanded = !group.expanded,
            Some(Item::Thought { expanded, .. }) => *expanded = !*expanded,
            _ => return,
        }
        session.touch(index);
    }

    fn answer(&mut self, id: PermissionId, option: Option<OptionId>, now: Instant) -> Vec<Effect> {
        // The waiting card with that ID (as `mark_answered` finds it), so an
        // old answered card with the same ID never names the decision.
        let decision = self.session().and_then(|session| {
            session.items.iter().rev().find_map(|item| match item {
                Item::Permission(card) if card.id == id && card.waiting() => card
                    .options
                    .iter()
                    .find(|choice| Some(&choice.id) == option.as_ref())
                    // What was decided, in the past tense: the harness's
                    // option label reads like a button once answered.
                    .map(|choice| CardOutcome::Chosen {
                        kind: choice.kind,
                        label: match choice.kind {
                            PermissionKind::AllowOnce => "Allowed once".to_owned(),
                            PermissionKind::AllowAlways => "Always allowed".to_owned(),
                            PermissionKind::RejectOnce => "Denied".to_owned(),
                            PermissionKind::RejectAlways => "Always denied".to_owned(),
                            PermissionKind::Other => choice.name.clone(),
                        },
                    }),
                _ => None,
            })
        });
        if let Some(session) = self.session_mut() {
            session.mark_answered(id, decision.unwrap_or(CardOutcome::Cancelled));
        }
        // On to the next waiting card, else the prompt.
        match self.waiting_card() {
            Some(next) => self.place(Cursor::Item(next), now),
            None if self.has_prompt() => self.place(Cursor::Prompt, now),
            None => {}
        }
        vec![Effect::Answer { id, option }]
    }

    fn access_key(&mut self, key: Key, item: Option<usize>, row: usize, now: Instant) -> Outcome {
        let rows = ACCESS_ROWS.len();
        match key {
            Key::Text(text) if text == "j" => {
                let items = self.session().map_or(0, |session| session.items.len());
                if row + 1 < rows {
                    self.place(Cursor::Access { item, row: row + 1 }, now);
                } else if let Some(index) = item {
                    // Past the last row: on to the next item, or the prompt.
                    if index + 1 < items {
                        self.place(Cursor::Item(index + 1), now);
                    } else if self.has_prompt() {
                        self.place(Cursor::Prompt, now);
                    }
                }
            }
            Key::Down => return self.access_key(Key::Text("j".into()), item, row, now),
            Key::Text(text) if text == "k" => {
                if row > 0 {
                    self.place(Cursor::Access { item, row: row - 1 }, now);
                } else if let Some(index) = item {
                    // Above the first row: back to the card itself.
                    self.place(Cursor::Item(index), now);
                }
            }
            Key::Up => return self.access_key(Key::Text("k".into()), item, row, now),
            Key::Enter { .. } => return Outcome::one(Effect::Grant(ACCESS_ROWS[row])),
            Key::Text(text) if text == "h" => return Outcome::one(Effect::LeaveLeft),
            Key::Text(text) => return self.pass_or_drop(&text),
            _ => return Outcome::Pass,
        }
        Outcome::done()
    }

    fn state_key(&mut self, key: Key) -> Outcome {
        let Some(session) = self.session() else {
            return Outcome::Pass;
        };
        let text = match &key {
            Key::Text(text) => text.as_str(),
            Key::Enter { .. } => "enter",
            _ => return Outcome::Pass,
        };
        match (&session.state, text) {
            // The card's own text to copy: an install or sign-in command,
            // or the stderr tail. The view knows which.
            (_, "y") => Outcome::one(Effect::CopyState),
            (HostState::Stopped { .. } | HostState::NotStarted, "enter") => {
                Outcome::one(Effect::ToggleStderr)
            }
            (HostState::NotInstalled { .. } | HostState::Failed(_), "enter") => {
                Outcome::one(Effect::ChooseAnother)
            }
            (_, "r") if session.state.can_retry() => Outcome::one(Effect::Start),
            (_, "j") if self.has_prompt() => {
                self.cursor = Some(Cursor::Prompt);
                Outcome::done()
            }
            (_, "h") => Outcome::one(Effect::LeaveLeft),
            (_, other) => self.pass_or_drop(other),
        }
    }

    fn harness_key(&mut self, key: Key, row: usize, context: &Context, now: Instant) -> Outcome {
        let rows = context.harnesses + 1; // and Custom…
        match key {
            Key::Text(text) if text == "j" => {
                self.place(Cursor::Harness((row + 1).min(rows - 1)), now)
            }
            Key::Down => self.place(Cursor::Harness((row + 1).min(rows - 1)), now),
            Key::Text(text) if text == "k" => {
                self.place(Cursor::Harness(row.saturating_sub(1)), now)
            }
            Key::Up => self.place(Cursor::Harness(row.saturating_sub(1)), now),
            Key::Enter { .. } if row + 1 == rows => {
                return Outcome::one(Effect::OpenHarnessSettings);
            }
            Key::Enter { .. } => return Outcome::one(Effect::ChooseHarness(row)),
            Key::Text(text) if text == "h" => return Outcome::one(Effect::LeaveLeft),
            Key::Text(text) => return self.pass_or_drop(&text),
            _ => return Outcome::Pass,
        }
        Outcome::done()
    }

    /// Keys the panel doesn't use: the window's own (leader, `:`, `g`,
    /// counts) pass; mail keys are dropped.
    fn pass_or_drop(&self, name: &str) -> Outcome {
        const MAIL: &[&str] = &[
            "e", "#", "!", "m", "l", "r", "R", "f", "s", "b", "B", "M", "/", "n", "N", "x", "V",
            "v", "c", "S", "w", "I",
        ];
        if MAIL.contains(&name) {
            Outcome::Dropped
        } else {
            Outcome::Pass
        }
    }

    /// The account's session ended or a new one starts: a divider, and the
    /// old transcript stays above it.
    pub fn begin_session(&mut self, mut session: Session, now: Instant) {
        if let Some(index) = self
            .sessions
            .iter()
            .position(|old| old.account == session.account)
        {
            let mut old = self.sessions.remove(index);
            // The old harness's requests die with it. Its permission IDs
            // restart in the new host, so a card carried over still
            // answerable could approve the new session's request.
            old.cancel_waiting_cards();
            let mut items = old.items;
            if !items.is_empty() {
                items.push(Item::Notice(Notice::NewSession));
            }
            items.append(&mut session.items);
            session.items = items;
            session.queue = old.queue;
            session.ever_ready = old.ever_ready;
            // Redraw the carried transcript: its cancelled cards must not
            // keep the waiting cards' click handlers from the old draw.
            session.touch(0);
        }
        self.sessions.push(session);
        // A session that starts while the harness list (or nothing) has the
        // cursor gives the keyboard to its state card if it has one (not
        // installed, can't start), else to the prompt.
        if self.open && matches!(self.cursor, None | Some(Cursor::Harness(_))) {
            match self.state_cursor() {
                Some(card) => {
                    self.prompt.normal_mode();
                    self.place(card, now);
                }
                None => {
                    self.prompt.insert_mode();
                    self.place(Cursor::Prompt, now);
                }
            }
        }
    }
}

/// What `y` copies from an item, as plain text.
fn copy_text(item: &Item) -> Option<String> {
    match item {
        Item::User { text, .. } | Item::Agent { text, .. } | Item::Thought { text, .. } => {
            Some(text.clone())
        }
        Item::Tools(group) => Some(
            group
                .calls
                .iter()
                .map(|line| {
                    let output = line.output();
                    if output.is_empty() {
                        line.call.title.clone()
                    } else {
                        format!("{}\n{output}", line.call.title)
                    }
                })
                .collect::<Vec<_>>()
                .join("\n\n"),
        ),
        Item::Plan(entries) => Some(
            entries
                .iter()
                .map(|entry| entry.content.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        // `y` never copies a card.
        Item::Permission(_) | Item::Notice(_) | Item::Access => None,
    }
}

/// What `o` opens from an item whose verified Fell calls agree on a target.
fn open_target(item: &Item) -> Option<Effect> {
    let Item::Tools(group) = item else {
        return None;
    };
    // Navigation uses the original ID, which must agree with its display text.
    let visible_id = |id: &str| display_safe(id, false) == id;
    let mut targets = group.calls.iter().map(|line| {
        if !line.verified_fell {
            return None;
        }
        let input = line.call.raw_input.as_ref()?;
        if let Some(draft) = input.get("draft_id").and_then(|id| id.as_str()) {
            return visible_id(draft).then(|| Effect::OpenDraft(draft.to_owned()));
        }
        input
            .get("thread_id")
            .and_then(|id| id.as_str())
            .filter(|id| visible_id(id))
            .map(|thread| Effect::OpenThread(thread.to_owned()))
    });
    let target = targets.next()??;
    targets
        .all(|other| other.as_ref() == Some(&target))
        .then_some(target)
}

#[cfg(test)]
mod tests;
