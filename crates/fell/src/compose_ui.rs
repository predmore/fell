//! Compose window. The buffer is plain markdown. Styling is a view of that
//! text, through the same document model the conversation renderer uses.

mod body_list;
mod identity;
mod recipient_rows;
mod recipients;
mod registers;
pub(crate) use recipients::RecipientStore;

use std::collections::{HashMap, HashSet};
use std::net::Ipv6Addr;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fell_core::compose::{
    BlockBody, DraftFrame, DraftHub, DraftSaveStatus, HunkKind, SaveReceipt, SendLock, Snapshot,
    StyleKind, StyleSpan, StyledDoc, html_to_doc, line_styles, markdown_to_doc,
};
use fell_core::{
    AccountId, Draft, MailBackend,
    compose::{AttachmentView, FileStamp},
};
use fell_render::ReaderText;
use gpui::{
    Context, FocusHandle, FontWeight, KeyDownEvent, Pixels, RenderImage, SharedString,
    StatefulInteractiveElement, Window, deferred, div, img, prelude::*, px, rems, rgb,
};
use image::Frame;
use smallvec::SmallVec;

use crate::confirmation_from_ui;
use crate::elevation;
use crate::mailbox::AccountConfigError;
use crate::motion::{self, Glide, Motion, OpacityFade, Transition};
use crate::present::display_safe;
use crate::reply_check::{ReplyCheck, ReplyChecks};
use crate::ui_scale::space;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ThemeKind {
    Dark,
    Light,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Palette {
    bg: u32,
    fg: u32,
    dim: u32,
    /// Quieter text that still reads at AA on the page and panel: where a
    /// link goes, beside its label.
    muted: u32,
    marker: u32,
    accent: u32,
    caret: u32,
    code: u32,
    selection: u32,
    error: u32,
    warning: u32,
    panel: u32,
    rule: u32,
    input_border: u32,
    hunk: u32,
    /// The focused agent edit: a stronger tint than the others.
    hunk_focus: u32,
    signature: bool,
}

impl Palette {
    fn strong(self) -> FontWeight {
        FontWeight(if self.signature { 600. } else { 700. })
    }
}

fn palette(kind: ThemeKind) -> Palette {
    let input_border = crate::theme::builtin_for_compose(kind == ThemeKind::Dark).input_border;
    match kind {
        ThemeKind::Dark => Palette {
            bg: 0x1c1b19,
            fg: 0xf4f0ea,
            dim: 0xe7e2db,
            muted: 0x9a938c,
            marker: 0x8d8680,
            accent: 0x7aa2f7,
            caret: 0xffffff,
            code: 0x3a3834,
            selection: 0x2a3344,
            error: 0xf7768e,
            warning: 0xe0af68,
            panel: 0x242320,
            rule: 0x6e675f,
            input_border,
            hunk: 0x243044,
            hunk_focus: 0x2e3f5c,
            signature: false,
        },
        ThemeKind::Light => Palette {
            bg: 0xf7f5f2,
            fg: 0x1c1b19,
            dim: 0x3a3632,
            muted: 0x655e57,
            marker: 0x6e675f,
            accent: 0x1d4f91,
            caret: 0x111111,
            code: 0xe4ddd4,
            selection: 0xd9e2f2,
            error: 0x9f1239,
            warning: 0x79530f,
            panel: 0xfffdfb,
            rule: 0x8f877e,
            input_border,
            hunk: 0xe7eef8,
            hunk_focus: 0xd3e0f2,
            signature: false,
        },
    }
}

/// Compose colors from the Omarchy theme the inbox is using, so the editor
/// matches it. Tinted rows keep AA text on them.
fn palette_from_theme(theme: &crate::theme::Theme) -> Palette {
    use crate::theme::{MARK_CONTRAST, TEXT_CONTRAST, ensure_all, mix};
    let bg = theme.background;
    let panel = theme.surface;
    let code = mix(bg, theme.foreground, 0.10);
    let hunk = mix(bg, theme.accent, 0.16);
    let hunk_focus = mix(bg, theme.accent, 0.28);
    let fg = ensure_all(
        theme.foreground,
        &[bg, panel, code, hunk, hunk_focus],
        TEXT_CONTRAST,
    );
    Palette {
        bg,
        fg,
        dim: ensure_all(
            theme.dimmed,
            &[bg, panel, code, hunk, hunk_focus],
            TEXT_CONTRAST,
        ),
        muted: ensure_all(theme.dimmed, &[bg, panel, code], TEXT_CONTRAST),
        marker: ensure_all(
            mix(theme.dimmed, bg, 0.2),
            &[bg, code, hunk, hunk_focus],
            MARK_CONTRAST,
        ),
        accent: ensure_all(theme.accent, &[bg, panel, hunk, hunk_focus], TEXT_CONTRAST),
        caret: fg,
        code,
        selection: theme.selection,
        error: ensure_all(theme.error, &[bg, panel], TEXT_CONTRAST),
        warning: ensure_all(theme.star, &[bg, panel], TEXT_CONTRAST),
        panel,
        rule: theme.border,
        input_border: theme.input_border,
        hunk,
        hunk_focus,
        signature: false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    Insert,
    Visual,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    To,
    Cc,
    Bcc,
    Subject,
    Body,
}

impl Field {
    fn recipient_index(self) -> Option<usize> {
        match self {
            Self::To => Some(0),
            Self::Cc => Some(1),
            Self::Bcc => Some(2),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SendPanel {
    Summary,
    Details,
    ConfirmUnlock,
}

struct Editor {
    lines: Vec<String>,
    row: usize,
    col: usize,
    mode: Mode,
    /// A header field takes the typing, so the body draws no caret.
    caret_hidden: bool,
    anchor: Option<(usize, usize)>,
    visual_line: bool,
    preferred: usize,
    count: usize,
}

impl Editor {
    /// After the text under the editor changed, put the cursor back on the
    /// line it was on: the same row if that row still holds `line`, else the
    /// one row that does. False when there is no such single row.
    fn follow_line(&mut self, line: &str) -> bool {
        if self.lines.get(self.row).is_some_and(|row| row == line) {
            return true;
        }
        let mut matches = self
            .lines
            .iter()
            .enumerate()
            .filter(|(_, row)| row.as_str() == line);
        match (matches.next(), matches.next()) {
            (Some((row, _)), None) => {
                self.row = row;
                self.clamp();
                true
            }
            _ => false,
        }
    }

    fn from_body(body: &str) -> Self {
        let source = body.strip_suffix('\n').unwrap_or(body);
        let lines: Vec<String> = if source.is_empty() {
            vec![String::new()]
        } else {
            source.split('\n').map(str::to_string).collect()
        };
        let row = if source.starts_with("```")
            && markdown_to_doc(source)
                .blocks
                .first()
                .is_some_and(|block| matches!(block.body, BlockBody::Verbatim { .. }))
        {
            1
        } else {
            lines
                .iter()
                .position(|line| line.contains("Ship the"))
                .unwrap_or(0)
        };
        let col = 0;
        Self {
            row,
            col,
            lines,
            mode: Mode::Normal,
            caret_hidden: false,
            anchor: None,
            visual_line: false,
            preferred: 0,
            count: 0,
        }
    }

    /// The cursor after the last written text, or at the top of an empty
    /// body.
    fn cursor_to_end_of_text(&mut self, signature_lines: usize) {
        let text = &self.lines[..self.lines.len().saturating_sub(signature_lines)];
        match text.iter().rposition(|line| !line.trim().is_empty()) {
            Some(mut row) => {
                if self.lines[row].starts_with("```")
                    && markdown_to_doc(&self.lines[..=row].join("\n"))
                        .blocks
                        .last()
                        .is_some_and(|block| matches!(block.body, BlockBody::Verbatim { .. }))
                {
                    // Start inside the text, before the closing fence.
                    row -= 1;
                }
                self.row = row;
                self.col = self.lines[row].chars().count();
            }
            None => {
                self.row = 0;
                self.col = 0;
            }
        }
        self.preferred = self.col;
        self.clamp();
    }

    fn text(&self) -> String {
        let mut text = self.lines.join("\n");
        text.push('\n');
        text
    }

    fn matches_body(&self, body: &str) -> bool {
        body.strip_suffix('\n')
            .unwrap_or(body)
            .split('\n')
            .eq(self.lines.iter().map(String::as_str))
    }

    fn clamp(&mut self) {
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.row = self.row.min(self.lines.len() - 1);
        let len = self.lines[self.row].chars().count();
        self.col = self.col.min(len);
    }

    fn take_count(&mut self) -> usize {
        let count = self.count.max(1);
        self.count = 0;
        count
    }

    /// Insert whole lines below the cursor's line, or above it, and put the
    /// cursor at the start of the first.
    fn insert_lines(&mut self, text: &str, below: bool) {
        self.clamp();
        let at = self.row + usize::from(below);
        let lines = text.split('\n').map(str::to_string);
        self.lines.splice(at..at, lines);
        self.row = at;
        self.col = 0;
        self.preferred = 0;
    }

    /// Insert `text`, which may span lines, at the cursor. The cursor ends
    /// after it.
    fn insert_text(&mut self, text: &str) {
        self.clamp();
        let line = std::mem::take(&mut self.lines[self.row]);
        let (before, after) = line.split_at(byte_index(&line, self.col));
        let mut pieces: Vec<String> = text.split('\n').map(str::to_string).collect();
        let added = pieces.len() - 1;
        let last = pieces.last_mut().expect("split yields a piece");
        let col = last.chars().count() + if added == 0 { self.col } else { 0 };
        last.push_str(after);
        pieces[0].insert_str(0, before);
        self.lines.splice(self.row..=self.row, pieces);
        self.row += added;
        self.col = col;
        self.preferred = col;
    }
}

/// Where a paste reads from. Only the clipboard's `Rich` paste converts
/// another app's HTML; the primary selection is always plain text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Paste {
    Rich,
    Plain,
    Primary,
}

impl Paste {
    fn from_key(key: &str, modifiers: &gpui::Modifiers) -> Option<Self> {
        let gpui::Modifiers {
            control,
            shift,
            alt,
            platform,
            ..
        } = *modifiers;
        match key {
            "v" if control && !alt && !platform => {
                Some(if shift { Self::Plain } else { Self::Rich })
            }
            "insert" if shift && !control && !alt && !platform => Some(Self::Rich),
            _ => None,
        }
    }

    /// What the clipboard or primary selection holds: its plain text, for
    /// the clipboard any HTML another app offered beside it, and whether it
    /// holds an image.
    fn read(self, cx: &gpui::App) -> (Option<String>, Option<String>, bool) {
        let item = match self {
            Self::Primary => cx.read_from_primary(),
            Self::Rich | Self::Plain => cx.read_from_clipboard(),
        };
        let image = item.as_ref().is_some_and(|item| {
            item.entries()
                .iter()
                .any(|entry| matches!(entry, gpui::ClipboardEntry::Image(_)))
        });
        let plain = item.and_then(|item| item.text());
        // A plain paste needs the HTML only to tell markup offered as text
        // from real text.
        let html = match self {
            Self::Primary => None,
            Self::Plain
                if !plain
                    .as_deref()
                    .is_some_and(|text| text.trim_start().starts_with('<')) =>
            {
                None
            }
            Self::Rich | Self::Plain => {
                crate::platform::read_html_from_clipboard(fell_core::compose::PASTE_HTML_LIMIT)
            }
        };
        let image = image || html.as_deref().is_some_and(|html| html.contains("<img"));
        (plain, html, image)
    }
}

/// Where a paste goes in the body. `p` and `P` put whole lines below or
/// above the cursor's line when the text ends in a line break, as in Vim;
/// every other paste goes in at the caret.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Put {
    Caret,
    After,
    Before,
}

/// HTML up to this size converts on the key frame (a few ms); a larger
/// paste converts in the background and lands when it is ready.
const PASTE_INLINE_HTML: usize = 64 * 1024;

/// Why a paste did not go in: the draft moved under the cursor.
const STALE_PASTE: &str = "the draft changed; paste not applied";

/// Whether pasted Markdown begins with a block that needs its own line.
fn starts_block(text: &str) -> bool {
    text.lines().next().is_some_and(block_line)
}

/// Whether pasted Markdown ends inside a block that would take in text
/// typed after it.
fn ends_block(text: &str) -> bool {
    text.lines().next_back().is_some_and(block_line)
}

fn block_line(line: &str) -> bool {
    fell_core::compose::is_heading(line)
        || line.starts_with('>')
        || line.starts_with("```")
        || fell_core::compose::list_marker(line).is_some()
}

/// The most a counted put (`3p`) inserts.
const PASTE_MAX_BYTES: usize = 4 << 20;

/// A paste as a header field takes it: one line. A pasted address list
/// keeps one recipient per copied line.
fn header_paste(field: Field, text: &str) -> Option<String> {
    let separator = if field.recipient_index().is_some() {
        ", "
    } else {
        " "
    };
    let line = text
        .split(['\n', '\t'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(separator);
    (!line.is_empty()).then_some(line)
}

/// The quote panel's height and opacity easing between `from` and `to`
/// (0 shut, 1 open). A toggle mid-way starts from where it is drawn.
#[derive(Clone, Copy, Debug)]
struct QuoteReveal {
    from: f32,
    to: f32,
    /// The content's opacity when the toggle came, so a reversal fades on
    /// from what was drawn.
    from_opacity: f32,
    duration: Duration,
    transition: Transition,
    /// Opening a quote that has not been laid out yet: it holds at `from`
    /// until a frame has measured it.
    waiting: bool,
    /// A tall panel eases on the gentler quadratic curve.
    gentle: bool,
}

impl QuoteReveal {
    fn running(self, now: Instant) -> bool {
        self.waiting || self.transition.running(now)
    }

    /// The panel's share of its natural height, eased out.
    fn fraction(self, now: Instant) -> f32 {
        if self.waiting {
            return self.from;
        }
        let t = self.transition.linear(now);
        let eased = if self.gentle {
            motion::ease_out_quad(t)
        } else {
            motion::ease_out(t)
        };
        motion::lerp(self.from, self.to, eased)
    }

    /// The content's opacity: it rises with the height, and leaving fades
    /// on the gentler exit curve.
    fn opacity(self, now: Instant) -> f32 {
        if self.waiting {
            return self.from_opacity;
        }
        if self.to > self.from {
            let open = (self.fraction(now) - self.from) / (self.to - self.from);
            return motion::lerp(self.from_opacity, 1., open);
        }
        self.from_opacity * motion::fade_out(self.transition.linear(now))
    }
}

/// Tab or Enter on a header field: the next field. Leaving Subject, the
/// typing carries on in the body in insert mode, as it did in the field, so
/// the next keys are text and not commands.
fn leave_header(field: Field, editor: &mut Editor) -> Field {
    let next = match field {
        Field::To => Field::Cc,
        Field::Cc => Field::Bcc,
        Field::Bcc => Field::Subject,
        Field::Subject | Field::Body => Field::Body,
    };
    if next == Field::Body {
        editor.mode = Mode::Insert;
        editor.anchor = None;
        editor.clamp();
    }
    next
}

struct RecipientError {
    message: SharedString,
    /// The saved addresses against which the rejected edit was made.
    saved: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LeaderGroup {
    Root,
    Compose,
    Mail,
    Agent,
    Help,
}

impl LeaderGroup {
    const GROUPS: &'static [(&'static str, &'static str, Self)] = &[
        ("m", "mail", Self::Mail),
        ("c", "compose", Self::Compose),
        ("a", "agent", Self::Agent),
        ("?", "help", Self::Help),
    ];

    fn actions(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Root => &[],
            Self::Mail => &[
                ("d", "discard"),
                ("s", "send"),
                ("p", "preview"),
                ("r", "raw"),
                ("q", "quote"),
                ("t", "theme"),
            ],
            Self::Compose => &[("f", "from"), ("p", "paste"), ("P", "paste plain")],
            Self::Agent => &[("p", "agent panel"), ("k", "keep"), ("x", "reject")],
            Self::Help => &[("l", "diagnostic log")],
        }
    }

    fn prefix(self, keymap: &crate::keymap::Keymap) -> String {
        let leader = crate::keymap::binding_key_label(crate::keymap::KeyId::Leader, keymap);
        match Self::GROUPS.iter().find(|entry| entry.2 == self) {
            Some((key, _, _)) => format!("{leader} {key}"),
            None => leader,
        }
    }

    fn action(self, key: &str) -> Option<&'static str> {
        self.actions()
            .iter()
            .find_map(|&(binding, action)| (key == binding).then_some(action))
    }
}

pub(crate) fn leader_bindings(
    keymap: &crate::keymap::Keymap,
) -> impl Iterator<Item = (&'static str, String)> {
    LeaderGroup::GROUPS.iter().flat_map(move |&(_, _, group)| {
        let prefix = group.prefix(keymap);
        group
            .actions()
            .iter()
            .map(move |&(key, action)| (action, format!("{prefix} {key}")))
    })
}

pub struct ComposeView {
    keymap: crate::keymap::Keymap,
    hub: Arc<DraftHub>,
    draft_id: SharedString,
    folder: PathBuf,
    editor: Editor,
    applied_revision: u64,
    painted_frame: std::rc::Rc<std::cell::RefCell<Option<DraftFrame>>>,
    field: Field,
    field_focus: FieldFocus,
    to_line: String,
    cc_line: String,
    bcc_line: String,
    subject_line: String,
    recipients: recipients::Completion,
    recipient_errors: [Option<RecipientError>; 3],
    recipient_selection: Option<Range<usize>>,
    recipient_heights: [recipient_rows::RowHeight; 3],
    body_list: body_list::BodyList,
    frames: Option<crate::frame_log::SharedFrameLog>,
    theme: ThemeKind,
    /// The Omarchy theme this window follows, live. `None` uses the
    /// built-in palette for `theme`.
    look: Option<crate::theme::Theme>,
    ui_px: f32,
    raw: bool,
    preview: bool,
    quote_open: bool,
    quote_capped: bool,
    quote_scroll: gpui::ScrollHandle,
    quote_glide: Option<Glide>,
    /// The quote panel easing open or shut; input never waits for it.
    quote_reveal: Option<QuoteReveal>,
    /// The open panel's natural height, measured as it paints, so a reveal
    /// knows how far to grow.
    quote_height: std::rc::Rc<std::cell::Cell<f32>>,
    /// How far open the quote panel was last drawn, so a toggle mid-way
    /// reverses from what is on screen.
    quote_drawn: std::cell::Cell<f32>,
    /// The content's opacity last drawn, for the same reason.
    quote_drawn_opacity: std::cell::Cell<f32>,
    /// Motion time for the quote reveal: a late frame moves it at most
    /// [`motion::MAX_STEP`], so it never lands most of the way in one step.
    quote_clock: motion::Clock,
    /// Counts pastes, so a background conversion lands only while it is
    /// still the latest paste, in the same draft and field.
    paste_generation: u64,
    registers: registers::Registers,
    /// The background paste still converting, if any.
    paste_pending: Option<u64>,
    focus: FocusHandle,
    leader: Option<LeaderGroup>,
    which_timer: Option<gpui::Task<()>>,
    which_visible: bool,
    which_arrival: Option<Transition>,
    which_exit: Option<(LeaderGroup, Transition, f32)>,
    palette: Option<String>,
    palette_arrival: Option<OpacityFade>,
    palette_exit: Option<(String, OpacityFade)>,
    palette_drawn_opacity: f32,
    from_picker: Option<identity::Picker>,
    identity_display: identity::Display,
    status: SharedString,
    sent: bool,
    /// The draft whose send is talking to the server. Another send of it
    /// waits. The window may have moved to another draft meanwhile.
    sending: Option<String>,
    flush_pending: bool,
    flush_gen: u64,
    draft_save: Option<(u64, DraftSaveStatus, Option<Transition>)>,
    draft_save_exit: Option<Transition>,
    announced_shown: Option<SharedString>,
    motion: Motion,
    /// `:q` asked to close this window. The next frame removes it.
    closing: bool,
    discarding: bool,
    /// Close once a send went out, so the person is back in the inbox and
    /// the sent draft does not linger. The demo window stays, showing sent.
    close_on_send: bool,
    /// `]` or `[` was pressed; `h` then jumps to the next or previous edit.
    bracket: Option<char>,
    /// The agent edit that the bar describes and keep, reject act on.
    focused_hunk: Option<u64>,
    /// The arrival notice clears as soon as the person uses the keyboard.
    agent_edit_notice: Option<SharedString>,
    /// The person moved between edits; arrivals then leave focus alone.
    focus_by_user: bool,
    /// The person pressed a key in this window; until then the cursor
    /// follows the focused edit as it does on opening.
    touched: bool,
    /// Agent edits already announced, so an arrival can be named.
    known_hunks: Vec<u64>,
    /// Send was tried: a missing recipient now says it blocks send.
    send_tried: bool,
    send_feedback: SendFeedbackState,
    send_check: Option<gpui::Task<()>>,
    send_panel: SendPanel,
    send_detail_scroll: gpui::ScrollHandle,
}

impl ComposeView {
    pub fn new(
        hub: Arc<DraftHub>,
        draft_id: impl Into<String>,
        folder: PathBuf,
        cx: &mut Context<Self>,
    ) -> Self {
        let draft_id = draft_id.into();
        let snap = hub
            .with_session(&draft_id, |session| session.snapshot())
            .unwrap_or_else(|| empty_snapshot(&draft_id));
        let editor = Editor::from_body(&snap.body);
        cx.default_global::<SendAttempts>();
        cx.default_global::<ReplyChecks>();
        cx.observe_global::<ReplyChecks>(|_, cx| cx.notify())
            .detach();
        cx.observe_global::<SendAttempts>(|this, cx| {
            this.send_feedback.invalidate_readiness();
            cx.notify();
        })
        .detach();
        // A closed window no longer counts as showing its draft.
        cx.on_release(|this: &mut Self, cx| {
            this.hub.note_hidden(this.draft_id.as_ref());
            if !this.closing {
                crate::view::compose_draft_closing(this.draft_id.as_ref(), cx);
            }
        })
        .detach();
        let mut view = Self {
            hub,
            draft_id: draft_id.into(),
            folder,
            editor,
            applied_revision: snap.revision,
            painted_frame: Default::default(),
            field: Field::Body,
            field_focus: FieldFocus::default(),
            to_line: join_addrs(&snap.to),
            cc_line: join_addrs(&snap.cc),
            bcc_line: join_addrs(&snap.bcc),
            subject_line: snap.subject,
            recipients: recipients::Completion::default(),
            recipient_errors: Default::default(),
            recipient_selection: None,
            recipient_heights: Default::default(),
            body_list: body_list::BodyList::default(),
            frames: crate::frame_log::FrameLog::from_env(),
            theme: ThemeKind::Dark,
            look: None,
            ui_px: 16.,
            raw: false,
            preview: false,
            quote_open: false,
            quote_capped: false,
            quote_scroll: gpui::ScrollHandle::new(),
            quote_glide: None,
            quote_reveal: None,
            quote_height: std::rc::Rc::default(),
            quote_drawn: std::cell::Cell::new(0.),
            quote_drawn_opacity: std::cell::Cell::new(0.),
            quote_clock: motion::Clock::default(),
            paste_generation: 0,
            registers: registers::Registers::default(),
            paste_pending: None,
            focus: cx.focus_handle(),
            leader: None,
            keymap: crate::keymap::Keymap::default(),
            which_timer: None,
            which_visible: false,
            which_arrival: None,
            which_exit: None,
            palette: None,
            palette_arrival: None,
            palette_exit: None,
            palette_drawn_opacity: 0.,
            from_picker: None,
            identity_display: identity::Display::default(),
            status: "".into(),
            sent: false,
            sending: None,
            flush_pending: false,
            flush_gen: 0,
            draft_save: None,
            draft_save_exit: None,
            announced_shown: None,
            motion: Motion::from_env(),
            closing: false,
            discarding: false,
            close_on_send: false,
            bracket: None,
            focused_hunk: None,
            agent_edit_notice: None,
            focus_by_user: false,
            touched: false,
            known_hunks: Vec::new(),
            send_tried: false,
            send_feedback: SendFeedbackState::default(),
            send_check: None,
            send_panel: SendPanel::Summary,
            send_detail_scroll: gpui::ScrollHandle::new(),
        };
        view.refresh_send_availability(cx);
        view
    }

    /// Check the small local account file while this draft is open. Polling
    /// also sees file replacements, permission changes, and a newly created
    /// config directory. An attempted send reads it again independently.
    fn refresh_send_availability(&mut self, cx: &mut Context<Self>) {
        let Some(account) = self.hub.with_session(self.draft_id.as_ref(), |session| {
            session.account_id().clone()
        }) else {
            return;
        };
        // Replacing the task on activation or a draft switch drops any
        // outstanding result before it can repaint the window.
        self.send_check = Some(cx.spawn(async move |this, cx| {
            if fell_core::is_demo_account(&account) {
                return;
            }
            loop {
                let Ok(generation) = this.update(cx, |this, _| this.send_feedback.generation)
                else {
                    break;
                };
                let account = account.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move { crate::mailbox::send_account_config(&account) })
                    .await;
                if this
                    .update(cx, |this, cx| {
                        let changed = this
                            .hub
                            .with_session(this.draft_id.as_ref(), |session| {
                                this.send_feedback
                                    .update_account_config(session, generation, result)
                            })
                            .unwrap_or(false);
                        if changed {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
            }
        }));
    }

    pub fn watch_live(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let Ok(Some((id, account, revision, receipt, store))) =
                    this.update(cx, |this, cx| {
                        let id = this.draft_id.clone();
                        if matches!(this.field, Field::Subject | Field::Body)
                            || fell_core::compose::parse_address_line(this.header_text()).is_ok()
                        {
                            this.hub.poll_server_draft(id.as_ref(), now_ms());
                        }
                        let (account, revision, receipt) =
                            this.hub.with_session(id.as_ref(), |session| {
                                Some((
                                    session.account_id().clone(),
                                    session.revision(),
                                    session.save_receipt()?,
                                ))
                            })??;
                        if this.draft_save.is_some_and(|(saved, status, _)| {
                            saved == revision && status.warning().is_none()
                        }) {
                            return None;
                        }
                        let store = cx
                            .try_global::<RecipientStore>()
                            .and_then(|store| store.0.get(&account).cloned());
                        Some((id, account, revision, receipt, store))
                    })
                else {
                    if this.upgrade().is_none() {
                        break;
                    }
                    continue;
                };
                let status = match receipt {
                    SaveReceipt::Local => Some(DraftSaveStatus::Local),
                    SaveReceipt::Pending => None,
                    SaveReceipt::ServerFailed => Some(DraftSaveStatus::ServerFailed),
                    SaveReceipt::Server(digest) => {
                        let Some(store) = store else { continue };
                        let draft = id.clone();
                        store
                            .call_background(move |store| {
                                store.server_draft_save_status(&account, draft.as_ref(), &digest)
                            })
                            .await
                            .ok()
                            .and_then(Result::ok)
                            .flatten()
                    }
                };
                if let Some(status) = status {
                    let _ = this.update(cx, |this, cx| {
                        if this.draft_id == id
                            && this
                                .hub
                                .with_session(id.as_ref(), |session| session.revision())
                                == Some(revision)
                            && !this.draft_save.is_some_and(|(saved, previous, _)| {
                                (saved, previous) == (revision, status)
                            })
                        {
                            let fade = this.motion.start(motion::FADE, Instant::now());
                            this.draft_save = Some((revision, status, fade));
                            this.draft_save_exit = None;
                            cx.notify();
                        }
                    });
                }
            }
        })
        .detach();
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() && !this.closing {
                crate::view::compose_draft_shown(&this.draft_id, cx);
                this.refresh_send_availability(cx);
            }
        })
        .detach();
        // An async channel: waiting for the hub holds no thread, and once
        // the window is gone the next change drops this subscription.
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
        self.hub
            .subscribe_with(move || tx.unbounded_send(()).is_ok());
        cx.spawn(async move |this, cx| {
            while futures::StreamExt::next(&mut rx).await.is_some() {
                // Several changes may have queued; one repaint covers them.
                while rx.try_recv().is_ok() {}
                if this
                    .update(cx, |this, cx| {
                        this.sync_from_hub();
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    /// Types into the paragraph so a recording can show the cursor line and an edit.
    pub fn play_edit(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1200))
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(row) = this
                    .editor
                    .lines
                    .iter()
                    .position(|line| line.contains("**ahead**"))
                {
                    this.editor.row = row;
                    this.editor.col = this.editor.lines[row].chars().count();
                    this.editor.mode = Mode::Insert;
                    this.status = "".into();
                }
                cx.notify();
            });
            cx.background_executor()
                .timer(Duration::from_millis(900))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.insert_str(" now");
                this.push_body();
                this.arm_debounced_flush(cx);
                this.status = "".into();
                cx.notify();
            });
            cx.background_executor()
                .timer(Duration::from_millis(800))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.editor.mode = Mode::Normal;
                this.end_insert();
                this.status = "".into();
                cx.notify();
            });
        })
        .detach();
    }

    /// Before a middle-click paste, focus the field under the pointer as a
    /// click would. False when the field being left keeps focus (an
    /// invalid address) or the window takes no pointer input now.
    fn move_focus_for_paste(&mut self, field: Field, cx: &mut Context<Self>) -> bool {
        self.cancel_pending_paste();
        if self.field == field {
            return true;
        }
        if self.preview
            || self.palette.is_some()
            || self.send_panel != SendPanel::Summary
            || self.closing
            || self.discarding
        {
            return false;
        }
        if self.field == Field::Body {
            self.end_insert();
        } else if !self.commit_field(self.field) {
            cx.notify();
            return false;
        }
        if field == Field::Body {
            self.field = Field::Body;
            self.recipient_selection = None;
            self.editor.anchor = None;
            self.editor.mode = Mode::Insert;
            self.status = "insert".into();
        } else {
            self.focus_header(field);
        }
        true
    }

    /// Middle-click: the primary selection goes in at the focused field's
    /// caret, as a key paste would put it.
    fn paste_primary(&mut self, cx: &mut Context<Self>) {
        if self.discarding
            || self.closing
            || self.preview
            || self.palette.is_some()
            || self.leader.is_some()
            || self.send_panel != SendPanel::Summary
            || self
                .from_picker
                .as_ref()
                .is_some_and(identity::Picker::active)
        {
            return;
        }
        self.touched = true;
        self.identity_display.settle();
        if self.field == Field::Body && !self.pull_if_stale() {
            self.status = STALE_PASTE.into();
        } else {
            self.paste(Paste::Primary, Put::Caret, cx);
            self.update_recipient_completion(cx);
            self.arm_debounced_flush(cx);
        }
        cx.notify();
    }

    /// Paste into the focused field at its caret. In the body's normal
    /// mode `after` puts the text after the cursor, as Vim's `p`, and the
    /// cursor ends on its last character; either way it is one undo step.
    fn paste(&mut self, paste: Paste, put: Put, cx: &mut Context<Self>) {
        let count = self.editor.take_count();
        self.paste_counted(paste, put, count, None, cx);
    }

    fn paste_counted(
        &mut self,
        paste: Paste,
        put: Put,
        count: usize,
        repeat: Option<registers::Repeat>,
        cx: &mut Context<Self>,
    ) {
        self.cancel_pending_paste();
        if self.paste_locked() {
            return;
        }
        let (plain, html, image) = paste.read(cx);
        let rich = paste == Paste::Rich && self.field == Field::Body;
        self.paste_generation += 1;
        if html
            .as_ref()
            .is_some_and(|html| html.len() > PASTE_INLINE_HTML)
        {
            let text = cx.background_spawn(async move {
                fell_core::compose::paste(plain.as_deref(), html.as_deref(), rich)
            });
            let generation = self.paste_generation;
            self.paste_pending = Some(generation);
            // Any key or click before it lands cancels it, so it lands
            // exactly where it was asked for.
            self.status = "pasting…".into();
            let draft = self.draft_id.clone();
            let revision = self.draft_revision();
            cx.spawn(async move |this, cx| {
                let text = text.await;
                let _ = this.update(cx, |this, cx| {
                    if this.paste_pending != Some(generation)
                        || this.draft_id != draft
                        || this.discarding
                        || this.closing
                    {
                        return;
                    }
                    this.paste_pending = None;
                    this.status = "".into();
                    // An agent edit that landed meanwhile moved the target.
                    if this.draft_revision() != revision || !this.pull_if_stale() {
                        this.status = STALE_PASTE.into();
                    } else if !this.paste_locked() {
                        this.finish_clipboard_paste(text, image, put, count, repeat, cx);
                        this.arm_debounced_flush(cx);
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let text = fell_core::compose::paste(plain.as_deref(), html.as_deref(), rich);
        self.finish_clipboard_paste(text, image, put, count, repeat, cx);
        self.arm_debounced_flush(cx);
    }

    fn finish_clipboard_paste(
        &mut self,
        pasted: Option<fell_core::compose::Pasted>,
        image: bool,
        put: Put,
        count: usize,
        repeat: Option<registers::Repeat>,
        cx: &mut Context<Self>,
    ) {
        use registers::{Register, Selection, Source};
        if let (Some(repeat), Some(pasted)) = (repeat, pasted.as_ref()) {
            let selected = Selection::visual(&self.editor);
            if let Some(selection) = selected.filter(|_| repeat.put == Put::After) {
                let replaced = selection.yank(&self.editor.lines);
                self.write_register(Source::Default, replaced, cx);
            }
            if !pasted.converted {
                let value = pasted.text.strip_suffix('\n').map_or_else(
                    || Register::Characterwise(pasted.text.clone()),
                    |lines| Register::Linewise(lines.split('\n').map(str::to_owned).collect()),
                );
                self.end_insert();
                if selected.is_none() {
                    registers::clamp_normal(&mut self.editor);
                }
                let count = count.min((PASTE_MAX_BYTES / pasted.text.len().max(1)).max(1));
                registers::put(&mut self.editor, &value, put, count, selected);
                self.push_body();
                self.end_insert();
                self.status = if pasted.images_left_out {
                    "pasted · images left out"
                } else {
                    ""
                }
                .into();
                self.registers.record_put(repeat, selected);
                return;
            }
            self.insert_paste(Some(pasted.clone()), image, put, count);
            self.registers.record_put(repeat, selected);
            return;
        }
        self.insert_paste(pasted, image, put, count);
    }

    fn draft_revision(&self) -> Option<u64> {
        self.hub
            .with_session(self.draft_id.as_ref(), |session| session.revision())
    }

    /// A key or click while a paste converts cancels it.
    fn cancel_pending_paste(&mut self) {
        if self.paste_pending.take().is_some() {
            self.status = "paste canceled".into();
        }
    }

    /// A send in flight or done keeps the draft as it went out.
    fn paste_locked(&mut self) -> bool {
        let lock = self
            .hub
            .with_session(self.draft_id.as_ref(), |session| session.send_lock())
            .flatten();
        if let Some(lock) = lock {
            self.status = lock.reason().into();
        }
        lock.is_some()
    }

    /// Put pasted text in as one undo step (see [`Put`]). In visual mode it
    /// replaces what `d` would delete.
    /// `image`: the clipboard holds an image, for when nothing else pastes.
    fn insert_paste(
        &mut self,
        pasted: Option<fell_core::compose::Pasted>,
        image: bool,
        put: Put,
        count: usize,
    ) {
        let pasted = match self.field {
            Field::Body => pasted,
            field => pasted.and_then(|pasted| {
                Some(fell_core::compose::Pasted {
                    text: header_paste(field, &pasted.text)?,
                    ..pasted
                })
            }),
        };
        let Some(fell_core::compose::Pasted {
            text,
            converted,
            images_left_out,
        }) = pasted
        else {
            self.status = if image {
                "images can't be pasted yet"
            } else {
                "nothing to paste"
            }
            .into();
            return;
        };
        if self.field != Field::Body {
            // One undo step, apart from the typing around it.
            self.end_insert();
            self.field_key("paste", Some(&text));
            self.end_insert();
            // The pasted text replaces what an older notice was about.
            self.status = "".into();
            return;
        }
        let count = count.clamp(1, (PASTE_MAX_BYTES / text.len().max(1)).max(1));
        self.end_insert();
        let selection = registers::Selection::visual(&self.editor);
        if let Some(selection @ registers::Selection::Lines { .. }) = selection {
            let lines = text.strip_suffix('\n').unwrap_or(&text);
            let register =
                registers::Register::Linewise(lines.split('\n').map(str::to_owned).collect());
            registers::put(&mut self.editor, &register, put, count, Some(selection));
            self.push_body();
            self.end_insert();
            self.status = if images_left_out {
                "pasted · images left out"
            } else {
                ""
            }
            .into();
            return;
        }
        let visual = selection.is_some();
        if let Some(selection) = selection {
            let (_, col) = selection.start();
            selection.delete(&mut self.editor);
            self.editor.col = col;
        }
        let normal = self.editor.mode != Mode::Insert;
        self.editor.mode = if normal { Mode::Normal } else { Mode::Insert };
        self.editor.clamp();
        if let Some(lines) = text
            .strip_suffix('\n')
            .filter(|_| normal && !visual && put != Put::Caret)
        {
            self.editor
                .insert_lines(&vec![lines; count].join("\n"), put == Put::After);
        } else {
            if normal
                && put == Put::After
                && !visual
                && !self.editor.lines[self.editor.row].is_empty()
            {
                self.editor.col += 1;
            }
            let line = &self.editor.lines[self.editor.row];
            let at = byte_index(line, self.editor.col);
            let (before, after) = line.split_at(at);
            // Converted Markdown that starts or ends with a block (a list,
            // heading, quote or code) keeps it on lines of its own, so it
            // cannot run into the text around the caret.
            let blocks = converted && (starts_block(&text) || ends_block(&text));
            // Copies of a block stay apart, so numbered copies do not run on.
            let text = vec![text.as_str(); count].join(if blocks { "\n\n" } else { "" });
            // A pasted list next to a list already in the draft would join
            // it and take its numbering: a blank line keeps them apart.
            let is_list = |line: Option<&str>| {
                line.is_some_and(|line| fell_core::compose::list_marker(line).is_some())
            };
            let row = self.editor.row;
            let lead = blocks
                && starts_block(&text)
                && (!before.trim().is_empty()
                    || (is_list(text.lines().next())
                        && is_list(
                            row.checked_sub(1)
                                .and_then(|row| self.editor.lines.get(row).map(String::as_str)),
                        )));
            let trail = blocks
                && ends_block(&text)
                && (!after.trim().is_empty()
                    || (is_list(text.lines().next_back())
                        && is_list(self.editor.lines.get(row + 1).map(String::as_str))));
            let trail_break = if after.trim().is_empty() {
                "\n"
            } else {
                "\n\n"
            };
            if lead {
                // The line the block leaves keeps no trailing space.
                let kept = before.trim_end().to_string();
                let rest = after.to_string();
                self.editor.col = kept.chars().count();
                self.editor.lines[self.editor.row] = kept + &rest;
            }
            self.editor
                .insert_text(&format!("{}{text}", if lead { "\n" } else { "" }));
            if trail {
                let (row, col) = (self.editor.row, self.editor.col);
                self.editor.insert_text(trail_break);
                (self.editor.row, self.editor.col) = (row, col);
            }
            if normal {
                self.editor.col = self.editor.col.saturating_sub(1);
            }
            self.editor.preferred = self.editor.col;
        }
        self.push_body();
        self.end_insert();
        self.status = if images_left_out {
            "pasted · images left out"
        } else {
            ""
        }
        .into();
    }

    fn insert_str(&mut self, text: &str) {
        self.editor.clamp();
        let line = &mut self.editor.lines[self.editor.row];
        let at = byte_index(line, self.editor.col);
        line.insert_str(at, text);
        self.editor.col += text.chars().count();
    }

    pub fn set_theme(&mut self, theme: ThemeKind) {
        self.theme = theme;
    }

    /// Paint with this Omarchy theme, as the inbox does. The host calls it
    /// again when the theme changes. `:theme` switches to the built-ins.
    pub(crate) fn set_keymap(&mut self, keymap: crate::keymap::Keymap) {
        self.keymap = keymap;
    }

    pub(crate) fn set_look(&mut self, theme: crate::theme::Theme) {
        self.theme = if theme.is_light() {
            ThemeKind::Light
        } else {
            ThemeKind::Dark
        };
        self.set_font_size(theme.ui_px);
        self.look = Some(theme);
    }

    pub(crate) fn set_font_size(&mut self, next: f32) -> bool {
        if self.ui_px == next {
            return false;
        }
        self.ui_px = next;
        for row in &mut self.recipient_heights {
            row.reset_height();
        }
        true
    }

    pub(crate) fn set_motion(&mut self, next: Motion) -> bool {
        if self.motion.enabled() == next.enabled() {
            return false;
        }
        self.motion = next;
        if !next.enabled() {
            self.quote_reveal = None;
            self.palette_arrival = None;
            self.palette_exit = None;
        }
        true
    }

    /// Whether this window still follows the Omarchy theme.
    pub(crate) fn follows_look(&self) -> bool {
        self.look.is_some()
    }

    /// Move to the next (or previous) agent edit, wrapping around, and put
    /// the cursor on it when it is in the body.
    fn goto_hunk(&mut self, forward: bool) {
        self.note_review_navigation();
        let id = self.draft_id.to_string();
        let Some(snap) = self.hub.with_session(&id, |session| session.snapshot()) else {
            return;
        };
        let order = ordered_hunks(&snap);
        if order.is_empty() {
            self.set_focused_hunk(None);
            self.status = "no agent edits".into();
            return;
        }
        let at = self
            .focused_hunk
            .and_then(|focused| order.iter().position(|(hunk, _)| *hunk == focused));
        let next = match (at, forward) {
            (None, _) => 0,
            (Some(at), true) => (at + 1) % order.len(),
            (Some(at), false) => (at + order.len() - 1) % order.len(),
        };
        self.focus_hunk_at(&order, next);
    }

    fn focus_hunk_at(&mut self, order: &[(u64, Option<usize>)], index: usize) {
        let Some((hunk, line)) = order.get(index) else {
            self.set_focused_hunk(None);
            return;
        };
        self.set_focused_hunk(Some(*hunk));
        if let Some(line) = line {
            self.editor.row = line - 1;
            // Past a list or quote marker, so the cursor sits on a letter.
            self.editor.col = self
                .editor
                .lines
                .get(line - 1)
                .map(|text| content_column(text))
                .unwrap_or(0);
            self.editor.clamp();
        }
        // The edit bar says which edit this is.
        self.status = "".into();
    }

    fn note_review_navigation(&mut self) {
        if !self.focus_by_user {
            self.focus_by_user = true;
            self.remember_review_focus();
        }
    }

    fn set_focused_hunk(&mut self, hunk: Option<u64>) {
        if self.focused_hunk != hunk {
            self.focused_hunk = hunk;
            self.remember_review_focus();
        }
    }

    fn remember_review_focus(&self) {
        let focus = self.focused_hunk.map(|hunk| (hunk, self.focus_by_user));
        self.hub.with_session(self.draft_id.as_ref(), |session| {
            session.set_review_focus(focus);
        });
    }

    /// An agent edit that arrives while the window is open gets the same
    /// focus as one the window opened on, and says so; the person's cursor
    /// stays where they were typing.
    fn focus_new_edits(&mut self, snap: &Snapshot) {
        let order = ordered_hunks(snap);
        let new: Vec<u64> = order
            .iter()
            .map(|(hunk, _)| *hunk)
            .filter(|hunk| !self.known_hunks.contains(hunk))
            .collect();
        self.known_hunks = order.iter().map(|(hunk, _)| *hunk).collect();
        if order.is_empty() {
            self.set_focused_hunk(None);
            return;
        }
        let still_there = self
            .focused_hunk
            .is_some_and(|focused| order.iter().any(|(hunk, _)| *hunk == focused));
        if new.is_empty() && still_there {
            return;
        }
        let first_new = new.first().copied();
        let at = first_new
            .and_then(|first| order.iter().position(|(hunk, _)| *hunk == first))
            .unwrap_or(0);
        // Until the person moves between edits, focus follows the newest
        // arrival; until they press a key, the cursor goes there too.
        if !still_there || !self.focus_by_user {
            if self.touched {
                self.set_focused_hunk(order.get(at).map(|(hunk, _)| *hunk));
            } else {
                self.focus_hunk_at(&order, at);
            }
        }
        if first_new.is_none() {
            return;
        }
        let who = snap
            .send_requested_by
            .as_deref()
            .map(agent_label)
            .unwrap_or_else(|| "the agent".into());
        // The bar shows the edit now, so the status line says only what
        // happened.
        let what = match (
            new.len(),
            order_hunk(snap, &order, at).map(|hunk| hunk.kind),
        ) {
            (1, Some(HunkKind::Recipients)) => "changed the recipients".to_string(),
            (1, Some(HunkKind::Subject)) => "changed the subject".to_string(),
            (1, Some(HunkKind::Attachments)) => "changed the attachments".to_string(),
            (1, _) => "made an edit".to_string(),
            (count, _) => format!("made {count} edits"),
        };
        let notice: SharedString = format!("{who} {what}").into();
        self.agent_edit_notice = Some(notice.clone());
        self.status = notice;
    }

    /// Close the window after a send that went out.
    pub(crate) fn close_after_send(&mut self) {
        self.close_on_send = true;
    }

    fn signature_only(&self) -> bool {
        self.hub
            .with_session(self.draft_id.as_ref(), |session| {
                session.has_only_signature()
            })
            .unwrap_or(false)
    }

    fn resume_body(&mut self) {
        let signature_lines = self
            .hub
            .with_session(self.draft_id.as_ref(), |session| {
                session
                    .managed_signature()
                    .map_or(0, |block| block.lines().count())
            })
            .unwrap_or(0);
        self.editor.cursor_to_end_of_text(signature_lines);
    }

    /// A draft with nobody to send it to yet starts on the To line, ready
    /// to type, as a new draft from `c` does.
    fn start_on_recipients_if_empty(&mut self, snap: &Snapshot) {
        if snap.to.is_empty() && snap.cc.is_empty() && snap.bcc.is_empty() && snap.hunks.is_empty()
        {
            self.field = Field::To;
            self.status = "".into();
            // Tab from Subject carries the typing on after what is written.
            self.resume_body();
        }
    }

    /// Start editing, resuming agent review at its last focused edit.
    pub(crate) fn start_editing(&mut self) {
        let id = self.draft_id.to_string();
        let Some((snap, last)) = self
            .hub
            .with_session(&id, |session| (session.snapshot(), session.review_focus()))
        else {
            return;
        };
        if self.resume_review(&snap, last) {
            return;
        }
        self.start_on_recipients_if_empty(&snap);
        let signature_only = self.signature_only();
        if snap.send_requested_by.is_none()
            && self.field == Field::Body
            && snap.in_reply_to.is_some()
            && (snap.body.trim().is_empty() || signature_only)
        {
            // A new reply: the next thing is always typing, as after `c`.
            self.editor.row = 0;
            self.editor.col = 0;
            self.editor.mode = Mode::Insert;
            self.status = "insert".into();
            return;
        }
        if signature_only {
            self.editor.row = 0;
            self.editor.col = 0;
            return;
        }
        if snap.send_requested_by.is_none() {
            // The person's own draft: pick up where the text ends.
            self.resume_body();
            return;
        }
        // No edits yet: start on the first line of text, so the first view
        // shows headings as headings, not as the raw line under the cursor.
        if let Some(row) = self
            .editor
            .lines
            .iter()
            .position(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
        {
            self.editor.row = row;
            self.editor.col = content_column(&self.editor.lines[row]);
            self.editor.clamp();
        }
    }

    fn resume_review(&mut self, snap: &Snapshot, last: Option<(u64, bool)>) -> bool {
        let order = ordered_hunks(snap);
        self.known_hunks = order.iter().map(|(hunk, _)| *hunk).collect();
        let at = last.and_then(|(last, by_user)| {
            order
                .iter()
                .position(|(hunk, _)| *hunk == last)
                .map(|index| (index, by_user))
        });
        self.focus_by_user = at.is_some_and(|(_, by_user)| by_user);
        let at = at.map(|(index, _)| index);
        self.focus_hunk_at(&order, at.unwrap_or(0));
        !order.is_empty()
    }

    fn colors(&self) -> Palette {
        match &self.look {
            Some(theme) => palette_from_theme(theme),
            None => palette(self.theme),
        }
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    fn sync_from_hub(&mut self) {
        if self.closing {
            return;
        }
        self.follow_focus();
        let Some(snapshot) = self
            .hub
            .with_session(self.draft_id.as_ref(), |session| session.snapshot())
        else {
            self.closing = true;
            return;
        };
        self.apply_snapshot(&snapshot);
        self.focus_new_edits(&snapshot);
        self.hub.note_shown(self.draft_id.as_ref());
    }

    fn follow_focus(&mut self) {
        let Some(id) = self.hub.focused_id() else {
            return;
        };
        if id == self.draft_id.as_ref() {
            return;
        }
        if self.field != Field::Body {
            let _ = self.commit_field(self.field);
        }
        self.end_insert();
        // The draft this window showed is no longer in front of anyone: it
        // closes for editing, and the inbox says so, as when the window
        // closes.
        self.hub.note_hidden(self.draft_id.as_ref());
        let Some((folder, snap, last)) = self.hub.with_session(&id, |session| {
            session.open_for_edit();
            (
                session.folder().to_path_buf(),
                session.snapshot(),
                session.review_focus(),
            )
        }) else {
            return;
        };
        if folder != self.folder {
            release_previews(&self.folder);
        }
        self.folder = folder;
        self.draft_id = id.into();
        self.painted_frame = Default::default();
        self.draft_save = None;
        self.draft_save_exit = None;
        self.discarding = false;
        self.editor = Editor::from_body(&snap.body);
        self.registers.cancel_keys();
        self.applied_revision = snap.revision;
        self.field = Field::Body;
        self.field_focus = FieldFocus::default();
        self.recipient_errors = Default::default();
        self.recipient_selection = None;
        self.recipient_heights = Default::default();
        self.to_line = join_addrs(&snap.to);
        self.cc_line = join_addrs(&snap.cc);
        self.bcc_line = join_addrs(&snap.bcc);
        self.subject_line = snap.subject.clone();
        self.sent = false;
        self.send_tried = false;
        self.send_feedback.switch_draft();
        self.send_check = None;
        self.send_panel = SendPanel::Summary;
        self.palette = None;
        self.palette_arrival = None;
        self.palette_exit = None;
        self.palette_drawn_opacity = 0.;
        self.from_picker = None;
        self.identity_display = identity::Display::default();
        self.leader = None;
        self.which_timer = None;
        self.which_visible = false;
        self.which_arrival = None;
        self.which_exit = None;
        self.quote_open = false;
        self.quote_glide = None;
        self.quote_reveal = None;
        self.quote_drawn.set(0.);
        self.quote_drawn_opacity.set(0.);
        self.status = "".into();
        self.agent_edit_notice = None;
        self.focused_hunk = None;
        self.touched = false;
        if !self.resume_review(&snap, last) {
            self.start_on_recipients_if_empty(&snap);
        }
    }

    /// Copies session text that is not on screen. Returns true when the
    /// editor changed, which means this frame is the first time it is visible.
    fn pull_unpainted(&mut self) -> bool {
        let id = self.draft_id.to_string();
        let Some(snap) = self.hub.with_session(&id, |session| session.snapshot()) else {
            return false;
        };
        self.apply_snapshot(&snap)
    }

    fn apply_snapshot(&mut self, snap: &Snapshot) -> bool {
        let mut changed = false;
        if !self.editor.matches_body(&snap.body) {
            let row = self.editor.row;
            let col = self.editor.col;
            let mode = self.editor.mode;
            let old_line = self.editor.lines.get(row).cloned();
            self.editor = Editor::from_body(&snap.body);
            self.editor.row = row;
            self.editor.col = col;
            self.editor.mode = match mode {
                Mode::Visual => Mode::Normal,
                mode => mode,
            };
            self.registers.cancel_keys();
            self.editor.clamp();
            if let Some(old_line) = old_line {
                self.editor.follow_line(&old_line);
            }
            // Text from outside starts a new undo step for the next keystroke.
            self.end_insert();
            changed = true;
        }
        for (index, (field, line, saved)) in [
            (Field::To, &mut self.to_line, &snap.to),
            (Field::Cc, &mut self.cc_line, &snap.cc),
            (Field::Bcc, &mut self.bcc_line, &snap.bcc),
        ]
        .into_iter()
        .enumerate()
        {
            let error = &mut self.recipient_errors[index];
            if let Some(latched) = error {
                if latched
                    .saved
                    .iter()
                    .map(String::as_str)
                    .eq(saved.iter().map(|address| address.raw.as_str()))
                {
                    continue;
                }
                if self.status == latched.message {
                    self.status = "".into();
                }
                *error = None;
                *line = join_addrs(saved);
                if self.field == field {
                    self.recipient_selection = None;
                }
                changed = true;
            } else if self.field != field {
                let canonical = join_addrs(saved);
                if *line != canonical && !recipient_rows::matches_saved(line, saved) {
                    *line = canonical;
                    changed = true;
                }
            }
        }
        if self.field != Field::Subject && self.subject_line != snap.subject {
            self.subject_line.clone_from(&snap.subject);
            changed = true;
        }
        self.applied_revision = snap.revision;
        changed
    }

    fn matches_send_snapshot(&self, snap: &Snapshot) -> bool {
        let matches = |line: &str, saved: &[fell_core::compose::AddressView]| {
            line == join_addrs(saved) || recipient_rows::matches_saved(line, saved)
        };
        self.applied_revision == snap.revision
            && self.editor.matches_body(&snap.body)
            && self.subject_line == snap.subject
            && matches(&self.to_line, &snap.to)
            && matches(&self.cc_line, &snap.cc)
            && matches(&self.bcc_line, &snap.bcc)
    }

    fn prepare_painted_send(&self) -> Option<Result<PreparedSend, SendFailure>> {
        self.hub.with_session(&self.draft_id, |session| {
            if !self
                .painted_frame
                .borrow()
                .as_ref()
                .is_some_and(|frame| session.frame_is_current(frame))
            {
                return Err(SendFailure::NotSent(
                    "the draft changed; it is on screen before send".into(),
                ));
            }
            prepare_from_editor(session)
        })
    }

    fn push_body(&mut self) {
        self.registers.break_repeat();
        let body = self.editor.text();
        let mode = self.editor.mode;
        let id = self.draft_id.to_string();
        if let Some(revision) = self.hub.with_session(&id, |session| {
            record_body(session, body, mode);
            session.arm_outbound(now_ms());
            session.revision()
        }) {
            self.applied_revision = revision;
            self.flush_pending = true;
        }
    }

    /// Closes the undo group an insert burst kept open.
    fn end_insert(&mut self) {
        let id = self.draft_id.to_string();
        let _ = self
            .hub
            .with_session(&id, |session| session.end_user_change());
    }

    fn arm_debounced_flush(&mut self, cx: &mut Context<Self>) {
        if !self.flush_pending {
            return;
        }
        self.flush_pending = false;
        self.flush_gen = self.flush_gen.wrapping_add(1);
        let generation = self.flush_gen;
        let id = self.draft_id.to_string();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let _ = this.update(cx, |this, _cx| {
                if this.flush_gen != generation {
                    return;
                }
                this.hub.with_session(&id, |session| {
                    session.poll_outbound(now_ms());
                });
            });
        })
        .detach();
    }

    fn flush_now(&mut self) {
        let id = self.draft_id.to_string();
        self.flush_pending = false;
        self.flush_gen = self.flush_gen.wrapping_add(1);
        self.hub.with_session(&id, |session| {
            let _ = session.flush();
        });
    }

    fn restore_header_row(&mut self, field: Field) {
        let id = self.draft_id.to_string();
        let Some(snap) = self.hub.with_session(&id, |session| session.snapshot()) else {
            return;
        };
        self.set_header_row(field, &snap);
    }

    fn set_header_row(&mut self, field: Field, snap: &Snapshot) {
        if let Some(index) = field.recipient_index() {
            self.recipient_errors[index] = None;
            if self.field == field {
                self.recipient_selection = None;
            }
        }
        match field {
            Field::To => self.to_line = join_addrs(&snap.to),
            Field::Cc => self.cc_line = join_addrs(&snap.cc),
            Field::Bcc => self.bcc_line = join_addrs(&snap.bcc),
            Field::Subject => self.subject_line = snap.subject.clone(),
            Field::Body => {}
        }
    }

    fn record_field(
        &self,
        field: Field,
        session: &mut fell_core::compose::DraftSession,
    ) -> Result<(), String> {
        match field {
            Field::To => session.set_addresses_from_user("to", &self.to_line),
            Field::Cc => session.set_addresses_from_user("cc", &self.cc_line),
            Field::Bcc => session.set_addresses_from_user("bcc", &self.bcc_line),
            Field::Subject => {
                session.set_subject_from_user(self.subject_line.clone());
                Ok(())
            }
            Field::Body => Ok(()),
        }
    }

    fn commit_field(&mut self, field: Field) -> bool {
        let id = self.draft_id.to_string();
        let result = self.hub.with_session(&id, |session| {
            let result = self.record_field(field, session);
            let saved = if result.is_err() {
                match field {
                    Field::To => Some(session.fields().to.clone()),
                    Field::Cc => Some(session.fields().cc.clone()),
                    Field::Bcc => Some(session.fields().bcc.clone()),
                    _ => None,
                }
            } else {
                None
            };
            (result, saved)
        });
        match result {
            Some((Ok(()), _)) => {
                if let Some(index) = field.recipient_index() {
                    self.recipient_errors[index] = None;
                }
                let _ = self.hub.with_session(&id, |session| session.flush());
                if self.pull_unpainted() {
                    self.status = "the draft changed; it is on screen before send".into();
                    return false;
                }
                self.status = "".into();
                true
            }
            Some((Err(err), saved)) => {
                self.status = err.into();
                if let (Some(index), Some(saved)) = (field.recipient_index(), saved)
                    && recipient_rows::first_invalid(self.header_text()).is_some()
                {
                    self.recipient_errors[index] = Some(RecipientError {
                        message: self.status.clone(),
                        saved,
                    });
                }
                false
            }
            None => false,
        }
    }

    /// Check and build the message under the draft lock, then talk to SMTP
    /// on a background thread. The window keeps painting while the server
    /// answers. The draft is claimed for the send before it starts, so a
    /// second press, here or in a reopened window, never sends it again.
    fn send(&mut self, cx: &mut Context<Self>) {
        let id = self.draft_id.to_string();
        self.send_tried = true;
        if self.sending.as_deref() == Some(id.as_str()) {
            return;
        }
        if self
            .hub
            .with_session(&id, |session| session.send_lock().is_some())
            == Some(true)
        {
            return;
        }
        self.send_feedback.invalidate_readiness();
        cx.global_mut::<SendAttempts>().clear(&id);
        if self.recipient_errors.iter().any(Option::is_some) && self.pull_unpainted() {
            self.status = "the draft changed; it is on screen before send".into();
            return;
        }
        if self.field != Field::Body && !self.commit_field(self.field) {
            return;
        }
        if let Some((index, error)) = self
            .recipient_errors
            .iter()
            .enumerate()
            .find_map(|(index, error)| Some((index, error.as_ref()?.message.clone())))
        {
            self.focus_header([Field::To, Field::Cc, Field::Bcc][index]);
            self.status = error;
            return;
        }
        if self.pull_unpainted() {
            self.status = "the draft changed; it is on screen before send".into();
            return;
        }
        self.flush_now();
        let prepared = match self.prepare_painted_send() {
            Some(Ok(prepared)) => prepared,
            Some(Err(SendFailure::Locked(_))) => {
                self.status = "".into();
                return;
            }
            Some(Err(err)) => {
                self.status = err.to_string().into();
                return;
            }
            None => {
                self.status = "draft is not open".into();
                return;
            }
        };
        self.sending = Some(id.clone());
        let attempt = cx.global_mut::<SendAttempts>().start(&id);
        self.preview = false;
        self.status = "".into();
        let hub = self.hub.clone();
        cx.spawn(async move |this, cx| {
            let sent_id = id.clone();
            let (outcome, copy) = cx
                .background_executor()
                .spawn({
                    let hub = hub.clone();
                    async move { transmit_from_hub(&hub, &id, prepared, account_backend) }
                })
                .await;
            let copy_saved = copy.as_ref().map(Result::is_ok);
            if let Some(Ok((thread, message, rich))) = copy {
                cx.update(|cx| crate::view::present_sent_copy(cx, thread, message, rich));
            }
            let current = cx.update_global::<SendAttempts, _>(|attempts, _| {
                attempts.finish(&sent_id, attempt, outcome.as_ref().err().cloned())
            });
            if current {
                let shown = this.update(cx, |this, cx| {
                    if this.sending.as_deref() == Some(sent_id.as_str()) {
                        this.sending = None;
                    }
                    let end = finish_send(
                        &this.hub,
                        &sent_id,
                        this.draft_id.as_ref(),
                        this.close_on_send,
                        &outcome,
                    );
                    if let Some(status) = end.status {
                        this.sent = end.sent;
                        if !end.close {
                            this.status = match &outcome {
                                Err(SendFailure::Locked(_)) | Ok(_) => status.into(),
                                Err(_) => "".into(),
                            };
                        }
                    }
                    if end.close {
                        this.closing = true;
                    }
                    cx.notify();
                });
                if shown.is_err() {
                    // The window closed while the send ran.
                    hub.report_send(
                        &sent_id,
                        send_failure_line(&hub, &sent_id, &outcome).as_deref(),
                    );
                }
            }
            if copy_saved == Some(false) {
                hub.report_sent_copy_failure(&sent_id);
            }
            if (copy_saved.is_some() || lock_after(&outcome).is_none())
                && let Some(account) =
                    hub.with_session(&sent_id, |session| session.account_id().clone())
            {
                hub.wake_server_draft(&account);
            }
        })
        .detach();
    }

    fn undo(&mut self) {
        let id = self.draft_id.to_string();
        let before: Vec<u64> = self
            .hub
            .with_session(&id, |session| {
                session
                    .snapshot()
                    .hunks
                    .iter()
                    .map(|hunk| hunk.id)
                    .collect()
            })
            .unwrap_or_default();
        if self.hub.with_session(&id, |session| session.undo()) == Some(true) {
            self.applied_revision = 0;
            let snap = self.hub.with_session(&id, |session| session.snapshot());
            // Ordinary sync preserves the active line while it is being typed.
            // Undo replaces it too. Header carets are drawn at the line's end.
            if let Some(snap) = &snap {
                self.set_header_row(self.field, snap);
            }
            self.sync_from_hub();
            // An edit that came back (a keep or reject undone) takes focus.
            let returned = snap.as_ref().and_then(|snap| {
                let order = ordered_hunks(snap);
                let at = order.iter().position(|(hunk, _)| !before.contains(hunk))?;
                let name = edit_name(order_hunk(snap, &order, at)?);
                Some((order, at, name))
            });
            match returned {
                Some((order, at, name)) => {
                    self.focus_hunk_at(&order, at);
                    self.status = format!("{name} back for review").into();
                }
                None => self.status = "undone".into(),
            }
        }
    }

    fn keep_or_reject(&mut self, keep: bool) {
        self.note_review_navigation();
        let id = self.draft_id.to_string();
        let Some(snap) = self.hub.with_session(&id, |session| session.snapshot()) else {
            return;
        };
        let order = ordered_hunks(&snap);
        let at = self
            .focused_hunk
            .and_then(|focused| order.iter().position(|(hunk, _)| *hunk == focused))
            .unwrap_or(0);
        let Some((hunk_id, _)) = order.get(at).copied() else {
            return;
        };
        let name = order_hunk(&snap, &order, at)
            .map(edit_name)
            .unwrap_or_else(|| "the edit".into());
        self.hub.with_session(&id, |session| {
            if keep {
                session.keep_hunk(hunk_id);
            } else {
                session.reject_hunk(hunk_id);
            }
            let _ = session.flush();
        });
        self.applied_revision = 0;
        self.sync_from_hub();
        // The next edit slides into this one's place.
        let after = self
            .hub
            .with_session(&id, |session| ordered_hunks(&session.snapshot()))
            .unwrap_or_default();
        let done = if keep { "kept" } else { "rejected" };
        if after.is_empty() {
            self.set_focused_hunk(None);
            self.status = format!("{done} {name} · u undo · all reviewed").into();
        } else {
            self.focus_hunk_at(&after, at.min(after.len() - 1));
            self.status = format!("{done} {name} · u undo").into();
        }
    }

    /// An agent edit can land between frames. Rebase the editor on it before
    /// a key changes the buffer, or the stale text would overwrite it.
    /// Returns false when the cursor's line is gone from the new text, so
    /// the key must not be applied anywhere.
    fn pull_if_stale(&mut self) -> bool {
        let id = self.draft_id.to_string();
        let revision = self.hub.with_session(&id, |session| session.revision());
        if !revision.is_some_and(|revision| revision != self.applied_revision) {
            return true;
        }
        let before = self.editor.lines.get(self.editor.row).cloned();
        self.pull_unpainted();
        match before {
            Some(line) => self.editor.follow_line(&line),
            None => true,
        }
    }

    /// Put the caret where the pointer is on the cursor's source line.
    /// False when the line under the pointer is no longer that line.
    fn place_source_cursor(
        &mut self,
        row: usize,
        line: &str,
        col: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        self.cancel_pending_paste();
        if self.preview
            || self.palette.is_some()
            || self.leader.is_some()
            || self.send_panel != SendPanel::Summary
            || self.closing
            || self.discarding
            || self
                .from_picker
                .as_ref()
                .is_some_and(identity::Picker::active)
            || self.hub.with_session(self.draft_id.as_ref(), |session| {
                session.send_lock().is_none()
            }) != Some(true)
            || !self.move_focus_for_paste(Field::Body, cx)
            || !self.pull_if_stale()
            || self.editor.lines.get(row).map(String::as_str) != Some(line)
        {
            return false;
        }
        self.editor.row = row;
        self.editor.col = col.min(line.chars().count());
        self.editor.preferred = self.editor.col;
        self.editor.count = 0;
        self.registers.cancel_keys();
        self.bracket = None;
        self.touched = true;
        self.identity_display.settle();
        cx.notify();
        true
    }

    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.discarding || self.closing {
            return;
        }
        self.cancel_pending_paste();
        self.touched = true;
        if self.agent_edit_notice.take().as_ref() == Some(&self.status) {
            self.status = "".into();
        }
        self.identity_display.settle();
        // Alt chords move between the main window's panes; this window
        // has one, so they do nothing here, and type nothing.
        if matches!(
            crate::view::key_from(&event.keystroke),
            Some(crate::keymap::KeyId::Alt(_))
        ) {
            return;
        }
        let key = compose_key(&event.keystroke);
        let key = key.as_str();
        let leader = crate::view::key_from(&event.keystroke) == Some(self.keymap.leader);
        if self.send_panel != SendPanel::Summary {
            self.send_panel_key(key, &event.keystroke.modifiers, cx);
            return;
        }
        if self.field == Field::Body && !self.pull_if_stale() {
            self.status = "the draft changed under the cursor; the key was not applied".into();
            return;
        }
        // A draft being sent, or already sent, is read-only: what is on
        // screen must stay what went out.
        let id = self.draft_id.to_string();
        let palette_shortcut =
            key == "p" && event.keystroke.modifiers.control && event.keystroke.modifiers.shift;
        let typed =
            event.keystroke.key_char.as_deref().filter(|_| {
                !event.keystroke.modifiers.control && !event.keystroke.modifiers.platform
            });
        if self
            .from_picker
            .as_ref()
            .is_some_and(identity::Picker::active)
        {
            let key = match (
                crate::view::key_from(&event.keystroke),
                key,
                event.keystroke.modifiers.control,
            ) {
                (Some(crate::keymap::KeyId::Ctrl('u')), ..) => "ctrl-u",
                (Some(crate::keymap::KeyId::Ctrl('w')), ..) => "ctrl-w",
                (_, "p", true) => "up",
                (_, "n", true) => "down",
                _ => key,
            };
            self.identity_key(key, typed, cx);
            return;
        }
        if let Some(Some(lock)) = self.hub.with_session(&id, |session| session.send_lock())
            && key != "escape"
        {
            // Still a window: `:` and its commands work, so `:q` closes
            // it; `run_action` refuses the ones that would change the draft.
            if self.palette.is_some() {
                self.palette_key(key, crate::view::key_from(&event.keystroke), typed, cx);
            } else if key == ":" || palette_shortcut {
                self.open_palette();
            } else if self.leader.is_some() {
                self.leader_key(key, cx);
            } else if leader && lock == SendLock::MaybeSent {
                self.set_leader(Some(LeaderGroup::Root), cx);
            } else {
                // Shown as the idle hint for this lock; the bar's right side
                // already gives the reason.
                self.status = "normal".into();
            }
            return;
        }
        if self.palette.is_some() {
            self.palette_key(key, crate::view::key_from(&event.keystroke), typed, cx);
            return;
        }
        if self.leader.is_some() {
            self.leader_key(key, cx);
            return;
        }
        if key == "escape" {
            self.registers.cancel_keys();
            self.editor.count = 0;
            if self.field != Field::Body {
                if self.dismiss_recipient_menu() {
                    return;
                }
                let field = self.field;
                let committed = self.commit_field(field);
                if !committed
                    && field
                        .recipient_index()
                        .is_none_or(|i| self.recipient_errors[i].is_none())
                {
                    self.restore_header_row(field);
                }
                self.editor.mode = Mode::Normal;
                self.editor.anchor = None;
                self.field = Field::Body;
                self.recipient_selection = None;
                if committed {
                    self.status = "normal".into();
                }
                return;
            }
            if self.editor.mode == Mode::Insert {
                self.editor.col = self.editor.col.saturating_sub(1);
                self.editor.preferred = self.editor.col;
            }
            self.editor.mode = Mode::Normal;
            self.editor.anchor = None;
            self.field = Field::Body;
            self.end_insert();
            self.status = "normal".into();
            return;
        }
        if self.field != Field::Body {
            if key == "f" && event.keystroke.modifiers.control {
                self.open_identity_picker();
            } else if palette_shortcut {
                self.open_palette();
            } else if let Some(paste) = Paste::from_key(key, &event.keystroke.modifiers) {
                self.paste(paste, Put::Caret, cx);
            } else if !self.recipient_key(key, &event.keystroke.modifiers) {
                self.field_key(key, typed);
            }
            self.arm_debounced_flush(cx);
            return;
        }
        if event.keystroke.modifiers.control && key == "enter" {
            return;
        }
        if !event.keystroke.modifiers.control
            && !event.keystroke.modifiers.platform
            && !event.keystroke.modifiers.alt
            && self.bracket.is_none()
            && self.register_key(key, cx)
        {
            self.arm_debounced_flush(cx);
            return;
        }
        let paste = Paste::from_key(key, &event.keystroke.modifiers);
        match (self.editor.mode, paste) {
            (_, Some(paste)) => self.paste(paste, Put::Caret, cx),
            (Mode::Insert, None) => self.insert_key(key, typed),
            (Mode::Normal, None) if palette_shortcut => self.open_palette(),
            (Mode::Normal, None)
                if self.quote_capped
                    && !self.preview
                    && self.quote_open
                    && event.keystroke.modifiers == gpui::Modifiers::control()
                    && matches!(key, "d" | "u")
                    && self.quote_scroll.max_offset().y > px(0.) =>
            {
                self.bracket = None;
                self.page_quote(key == "d");
            }
            (Mode::Normal, None) if leader => self.set_leader(Some(LeaderGroup::Root), cx),
            (Mode::Normal, None) => self.normal_key(key, typed),
            (Mode::Visual, None) => self.visual_key(key),
        }
        if self.flush_pending {
            self.arm_debounced_flush(cx);
        }
    }

    fn palette_key(
        &mut self,
        key: &str,
        id: Option<crate::keymap::KeyId>,
        typed: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let Some(query) = self.palette.as_mut() else {
            return;
        };
        if !matches!(key, "escape" | "enter") {
            self.palette_arrival = None;
        }
        // As in the inbox's palette: Control alone, no Alt or Super.
        match id {
            Some(crate::keymap::KeyId::Ctrl('u')) => return query.clear(),
            Some(crate::keymap::KeyId::Ctrl('w')) => {
                let end = query.len();
                crate::text_field::delete_word_before(query, end);
                return;
            }
            _ => {}
        }
        match key {
            "escape" => self.close_palette(),
            "enter" => {
                let query = query.clone();
                self.close_palette();
                self.run_palette(&query, cx);
            }
            "backspace" => {
                query.pop();
            }
            _ => {
                if let Some(ch) = typed {
                    query.push_str(ch);
                }
            }
        }
    }

    fn open_palette(&mut self) {
        self.palette = Some(String::new());
        self.palette_arrival = OpacityFade::start(
            self.motion,
            self.palette_drawn_opacity,
            motion::FADE,
            Instant::now(),
        );
        self.palette_exit = None;
    }

    fn close_palette(&mut self) {
        let query = self.palette.take();
        self.palette_exit = query.zip(OpacityFade::start(
            self.motion,
            self.palette_drawn_opacity,
            motion::FADE,
            Instant::now(),
        ));
    }

    fn palette_opacity(&mut self, window: &Window) -> Option<f32> {
        let now = Instant::now();
        let opacity = if self.palette.is_some() {
            Some(self.palette_arrival.map_or(1., |fade| {
                if fade.running(now) {
                    window.request_animation_frame();
                }
                fade.arriving(now)
            }))
        } else {
            self.palette_exit = self
                .palette_exit
                .take()
                .filter(|(_, fade)| fade.running(now));
            self.palette_exit.as_ref().map(|(_, fade)| {
                window.request_animation_frame();
                fade.leaving(now)
            })
        };
        self.palette_drawn_opacity = opacity.unwrap_or(0.);
        opacity
    }

    fn run_palette(&mut self, query: &str, cx: &mut Context<Self>) {
        if let Some(action) = palette_action(query) {
            self.run_action(action, cx);
        }
    }

    fn run_action(&mut self, action: &str, cx: &mut Context<Self>) {
        let locked = self
            .hub
            .with_session(self.draft_id.as_ref(), |session| session.send_lock())
            .flatten();
        if let Some(lock) = locked
            && matches!(action, "quote" | "keep" | "reject" | "undo" | "from")
        {
            self.status = lock.reason().into();
            return;
        }
        match action {
            "from" => self.open_identity_picker(),
            // As `p` in normal mode; at the caret while typing.
            "paste" => self.paste(Paste::Rich, Put::After, cx),
            "paste plain" => self.paste(Paste::Plain, Put::After, cx),
            "unlock" if locked == Some(SendLock::MaybeSent) => {
                self.status = "".into();
                self.send_panel = SendPanel::ConfirmUnlock;
            }
            "details"
                if self
                    .send_feedback
                    .feedback(
                        locked,
                        cx.global::<SendAttempts>().failure(self.draft_id.as_ref()),
                    )
                    .is_some_and(|feedback| feedback.detail().is_some()) =>
            {
                self.send_detail_scroll = gpui::ScrollHandle::new();
                self.send_panel = SendPanel::Details;
            }
            "dismiss" if locked.is_none() => {
                cx.global_mut::<SendAttempts>()
                    .clear(self.draft_id.as_ref());
            }
            "send" => self.send(cx),
            "complete recipient" if locked.is_none() => {
                self.accept_recipient(self.recipients.selected());
            }
            "discard" => self.discard(cx),
            "preview" => {
                self.preview = !self.preview;
                self.status = if self.preview { "preview" } else { "" }.into();
            }
            "raw" => {
                self.raw = !self.raw;
                self.status = if self.raw { "raw markdown" } else { "styled" }.into();
            }
            "quote" => self.toggle_quote(),
            "theme" => {
                self.look = None;
                self.theme = match self.theme {
                    ThemeKind::Dark => ThemeKind::Light,
                    ThemeKind::Light => ThemeKind::Dark,
                };
            }
            "keep" => self.keep_or_reject(true),
            "reject" => self.keep_or_reject(false),
            "agent panel" => {
                let account = self
                    .hub
                    .with_session(self.draft_id.as_ref(), |draft| draft.account_id().clone());
                if !account.is_some_and(|account| crate::view::compose_agent_panel(&account, cx)) {
                    self.status = "Open this account’s inbox to use the agent panel".into();
                }
            }
            "undo" => self.undo(),
            "close" => {
                // The draft is already saved; closing only hides it.
                self.flush_now();
                self.closing = true;
                // From now on a request_send must wait for a new window.
                self.hub.note_hidden(self.draft_id.as_ref());
                crate::view::compose_draft_closing(self.draft_id.as_ref(), cx);
                cx.notify();
            }
            "diagnostic log" => {
                self.status = "".into();
                crate::view::open_compose_diagnostic_log(cx);
            }
            _ => {}
        }
    }

    fn discard(&mut self, cx: &mut Context<Self>) {
        let id = self.draft_id.to_string();
        let hub = self.hub.clone();
        self.discarding = true;
        let discard = cx.background_spawn({
            let id = id.clone();
            async move { hub.discard_open(&id) }
        });
        cx.spawn(async move |this, cx| {
            let result = discard.await;
            let _ = this.update(cx, |view, cx| {
                if view.draft_id.as_ref() == id {
                    view.discarding = false;
                    match result {
                        Ok(()) => view.closing = true,
                        Err(err) => view.status = err.to_string().into(),
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn send_panel_key(&mut self, key: &str, modifiers: &gpui::Modifiers, cx: &mut Context<Self>) {
        if key == "escape" {
            self.send_panel = SendPanel::Summary;
            return;
        }
        match self.send_panel {
            SendPanel::ConfirmUnlock if key == "y" && !modifiers.modified() => {
                self.send_panel = SendPanel::Summary;
                let result = self.hub.with_session(self.draft_id.as_ref(), |session| {
                    session.release_maybe_sent()?;
                    Ok::<_, String>(session.account_id().clone())
                });
                self.status = match result {
                    Some(Ok(account)) => {
                        cx.global_mut::<SendAttempts>()
                            .clear(self.draft_id.as_ref());
                        self.hub.wake_server_draft(&account);
                        "Draft unlocked".into()
                    }
                    Some(Err(err)) => err.into(),
                    None => "draft is not open".into(),
                };
                cx.notify();
            }
            SendPanel::Details if matches!(key, "j" | "k" | "down" | "up") => {
                let delta = if matches!(key, "j" | "down") {
                    -42.
                } else {
                    42.
                };
                let mut offset = self.send_detail_scroll.offset();
                offset.y =
                    (offset.y + px(delta)).clamp(-self.send_detail_scroll.max_offset().y, px(0.));
                self.send_detail_scroll.set_offset(offset);
            }
            _ => {}
        }
    }

    fn leader_key(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(group) = self.leader else {
            return;
        };
        let next = match (group, key) {
            (LeaderGroup::Root, "backspace") => None,
            (_, "backspace") => Some(LeaderGroup::Root),
            (LeaderGroup::Root, key) => LeaderGroup::GROUPS
                .iter()
                .find_map(|&(binding, _, group)| (key == binding).then_some(group)),
            _ => None,
        };
        self.set_leader(next, cx);
        if let Some(action) = group.action(key) {
            self.run_action(action, cx);
        }
    }

    fn set_leader(&mut self, next: Option<LeaderGroup>, cx: &mut Context<Self>) {
        self.which_timer = None;
        let current = std::mem::replace(&mut self.leader, next);
        if next.is_none() {
            if self.which_visible {
                let now = Instant::now();
                let opacity = motion::progress(self.which_arrival.as_ref(), now);
                self.which_exit = current
                    .zip(self.motion.start(motion::FADE, now))
                    .map(|(group, fade)| (group, fade, opacity));
            }
            self.which_visible = false;
            self.which_arrival = None;
            return;
        }

        self.which_exit = None;
        let delay = self.keymap.which_key_ms;
        if self.which_visible {
            // The new prefix's help is already on screen. End its arrival
            // fade so the next keys are fully readable on this frame.
            self.which_arrival = None;
            return;
        }
        if delay == 0 {
            self.show_which();
            return;
        }
        self.which_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(delay))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.show_which();
                cx.notify();
            });
        }));
    }

    fn show_which(&mut self) {
        self.which_visible = true;
        self.which_arrival = self.motion.start(motion::FADE, Instant::now());
    }

    fn which_frame(&mut self, window: &Window) -> Option<(LeaderGroup, f32)> {
        let now = Instant::now();
        if self.which_visible {
            let opacity = self
                .which_arrival
                .filter(|fade| fade.running(now))
                .map_or(1., |fade| {
                    window.request_animation_frame();
                    fade.progress(now)
                });
            return self.leader.map(|group| (group, opacity));
        }
        if let Some((group, fade, opacity)) = self.which_exit
            && fade.running(now)
        {
            window.request_animation_frame();
            return Some((group, opacity * fade.remaining(now)));
        }
        self.which_exit = None;
        None
    }

    fn header_matches(&self, snap: &Snapshot) -> bool {
        let addresses = match self.field {
            Field::Body => return true,
            Field::Subject => return self.subject_line == snap.subject,
            Field::To => &snap.to,
            Field::Cc => &snap.cc,
            Field::Bcc => &snap.bcc,
        };
        recipient_rows::matches_saved(self.header_text(), addresses)
    }

    fn focus_header(&mut self, field: Field) {
        self.registers.cancel_keys();
        self.field = field;
        self.recipient_selection = field
            .recipient_index()
            .and_then(|_| recipient_rows::first_invalid(self.header_text()));
    }

    fn place_recipient_cursor(&mut self, field: Field, at: usize, cx: &mut Context<Self>) {
        self.cancel_pending_paste();
        if self.preview
            || self.palette.is_some()
            || self.send_panel != SendPanel::Summary
            || self.closing
            || self.discarding
            || self.hub.with_session(self.draft_id.as_ref(), |session| {
                session.send_lock().is_some()
            }) != Some(false)
        {
            return;
        }
        if self.field != field {
            if self.field == Field::Body {
                self.end_insert();
            } else if !self.commit_field(self.field) {
                cx.notify();
                return;
            }
            self.focus_header(field);
            if self.recipient_selection.is_some() {
                self.update_recipient_completion(cx);
                cx.notify();
                return;
            }
        }
        let line = self.header_text();
        let mut at = at.min(line.len());
        while !line.is_char_boundary(at) {
            at -= 1;
        }
        self.recipient_selection = Some(at..at);
        self.touched = true;
        self.update_recipient_completion(cx);
        cx.notify();
    }

    fn header_text(&self) -> &str {
        match self.field {
            Field::To => &self.to_line,
            Field::Cc => &self.cc_line,
            Field::Bcc => &self.bcc_line,
            Field::Subject => &self.subject_line,
            Field::Body => "",
        }
    }

    fn field_key(&mut self, key: &str, typed: Option<&str>) {
        let line = match self.field {
            Field::To => &mut self.to_line,
            Field::Cc => &mut self.cc_line,
            Field::Bcc => &mut self.bcc_line,
            Field::Subject => &mut self.subject_line,
            Field::Body => return,
        };
        match key {
            "tab" | "enter" => {
                let field = self.field;
                if self.commit_field(field) {
                    let next = leave_header(field, &mut self.editor);
                    self.focus_header(next);
                    if next == Field::Body {
                        self.status = "insert".into();
                    }
                }
                return;
            }
            _ if self.field.recipient_index().is_some() => {
                recipient_rows::edit(line, &mut self.recipient_selection, key, typed);
            }
            "backspace" => {
                line.pop();
            }
            _ => {
                let Some(ch) = typed else { return };
                line.push_str(ch);
            }
        }
        // Recipient completion owns unfinished tokens. Only committed
        // recipients are eligible for a server save.
        if self.field == Field::Subject
            && self
                .hub
                .with_session(self.draft_id.as_ref(), |session| {
                    session.set_subject_from_user(self.subject_line.clone());
                    session.arm_outbound(now_ms());
                })
                .is_some()
        {
            self.flush_pending = true;
        }
    }

    fn insert_key(&mut self, key: &str, typed: Option<&str>) {
        match key {
            "escape" => {
                self.editor.mode = Mode::Normal;
                self.push_body();
                self.end_insert();
                self.status = "normal".into();
            }
            "backspace" => {
                self.editor.clamp();
                if self.editor.col == 0 {
                    if self.editor.row > 0 {
                        let current = self.editor.lines.remove(self.editor.row);
                        self.editor.row -= 1;
                        self.editor.col = self.editor.lines[self.editor.row].chars().count();
                        self.editor.lines[self.editor.row].push_str(&current);
                    }
                } else {
                    let line = &mut self.editor.lines[self.editor.row];
                    let byte = byte_index(line, self.editor.col - 1);
                    let next = byte_index(line, self.editor.col);
                    line.replace_range(byte..next, "");
                    self.editor.col -= 1;
                }
                self.push_body();
            }
            "enter" => {
                self.editor.clamp();
                let line = self.editor.lines[self.editor.row].clone();
                let byte = byte_index(&line, self.editor.col);
                let (left, right) = line.split_at(byte);
                self.editor.lines[self.editor.row] = left.to_string();
                self.editor.row += 1;
                self.editor.lines.insert(self.editor.row, right.to_string());
                self.editor.col = 0;
                self.push_body();
            }
            _ => {
                if let Some(ch) = typed {
                    self.editor.clamp();
                    let line = &mut self.editor.lines[self.editor.row];
                    let byte = byte_index(line, self.editor.col);
                    line.insert_str(byte, ch);
                    self.editor.col += ch.chars().count();
                    self.push_body();
                }
            }
        }
    }

    fn write_register(
        &mut self,
        source: registers::Source,
        value: registers::Register,
        cx: &mut Context<Self>,
    ) {
        use registers::{Register, Source};
        if matches!(source, Source::BlackHole | Source::Unsupported) {
            return;
        }
        if matches!(source, Source::Clipboard | Source::Primary) {
            let text = match &value {
                Register::Characterwise(text) => text.clone(),
                Register::Linewise(lines) => format!("{}\n", lines.join("\n")),
            };
            let item = gpui::ClipboardItem::new_string(text);
            match source {
                Source::Clipboard => {
                    cx.write_to_clipboard(item);
                    self.registers.clipboard =
                        Some((crate::platform::clipboard_checkpoint(cx), value.clone()));
                }
                Source::Primary => {
                    cx.write_to_primary(item.clone());
                    self.registers.primary = Some((item, value.clone()));
                }
                Source::Default | Source::Unnamed | Source::BlackHole | Source::Unsupported => {}
            }
        }
        self.registers.clipboard_at_write = Some(crate::platform::clipboard_checkpoint(cx));
        self.registers.unnamed = Some(value);
    }

    fn register_operator(
        &mut self,
        selection: registers::Selection,
        operator: registers::Operator,
        source: registers::Source,
        motion: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        use registers::{Operator, Selection, Source};
        if source == Source::Unsupported {
            return;
        }
        let value = selection.yank(&self.editor.lines);
        if matches!(&value, registers::Register::Characterwise(text) if text.is_empty()) {
            self.editor.mode = Mode::Normal;
            self.editor.anchor = None;
            return;
        }
        self.write_register(source, value, cx);
        if operator == Operator::Delete {
            self.end_insert();
            selection.delete(&mut self.editor);
            self.push_body();
            self.end_insert();
        } else {
            let anchor_row = self.editor.anchor.take().map(|(row, _)| row);
            let (row, col) = match selection {
                Selection::Characters { start, .. } => start,
                Selection::Lines { first, .. } => {
                    // Vim resets the column when the top line is the visual
                    // anchor. When the cursor is already there, it keeps it.
                    let col = if anchor_row == Some(first) {
                        0
                    } else if matches!(motion, Some("gg" | "G")) && first < self.editor.row {
                        registers::first_nonblank(&self.editor.lines[first])
                    } else {
                        self.editor.col
                    };
                    (first, col)
                }
            };
            (self.editor.row, self.editor.col) = (row, col);
            registers::clamp_normal(&mut self.editor);
            self.editor.preferred = self.editor.col;
            self.editor.mode = Mode::Normal;
        }
    }

    fn vim_put(&mut self, repeat: registers::Repeat, cx: &mut Context<Self>) {
        use registers::{Register, Selection, Source};
        if self.paste_locked() {
            return;
        }
        let selected = Selection::visual(&self.editor);
        let value = self.registers.internal(repeat.source, cx).cloned();
        if let Some(value) = value {
            let count = match &value {
                Register::Characterwise(text) => text.len(),
                Register::Linewise(lines) => lines.iter().map(|line| line.len() + 1).sum(),
            };
            let count = repeat.count.min((PASTE_MAX_BYTES / count.max(1)).max(1));
            if let Some(selection) = selected.filter(|_| repeat.put == Put::After) {
                let replaced = selection.yank(&self.editor.lines);
                self.write_register(Source::Default, replaced, cx);
            }
            self.end_insert();
            if selected.is_none() {
                registers::clamp_normal(&mut self.editor);
            }
            registers::put(&mut self.editor, &value, repeat.put, count, selected);
            self.push_body();
            self.end_insert();
            self.status = "".into();
            self.registers.record_put(repeat, selected);
            return;
        }
        let paste = match repeat.source {
            Source::Default => Paste::Rich,
            Source::Unnamed | Source::BlackHole => {
                self.status = "nothing to put".into();
                return;
            }
            Source::Unsupported => return,
            Source::Clipboard => Paste::Plain,
            Source::Primary => Paste::Primary,
        };
        self.paste_counted(paste, repeat.put, repeat.count, Some(repeat), cx);
    }

    fn register_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        use registers::{Operator, Pending, Repeat, Selection, Source};
        if self.editor.mode == Mode::Insert {
            return false;
        }
        if std::mem::take(&mut self.registers.goto) {
            let count = std::mem::take(&mut self.editor.count);
            if key == "g" {
                self.go_to_body_row(registers::go_to_row(count, 0));
            }
            return true;
        }
        if self.registers.naming {
            self.registers.naming = false;
            self.registers.source = match key {
                "+" => Some(Source::Clipboard),
                "*" => Some(Source::Primary),
                "\"" => Some(Source::Unnamed),
                "_" => Some(Source::BlackHole),
                _ => {
                    self.status = format!("register {key} isn't available in compose").into();
                    Some(Source::Unsupported)
                }
            };
            return true;
        }
        if key == "\"" && self.registers.pending.is_none() {
            self.registers.naming = true;
            return true;
        }
        // Let the normal count handler collect decimal prefixes, including
        // a second count after an operator.
        if (key != "0" || self.editor.count > 0)
            && key.len() == 1
            && key.as_bytes()[0].is_ascii_digit()
        {
            return false;
        }
        if let Some(mut pending) = self.registers.pending.take() {
            if !pending.g && key == "g" {
                pending.g = true;
                self.registers.pending = Some(pending);
                return true;
            }
            let motion_count = std::mem::take(&mut self.editor.count);
            let count = if pending.count == 0 && motion_count == 0 {
                0
            } else {
                pending.count.max(1).saturating_mul(motion_count.max(1))
            };
            let motion = if pending.g && key == "g" { "gg" } else { key };
            if !pending.g || key == "g" {
                registers::clamp_normal(&mut self.editor);
                if let Some(selection) =
                    registers::operator_selection(&self.editor, pending.operator, motion, count)
                {
                    self.register_operator(
                        selection,
                        pending.operator,
                        pending.source,
                        Some(motion),
                        cx,
                    );
                }
            }
            return true;
        }
        let source = self.registers.source.take().unwrap_or(Source::Default);
        match key {
            "p" | "P" => {
                let count = self.editor.take_count();
                self.vim_put(
                    Repeat {
                        source,
                        put: if key == "p" { Put::After } else { Put::Before },
                        count,
                    },
                    cx,
                );
            }
            "g" => self.registers.goto = true,
            "." if self.editor.mode == Mode::Normal => {
                let count = self.editor.count;
                self.editor.count = 0;
                if let Some(visual) = self.registers.last_visual_put {
                    registers::clamp_normal(&mut self.editor);
                    let selection = visual.selection(&self.editor);
                    if visual.keep {
                        self.end_insert();
                        selection.delete(&mut self.editor);
                        self.push_body();
                        self.end_insert();
                    } else {
                        self.register_operator(
                            selection,
                            Operator::Delete,
                            Source::Default,
                            None,
                            cx,
                        );
                    }
                    self.registers.last_visual_put = Some(visual);
                } else if let Some(repeat) = self.registers.last_put {
                    self.vim_put(
                        Repeat {
                            count: if count == 0 { repeat.count } else { count },
                            ..repeat
                        },
                        cx,
                    );
                }
            }
            "y" | "d" | "x" => {
                let operator = if key == "y" {
                    Operator::Yank
                } else {
                    Operator::Delete
                };
                let count = std::mem::take(&mut self.editor.count);
                if let Some(selection) = Selection::visual(&self.editor) {
                    self.register_operator(selection, operator, source, None, cx);
                } else if key == "x" {
                    registers::clamp_normal(&mut self.editor);
                    if let Some(selection) =
                        registers::operator_selection(&self.editor, operator, key, count)
                    {
                        self.register_operator(selection, operator, source, Some(key), cx);
                    }
                } else {
                    self.registers.pending = Some(Pending {
                        operator,
                        source,
                        count,
                        g: false,
                    });
                }
            }
            "v" | "V" => {
                let linewise = key == "V";
                if self.editor.mode == Mode::Visual && self.editor.visual_line == linewise {
                    self.editor.mode = Mode::Normal;
                    self.editor.anchor = None;
                } else {
                    if self.editor.mode != Mode::Visual {
                        registers::clamp_normal(&mut self.editor);
                        self.editor.anchor = Some((self.editor.row, self.editor.col));
                        self.editor.preferred = self.editor.col;
                    }
                    self.editor.visual_line = linewise;
                    self.editor.mode = Mode::Visual;
                }
            }
            _ => return false,
        }
        true
    }

    fn normal_key(&mut self, key: &str, typed: Option<&str>) {
        if let Some(bracket) = self.bracket.take() {
            if typed == Some("h") || key == "h" {
                self.goto_hunk(bracket == ']');
            }
            return;
        }
        if matches!(typed, Some("]") | Some("[")) || matches!(key, "]" | "[") {
            self.bracket = typed.or(Some(key)).and_then(|text| text.chars().next());
            return;
        }
        if (key != "0" || self.editor.count > 0)
            && key.chars().all(|ch| ch.is_ascii_digit())
            && let Ok(digit) = key.parse::<usize>()
        {
            self.editor.count = self.editor.count.saturating_mul(10).saturating_add(digit);
            return;
        }
        let requested_count = std::mem::take(&mut self.editor.count);
        let count = requested_count.max(1);
        match key {
            ":" => self.open_palette(),
            "i" => {
                self.editor.mode = Mode::Insert;
                self.status = "insert".into();
            }
            "a" => {
                self.editor.clamp();
                let len = self.editor.lines[self.editor.row].chars().count();
                if self.editor.col < len {
                    self.editor.col += 1;
                }
                self.editor.mode = Mode::Insert;
                self.status = "insert".into();
            }
            "o" => {
                self.editor.row += 1;
                self.editor.lines.insert(self.editor.row, String::new());
                self.editor.col = 0;
                self.editor.mode = Mode::Insert;
                self.push_body();
            }
            "h" | "left" => self.move_col(count, false),
            "l" | "right" => self.move_col(count, true),
            "j" | "down" => self.move_row(count, true),
            "k" | "up" => self.move_row(count, false),
            "0" => {
                self.editor.col = 0;
                self.editor.preferred = 0;
            }
            "^" => self.go_to_body_row(self.editor.row),
            "$" => {
                self.editor.row = self
                    .editor
                    .row
                    .saturating_add(count - 1)
                    .min(self.editor.lines.len() - 1);
                let end = self.editor.lines[self.editor.row].chars().count();
                self.editor.col = end.saturating_sub(usize::from(self.editor.mode == Mode::Normal));
                self.editor.preferred = self.editor.col;
            }
            "w" => self.word(count, true),
            "b" => self.word(count, false),
            "G" => self.go_to_body_row(registers::go_to_row(
                requested_count,
                self.editor.lines.len() - 1,
            )),
            "u" => self.undo(),
            "tab" => {
                self.focus_header(Field::To);
                self.status = "".into();
            }
            _ => {
                let _ = typed;
            }
        }
    }

    fn visual_key(&mut self, key: &str) {
        match key {
            "h" | "l" | "j" | "k" | "left" | "right" | "up" | "down" | "0" | "w" | "b" | "g"
            | "G" | "^" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" => {
                self.normal_key(key, None);
                registers::clamp_normal(&mut self.editor);
            }
            "$" => self.normal_key(key, None),
            _ => {}
        }
    }

    fn go_to_body_row(&mut self, row: usize) {
        self.editor.row = row.min(self.editor.lines.len() - 1);
        self.editor.col = registers::first_nonblank(&self.editor.lines[self.editor.row]);
        self.editor.preferred = self.editor.col;
    }

    fn move_col(&mut self, count: usize, right: bool) {
        self.editor.col = if right {
            self.editor.col.saturating_add(count)
        } else {
            self.editor.col.saturating_sub(count)
        };
        registers::clamp_normal(&mut self.editor);
        self.editor.preferred = self.editor.col;
    }

    fn move_row(&mut self, count: usize, down: bool) {
        self.editor.row = if down {
            self.editor.row.saturating_add(count)
        } else {
            self.editor.row.saturating_sub(count)
        };
        self.editor.col = self.editor.preferred;
        registers::clamp_normal(&mut self.editor);
    }

    fn word(&mut self, count: usize, forward: bool) {
        registers::clamp_normal(&mut self.editor);
        let mut position = (self.editor.row, self.editor.col);
        for _ in 0..count {
            let next = registers::word(&self.editor.lines, position, forward);
            if next == position {
                break;
            }
            position = next;
        }
        (self.editor.row, self.editor.col) = position;
        registers::clamp_normal(&mut self.editor);
        self.editor.preferred = self.editor.col;
    }
}

impl Render for ComposeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(frames) = &self.frames {
            frames.borrow_mut().render_started(
                Instant::now(),
                self.recipients.animating()
                    || self.quote_glide.is_some()
                    || self.quote_reveal.is_some()
                    || self.body_list.animating(),
            );
        }
        self.sync_from_hub();
        self.update_recipient_completion(cx);
        if self.closing {
            window.remove_window();
        }
        let attempt = cx
            .global::<SendAttempts>()
            .failure(self.draft_id.as_ref())
            .cloned();
        if self.send_check.is_none() {
            self.refresh_send_availability(cx);
        }
        let which = self.which_frame(window);
        let palette_opacity = self.palette_opacity(window);
        window.focus(&self.focus, cx);
        let motion = self.motion;
        let display = &mut self.identity_display;
        let (mut snap, mut lock, reply_check, can_pick_from, kept_signature) = self
            .hub
            .with_session(self.draft_id.as_ref(), |session| {
                let snap = session.snapshot();
                let check = snap.reply_to_unverified.then(|| {
                    if snap
                        .reply_context
                        .as_ref()
                        .is_some_and(|parent| parent.reply_to.is_some())
                    {
                        ReplyCheck::Verified
                    } else if let Some(parent) = snap.in_reply_to.as_deref() {
                        cx.global::<ReplyChecks>()
                            .for_draft(session.account_id(), parent)
                    } else {
                        ReplyCheck::Waiting
                    }
                });
                let lock = session.send_lock();
                let can_pick = lock.is_none() && identity::can_pick(session, &snap.from);
                let default = session.identities().first().is_none_or(|identity| {
                    fell_core::compose::email_of(&snap.from)
                        .is_some_and(|email| identity.address.eq_ignore_ascii_case(&email))
                });
                let kept = display.update(
                    &snap.from,
                    default,
                    session.managed_signature(),
                    &snap.body,
                    motion,
                    window,
                );
                (snap, lock, check, can_pick, kept)
            })
            .unwrap_or_else(|| {
                let snap = empty_snapshot(self.draft_id.as_ref());
                display.update(&snap.from, true, None, &snap.body, motion, window);
                (snap, None, None, false, false)
            });
        if kept_signature {
            cx.spawn(async |this, cx| {
                cx.background_executor().timer(identity::NOTICE_HOLD).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
        // The inbox gets a chance to lay out the reply before we close.
        // Keep the in-flight footer until it takes over.
        if self.close_on_send
            && (self.closing || self.sending.as_deref() == Some(self.draft_id.as_ref()))
            && lock == Some(SendLock::Sent)
        {
            lock = Some(SendLock::InFlight);
            snap.send_block = Some(SendLock::InFlight.reason().into());
        }
        if self.send_feedback.readiness.is_some() && lock.is_none() {
            snap.send_block = Some(SEND_UNAVAILABLE.into());
        }
        let colors = self.colors();
        let ui_family = self
            .look
            .as_ref()
            .and_then(|theme| theme.ui_family.clone())
            .unwrap_or_else(|| crate::theme::DEFAULT_UI_FAMILY.into());
        let wide = window.viewport_size().width > px(640.);
        let now = self.advance_quote_reveal(Instant::now());
        if self.quote_reveal.is_some() {
            window.request_animation_frame();
        }
        // A closing panel keeps its open layout while it eases shut.
        self.quote_capped = (self.quote_open || self.quote_reveal.is_some())
            && stored_quote(&snap).is_some()
            && (!wide || snap.structured_quote.is_some());
        if !self.quote_capped {
            self.quote_glide = None;
        } else if let Some(glide) = self.quote_glide {
            let now = Instant::now();
            let offset = if self.motion.enabled() && glide.running(now) {
                window.request_animation_frame();
                glide.value(now)
            } else {
                self.quote_glide = None;
                glide.to
            };
            self.quote_scroll
                .set_offset(gpui::point(px(0.), px(offset)));
        }
        let recipient_theme = self.look.as_ref().unwrap_or_else(|| {
            crate::theme::builtin_for_compose(matches!(self.theme, ThemeKind::Dark))
        });
        let overlay = self.recipient_overlay(window, cx, recipient_theme);
        let feedback = self.send_feedback.feedback(lock, attempt.as_ref());
        if (self.send_panel == SendPanel::ConfirmUnlock && lock != Some(SendLock::MaybeSent))
            || (self.send_panel == SendPanel::Details
                && feedback
                    .as_ref()
                    .is_none_or(|feedback| feedback.detail().is_none()))
        {
            self.send_panel = SendPanel::Summary;
        }
        self.editor.caret_hidden =
            self.field != Field::Body || lock.is_some() || self.send_panel != SendPanel::Summary;
        let show_status = self.send_panel == SendPanel::Summary
            && (!matches!(lock, Some(SendLock::MaybeSent | SendLock::Sent))
                || !idle_status(&self.status));
        let palette_help = match (
            lock,
            feedback
                .as_ref()
                .is_some_and(|feedback| feedback.detail().is_some()),
        ) {
            (Some(SendLock::MaybeSent), true) => "details · unlock · q close",
            (Some(SendLock::MaybeSent), false) => "unlock · q close",
            (Some(_), _) => "q close",
            (None, true) if attempt.is_some() => "details · dismiss · send · q close",
            (None, true) => {
                "details · send · preview · raw · quote · theme · keep · reject · undo · paste · paste plain · diagnostic log"
            }
            (None, false) => {
                "send · preview · raw · quote · theme · keep · reject · undo · paste · paste plain · diagnostic log"
            }
        };
        let mode = match self.editor.mode {
            // A locked draft has no editing mode.
            _ if matches!(lock, Some(SendLock::MaybeSent | SendLock::Sent)) => "",
            // A header field takes typing as insert mode does.
            _ if self.field != Field::Body => "insert",
            Mode::Normal => "normal",
            Mode::Insert => "insert",
            Mode::Visual if self.editor.visual_line => "visual line",
            Mode::Visual => "visual",
        };
        // The mode word says it all; how to change mode is not news.
        let mut hint: SharedString = if let Some(group) = self.leader {
            group.prefix(&self.keymap).into()
        } else if idle_status(&self.status) {
            self.recipient_errors
                .iter()
                .flatten()
                .next()
                .map(|error| error.message.clone())
                .unwrap_or_default()
        } else {
            self.status.clone()
        };
        let notice_opacity = self
            .identity_display
            .kept_opacity(self.motion, window)
            .filter(|_| idle_status(&hint));
        if notice_opacity.is_some() {
            hint = identity::KEPT_SIGNATURE.into();
        }
        let header_matches = self.header_matches(&snap);
        let save_exit = &mut self.draft_save_exit;
        let motion = self.motion;
        let draft_save = self.draft_save.and_then(|(revision, status, fade)| {
            if lock.is_some() {
                return None;
            }
            let now = Instant::now();
            if revision == snap.revision && header_matches {
                *save_exit = None;
                let opacity = fade.map_or(1., |fade| {
                    if fade.running(now) {
                        window.request_animation_frame();
                    }
                    fade.progress(now)
                });
                return Some((status, opacity));
            }
            if status.warning().is_some() {
                return Some((DraftSaveStatus::ServerRetrying, 1.));
            }
            if !motion.enabled() {
                return None;
            }
            let exit = save_exit.get_or_insert_with(|| Transition::new(now, motion::FADE));
            if exit.running(now) {
                window.request_animation_frame();
                return Some((status, exit.remaining(now)));
            }
            None
        });
        if !self.closing && self.announced_shown.as_ref() != Some(&self.draft_id) {
            let draft = self.draft_id.clone();
            self.announced_shown = Some(draft.clone());
            window.on_next_frame(move |_, cx| crate::view::compose_draft_shown(&draft, cx));
        }
        let mono = self
            .look
            .as_ref()
            .and_then(|theme| theme.mono_family.clone());
        let can_pick_from = can_pick_from && lock.is_none();
        let title = if snap.send_requested_by.is_some() {
            "Review and send"
        } else {
            "Compose"
        };
        let attribution = snap
            .send_requested_by
            .as_deref()
            .map(|agent| format!("asked by {}", agent_label(agent)));
        let (header_layout, attribution) = identity::header_layout(
            window,
            title,
            attribution.as_deref(),
            self.ui_px,
            &ui_family,
            can_pick_from,
        );
        let from_label = self.identity_display.label(
            recipient_theme,
            window,
            header_layout,
            self.ui_px,
            &ui_family,
            can_pick_from,
        );
        let from_picker = self.identity_picker_view(recipient_theme, &ui_family, window, cx);
        let from_active = self
            .from_picker
            .as_ref()
            .is_some_and(identity::Picker::active);
        let palette = palette_opacity.and_then(|opacity| {
            let query = self
                .palette
                .as_deref()
                .or_else(|| self.palette_exit.as_ref().map(|(query, _)| query.as_str()))?;
            let panel = palette_view(
                query,
                palette_help,
                matches!(lock, None | Some(SendLock::MaybeSent)),
                can_pick_from,
                colors,
            )
            .when(self.recipients.has_matches(), |panel| {
                panel.child(div().text_sm().child("Complete recipient"))
            });
            Some(
                deferred(elevation::panel(panel, recipient_theme).opacity(opacity))
                    .with_priority(3),
            )
        });
        // Draw one backdrop during handoffs even when the outgoing panel
        // is still fading. The incoming panel paints above the outgoing one.
        let picker_opacity = from_picker.as_ref().map(|(_, opacity)| *opacity);
        let modal_opacity = picker_opacity.unwrap_or(0.) + palette_opacity.unwrap_or(0.);
        let unlocking = self.send_panel == SendPanel::ConfirmUnlock;
        // Preview and Unlock already cover the editor with their backdrop.
        let modal_backdrop = (modal_opacity > 0. && !self.preview && !unlocking).then(|| {
            deferred(elevation::backdrop(recipient_theme, modal_opacity)).with_priority(2)
        });
        let from_backdrop = from_active.then(|| {
            div().absolute().inset_0().occlude().on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.close_identity_picker();
                    cx.notify();
                }),
            )
        });
        let feedback = feedback.map(|feedback| {
            send_feedback_view(feedback, self.send_panel, &self.send_detail_scroll, colors)
                .shadow(vec![elevation::shadow(recipient_theme, 1.)])
        });
        let unlock_backdrop = unlocking.then(|| elevation::backdrop(recipient_theme, 1.));
        let preview = self
            .preview
            .then(|| preview_panel(&snap, colors, self.ui_px, recipient_theme));
        let preview_backdrop =
            (self.preview && !unlocking).then(|| elevation::backdrop(recipient_theme, 1.));
        let which = which.map(|(group, opacity)| {
            let panel = which_key(
                colors,
                window.viewport_size().width,
                self.preview,
                group,
                &self.keymap,
            );
            deferred(elevation::panel(panel, recipient_theme).opacity(opacity)).with_priority(1)
        });
        let notice_shadow =
            notice_opacity.map(|opacity| elevation::shadow(recipient_theme, opacity));
        let body = self.body_view(&snap, colors, &ui_family, cx);
        let frame = self
            .matches_send_snapshot(&snap)
            .then(|| snap.frame.clone());
        let painted = self.painted_frame.clone();
        let hub = self.hub.clone();
        let draft = self.draft_id.clone();
        let compose = cx.weak_entity();
        div()
            .id("compose")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if let Some(frames) = &this.frames {
                    frames.borrow_mut().key(
                        std::time::Instant::now(),
                        event.keystroke.unparse(gpui::OperatingSystem::Linux),
                    );
                }
                this.on_key(event, cx);
                this.update_recipient_completion(cx);
                // Every key can change what is on screen (cursor, focused
                // edit, status), not only the ones that touch the draft.
                cx.notify();
            }))
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .bg(rgb(colors.bg))
            .text_color(rgb(colors.fg))
            .text_size(px(self.ui_px))
            .font_weight(FontWeight(400.))
            .font_family(ui_family.clone())
            .when(!self.preview, |root| {
                // The body-only HTML preview can cover the recipient fields.
                root.child(
                    gpui::canvas(
                        |_, _, _| (),
                        move |_, _, window, cx| {
                            let seen = frame.filter(|frame| {
                                hub.with_session(&draft, |session| session.mark_frame_seen(frame))
                                    == Some(true)
                            });
                            let mut painted = painted.borrow_mut();
                            let refresh = seen.is_some() && *painted != seen;
                            *painted = seen;
                            if refresh {
                                // The footer was built before this frame was accepted.
                                window.defer(cx, move |_, cx| {
                                    let _ = compose.update(cx, |_, cx| cx.notify());
                                });
                            }
                        },
                    )
                    .absolute()
                    .size_0(),
                )
            })
            .when_some(self.frames.clone(), |root, frames| {
                let paint = frames.clone();
                root.child(
                    gpui::canvas(
                        move |_, _, _| frames.borrow_mut().mark(0, std::time::Instant::now()),
                        move |_, _, _, _| paint.borrow_mut().mark(2, std::time::Instant::now()),
                    )
                    .absolute()
                    .size_0(),
                )
            })
            .child(
                header(
                    title,
                    attribution,
                    from_label,
                    header_layout,
                    colors,
                    can_pick_from,
                    cx,
                )
                .flex_shrink_0(),
            )
            // Everything between the header and the Attachments divider:
            // the HTML preview panel covers exactly this, so it never ends
            // partway into a row below.
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.))
                    .child(
                        self.fields_view(
                            &snap,
                            colors,
                            wide,
                            window,
                            &ui_family,
                            reply_check,
                            overlay,
                            cx.entity().downgrade(),
                        )
                        .flex_shrink_0(),
                    )
                    .child(body)
                    .children(
                        self.quote_view(&snap, colors, window, now, cx)
                            .map(|quote| quote.flex_shrink_0()),
                    )
                    .children(preview)
                    .children(from_picker.map(|(panel, _)| {
                        deferred(panel).with_priority(if from_active { 4 } else { 3 })
                    }))
                    .children(which),
            )
            .child(attachment_row(&snap, colors, wide).flex_shrink_0())
            .children(unlock_backdrop)
            .children(feedback)
            .children(show_status.then(|| {
                status_bar(
                    ComposeStatus {
                        keymap: &self.keymap,
                        mode,
                        note: &hint,
                        notice_opacity,
                        draft_save,
                        invalid_recipients: self.recipient_errors.iter().any(Option::is_some),
                        ui_px: self.ui_px,
                        hidden_fresh: self
                            .recipient_heights
                            .iter()
                            .map(|row| row.hidden_fresh)
                            .sum(),
                    },
                    &snap,
                    self.send_tried,
                    colors,
                    f32::from(window.viewport_size().width),
                    &|text, size| {
                        text_px(window, text, size, mono.as_deref().unwrap_or(&ui_family))
                    },
                )
                .flex_shrink_0()
                .when_some(notice_shadow, |bar, shadow| bar.shadow(vec![shadow]))
                .when_some(mono, |bar, family| bar.font_family(family))
            }))
            .children(preview_backdrop)
            .children(from_backdrop)
            .children(modal_backdrop)
            .children(palette)
            .when_some(self.frames.clone(), |root, frames| {
                frames.borrow_mut().built(std::time::Instant::now());
                let prepaint = frames.clone();
                root.child(
                    gpui::canvas(
                        move |_, _, _| prepaint.borrow_mut().mark(1, std::time::Instant::now()),
                        move |_, _, _, _| frames.borrow_mut().painted(std::time::Instant::now()),
                    )
                    .absolute()
                    .size_0(),
                )
            })
    }
}

impl ComposeView {
    #[allow(clippy::too_many_arguments)]
    fn fields_view(
        &mut self,
        snap: &Snapshot,
        colors: Palette,
        wide: bool,
        window: &mut Window,
        family: &str,
        reply_check: Option<ReplyCheck>,
        overlay: Option<(Field, gpui::Div, bool)>,
        view: gpui::WeakEntity<Self>,
    ) -> gpui::Div {
        let mut overlay = overlay;
        let mut overlay_for = |field| {
            if overlay
                .as_ref()
                .is_some_and(|(anchor, _, _)| *anchor == field)
            {
                overlay.take().map(|(_, popup, closing)| (popup, closing))
            } else {
                None
            }
        };
        let layout = FieldLayout::new(window.viewport_size().width, self.ui_px);
        let motion = self.motion;
        let now = Instant::now();
        let missing_to =
            shown_send_block(snap, self.send_tried).map(String::as_str) == Some(NO_RECIPIENT);
        let ([to, cc, bcc, subject, to_error], animating) =
            self.field_focus.frame(self.field, missing_to, motion, now);
        if animating {
            window.request_animation_frame();
        }
        let mut column = div()
            .flex()
            .flex_col()
            .bg(rgb(colors.panel))
            .px(px(FIELDS_PADDING))
            .py_1();
        let redirects = redirects(snap);
        // A context row's subject gives way, with an ellipsis, so who and
        // when stay on one line at any width.
        // Leave a margin since the shaped width runs under the painted width.
        let row_px = f32::from(layout.value_width(window.viewport_size().width)) - space::XL;
        let none = HashSet::new();
        let to_label = motion::mix(colors.muted, colors.error, to_error);
        for (index, (field, label, value, addresses, redirects, opacity)) in [
            (Field::To, "To", &self.to_line, &snap.to, &redirects, to),
            (Field::Cc, "Cc", &self.cc_line, &snap.cc, &none, cc),
            (Field::Bcc, "Bcc", &self.bcc_line, &snap.bcc, &none, bcc),
        ]
        .into_iter()
        .enumerate()
        {
            let active = self.field == field;
            let selection = active.then(|| {
                self.recipient_selection
                    .clone()
                    .unwrap_or(value.len()..value.len())
            });
            let edited = (active || self.recipient_errors[index].is_some())
                .then(|| {
                    self.hub.with_session(self.draft_id.as_ref(), |session| {
                        recipient_rows::tokens(value)
                            .filter_map(|(_, raw)| {
                                let raw = raw.trim();
                                recipient_rows::complete_mailbox(raw)?;
                                Some(session.address_view(raw))
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .flatten();
            let view = view.clone();
            let shown = recipient_rows::value_view(
                label,
                recipient_rows::RecipientLine {
                    value,
                    saved: edited.as_deref().unwrap_or(addresses),
                    redirects,
                    placeholder_opacity: opacity,
                    selection,
                    show_errors: self.recipient_errors[index].is_some() || !snap.issues.is_empty(),
                },
                colors,
                wide,
                family,
                self.ui_px,
                &mut self.recipient_heights[index],
                motion,
                now,
                window,
                move |at, middle, cx| {
                    let _ = view.update(cx, |compose, cx| {
                        compose.place_recipient_cursor(field, at, cx);
                        if middle && compose.field == field {
                            compose.paste_primary(cx);
                        }
                    });
                },
            );
            let overlay = overlay_for(field).map(|(popup, closing)| {
                let growth = if closing {
                    self.recipient_heights[index].remaining_growth(now)
                } else {
                    px(0.)
                };
                deferred(
                    div()
                        .absolute()
                        .left_0()
                        .top(gpui::relative(1.))
                        .mt(px(space::XS) + growth)
                        .w_full()
                        .child(popup),
                )
            });
            column = column.child(field_row(
                label,
                if field == Field::To {
                    to_label
                } else {
                    colors.muted
                },
                opacity,
                colors,
                layout,
                shown,
                overlay,
            ));
        }
        let fit = |who: &str, what: &str, when: &str| {
            let room = row_px
                - text_px(window, who, self.ui_px, family)
                - text_px(window, when, self.ui_px, family);
            fit_px(what, room, &|text| {
                text_px(window, text, self.ui_px, family)
            })
        };
        column
            .child(
                field_row(
                    "Subject",
                    colors.muted,
                    subject,
                    colors,
                    layout,
                    subject_value(
                        &self.subject_line,
                        self.field == Field::Subject,
                        subject,
                        colors,
                    ),
                    None,
                )
                .on_mouse_down(gpui::MouseButton::Middle, {
                    let view = view.clone();
                    move |_, _, cx| {
                        cx.stop_propagation();
                        let _ = view.update(cx, |compose, cx| {
                            if compose.move_focus_for_paste(Field::Subject, cx) {
                                compose.paste_primary(cx);
                            }
                        });
                    }
                }),
            )
            // An agent's draft always says whether it answers another message.
            .when(
                snap.send_requested_by.is_some()
                    || snap.reply_context.is_some()
                    || snap
                        .in_reply_to
                        .as_deref()
                        .is_some_and(|id| !id.trim().is_empty()),
                |column| column.child(reply_row(snap, &redirects, colors, layout, &fit)),
            )
            .children(reply_check.map(|check| reply_to_notice(check, colors)))
            .children(snap.forwarded.as_ref().map(|forward| {
                let who = display_safe(&forward.sender);
                let when = forward.date_wall.map(|wall| {
                    let date = wall - crate::present::local_offset(wall);
                    format!(
                        "\u{a0}({})",
                        crate::present::relative_date(now_unix_secs(), date)
                    )
                });
                let what = fit(
                    &who,
                    &dot_before(&display_safe(&forward.subject)),
                    when.as_deref().unwrap_or(""),
                );
                context_row("Forwarding", &who, &what, when, colors, layout)
            }))
            .children(if !snap.hunks.is_empty() {
                // The row, less the fields' padding, the bar's own padding
                // and rule, and a margin for the shaped width running
                // under the painted.
                let room =
                    f32::from(window.viewport_size().width) - 2. * FIELDS_PADDING - 8.0 - 2.0 - 6.0;
                let measure = |text: &str| text_px(window, text, self.ui_px, family);
                Some(hunk_banner(snap, self.focused_hunk, colors, room, &measure))
            } else if snap.send_requested_by.is_some() {
                // The row stays, so an edit arriving later does not push the
                // message down under the reader.
                Some(
                    review_strip()
                        .border_color(rgb(colors.panel))
                        .text_color(rgb(colors.dim))
                        .child("no agent edits to review"),
                )
            } else {
                None
            })
    }

    fn body_view(
        &mut self,
        snap: &Snapshot,
        colors: Palette,
        family: &str,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let mut column = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .overflow_hidden();
        for issue in &snap.issues {
            column = column.child(div().px_5().text_sm().text_color(rgb(colors.error)).child(
                if issue.missing_attachment.is_some() {
                    format!(
                        "{} · attach it again or remove the reference",
                        issue.message
                    )
                } else if issue.line == 0 {
                    issue.message.clone()
                } else {
                    format!("line {}: {}", issue.line, issue.message)
                },
            ));
        }
        for notice in &snap.notices {
            column = column.child(
                div()
                    .px_5()
                    .text_sm()
                    .text_color(rgb(colors.dim))
                    .child(notice.clone()),
            );
        }
        column.child(self.body_area(snap, colors, family, cx))
    }

    fn body_area(
        &self,
        snap: &Snapshot,
        colors: Palette,
        family: &str,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let list = self
            .body_list
            .render(self, snap, family, colors, cx.weak_entity());
        div()
            .id("compose-body")
            .on_mouse_down(
                gpui::MouseButton::Middle,
                cx.listener(|this, _, _, cx| {
                    if this.move_focus_for_paste(Field::Body, cx) {
                        this.paste_primary(cx);
                    }
                }),
            )
            .text_size(px(self.ui_px))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .px_5()
            .child(list)
    }

    /// The quoted part stored on the draft. Absent when nothing is quoted.
    fn quote_view(
        &self,
        snap: &Snapshot,
        colors: Palette,
        window: &Window,
        now: Instant,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let html = stored_quote(snap)?;
        let what = if snap.forwarded.is_some() {
            "Forwarded message"
        } else if snap.quoted_excerpt {
            "Quoted selection"
        } else {
            "Quoted original"
        };
        let toggle = if self.quote_open { "hide" } else { "show" };
        let label = match snap.quoted_excerpt_lines {
            Some(count) => {
                let lines = if count == 1 { "line" } else { "lines" };
                format!("{what}  ·  {count} {lines}  ·  Space m q {toggle}")
            }
            None => format!("{what}  ·  Space m q {toggle}"),
        };
        let mut block = div()
            .px_5()
            .py_2()
            .text_color(rgb(colors.fg))
            .border_t_1()
            .border_color(rgb(colors.rule))
            .child(label);
        let revealing = self.quote_reveal.filter(|reveal| reveal.running(now));
        if self.quote_open || revealing.is_some() {
            let mut paint = Paint::compose(Links::Target, self.ui_px);
            paint.mono_family = self
                .look
                .as_ref()
                .and_then(|theme| theme.mono_family.as_deref());
            let quote = if let Some(document) = &snap.structured_quote {
                render_structured_quote(document, window, paint, colors)
            } else {
                render_doc(&html_to_doc(html), Path::new(""), paint, colors)
            };
            let content = if self.quote_capped {
                let fraction = if window.viewport_size().width > px(640.) {
                    0.48
                } else {
                    0.3
                };
                let height = window.viewport_size().height * fraction;
                let scroll = self.quote_scroll.clone();
                div()
                    .relative()
                    .child(
                        div()
                            .id("compose-quote")
                            .max_h(height)
                            .overflow_y_scroll()
                            .track_scroll(&self.quote_scroll)
                            .on_scroll(cx.listener(|this, _, _, _| {
                                this.quote_glide = None;
                            }))
                            .child(quote),
                    )
                    .children(
                        [true, false].map(|top| quote_scroll_fade(scroll.clone(), colors.bg, top)),
                    )
            } else {
                quote
            };
            let measured = self.quote_height.clone();
            let content = div().relative().flex_shrink_0().child(content).child(
                gpui::canvas(
                    move |bounds, _, _| measured.set(f32::from(bounds.size.height)),
                    |_, (), _, _| (),
                )
                .absolute()
                .inset_0(),
            );
            block = block.child(match revealing {
                // Grow or shrink from the label down, fading with it. The
                // editor above gives up or takes back the same space.
                Some(reveal) => {
                    let fraction = reveal.fraction(now);
                    div()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .h(px(self.quote_height.get().max(0.) * fraction))
                        .opacity(reveal.opacity(now))
                        .child(content)
                }
                None => content,
            });
        }
        Some(block)
    }

    fn page_quote(&mut self, down: bool) {
        let measured = f32::from(self.quote_scroll.offset().y);
        let end = self.quote_glide.map_or(measured, |glide| glide.to);
        let half = f32::from(self.quote_scroll.bounds().size.height) / 2.;
        let max = f32::from(self.quote_scroll.max_offset().y);
        let target = (end + if down { -half } else { half }).clamp(-max, 0.);
        self.quote_glide = Glide::start(
            &self.motion,
            measured,
            target,
            max,
            motion::SLIDE,
            Instant::now(),
        );
        if self.quote_glide.is_none() {
            self.quote_scroll
                .set_offset(gpui::point(px(0.), px(target)));
        }
    }

    /// Motion time for this frame. A reveal waiting on its first
    /// measurement starts on the first frame that has one; one that has
    /// finished ends.
    fn advance_quote_reveal(&mut self, real: Instant) -> Instant {
        let now = if let Some(reveal) = &mut self.quote_reveal {
            let now = self.quote_clock.frame(real);
            let height = self.quote_height.get();
            if reveal.waiting {
                if height < 0. {
                    // This frame lays the quote out unseen; the reveal
                    // counts from here, and the clock caps how far the next
                    // frame gets.
                    reveal.transition = Transition::new(now, reveal.duration);
                } else {
                    reveal.waiting = false;
                    reveal.gentle = height > motion::LONG_GLIDE_PX;
                }
            }
            if !reveal.running(now) {
                self.quote_reveal = None;
                self.quote_clock.idle();
            }
            now
        } else {
            self.quote_clock.idle();
            real
        };
        // What this frame draws, so a toggle starts from it.
        let (fraction, opacity) = match self.quote_reveal {
            Some(reveal) => (reveal.fraction(now), reveal.opacity(now)),
            None => {
                let open = f32::from(u8::from(self.quote_open));
                (open, open)
            }
        };
        self.quote_drawn.set(fraction);
        self.quote_drawn_opacity.set(opacity);
        now
    }

    /// How far the quote panel is open: 0 shut, 1 open.
    #[cfg(test)]
    fn quote_fraction(&self, now: Instant) -> f32 {
        match self.quote_reveal {
            Some(reveal) if reveal.running(now) => reveal.fraction(now),
            _ => f32::from(u8::from(self.quote_open)),
        }
    }

    fn toggle_quote(&mut self) {
        let id = self.draft_id.to_string();
        let quoted = self
            .hub
            .with_session(&id, |session| stored_quote(&session.snapshot()).is_some())
            .unwrap_or(false);
        self.quote_glide = None;
        if quoted {
            let now = self.quote_clock.now();
            // From what is on screen, whether or not a reveal is running.
            let from = self.quote_drawn.get();
            let from_opacity = self.quote_drawn_opacity.get();
            self.quote_open = !self.quote_open;
            if self.quote_open && from == 0. {
                self.quote_scroll = gpui::ScrollHandle::new();
                // Measure this quote before it starts to grow.
                self.quote_height.set(-1.);
            }
            let (to, duration) = if self.quote_open {
                (1., motion::SLIDE)
            } else {
                (0., motion::FADE)
            };
            let waiting = self.quote_open && self.quote_height.get() < 0.;
            let gentle = self.quote_height.get() > motion::LONG_GLIDE_PX;
            self.quote_reveal = (from != to)
                .then(|| self.motion.start(duration, now))
                .flatten()
                .map(|transition| QuoteReveal {
                    from,
                    to,
                    from_opacity,
                    duration,
                    transition,
                    waiting,
                    gentle,
                });
            self.status = if self.quote_open {
                "quote shown"
            } else {
                "quote hidden"
            }
            .into();
        } else {
            self.quote_open = false;
            self.status = "nothing quoted".into();
        }
    }
}

impl Drop for ComposeView {
    fn drop(&mut self) {
        release_previews(&self.folder);
    }
}

/// Why a send from the editor did not finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendFailure {
    /// Another send of this draft is running, or one went or may have gone out.
    Locked(SendLock),
    /// Nothing was transmitted. The draft can be sent again.
    NotSent(String),
    /// SMTP authentication rejected the configured credentials.
    CredentialsRejected(String),
    /// The local account settings need attention before this draft can send.
    Unavailable(AccountConfigError),
    /// The connection failed after the server had the whole message. The
    /// draft stays locked so it is not sent twice.
    MaybeSent(String),
}

impl SendFailure {
    fn from_core(err: fell_core::Error) -> Self {
        match err {
            fell_core::Error::SendUncertain(detail) => Self::MaybeSent(detail),
            fell_core::Error::SmtpCredentialsRejected(detail) => Self::CredentialsRejected(detail),
            other => Self::NotSent(other.to_string()),
        }
    }
}

impl std::fmt::Display for SendFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Locked(lock) => f.write_str(lock.reason()),
            Self::NotSent(detail) => write!(f, "Not sent: {detail}"),
            Self::CredentialsRejected(_) => write!(f, "SMTP sign-in failed. {SMTP_AUTH_RECOVERY}"),
            Self::Unavailable(error) => write!(f, "Not sent. {error}. {}", error.recovery),
            Self::MaybeSent(detail) => {
                write!(
                    f,
                    "May have been sent. {detail}. Check Sent for a matching copy. A missing copy leaves delivery unknown."
                )
            }
        }
    }
}

/// What the compose window does once a send of `sent` finished, while it
/// shows `on_screen`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SendEnd {
    /// The window's new status line. `None` leaves the draft on screen alone.
    pub status: Option<String>,
    /// The window shows sent mail.
    pub sent: bool,
    /// Close the window: it shows the draft that went out.
    pub close: bool,
}

/// Said when a send went out but the mailbox could not record it.
const SENT_UNRECORDED: &str =
    "Sent; the mailbox did not record it, so this draft will read as possibly sent";

const SMTP_AUTH_RECOVERY: &str =
    "Update the account password and run fell account check before retrying.";

/// The window is one, and `c`, Enter or an agent's `request_send` can move
/// it to another draft while a send is still in flight. Only the draft that
/// was sent is closed, and its outcome reaches the inbox even when the
/// window no longer shows it.
pub(crate) fn finish_send(
    hub: &DraftHub,
    sent: &str,
    on_screen: &str,
    close_on_send: bool,
    outcome: &Result<fell_core::SentMessage, SendFailure>,
) -> SendEnd {
    if sent != on_screen {
        hub.report_send(sent, send_failure_line(hub, sent, outcome).as_deref());
        return SendEnd {
            status: None,
            sent: false,
            close: false,
        };
    }
    match outcome {
        Ok(_) => {
            let unrecorded = send_unrecorded(hub, sent);
            // Back to the inbox, which says it was sent. A send the mailbox
            // did not record keeps the window, so the person reads why.
            let close = close_on_send && !unrecorded;
            if close {
                hub.note_hidden(sent);
            }
            SendEnd {
                status: Some(
                    if unrecorded {
                        SENT_UNRECORDED
                    } else {
                        "Sent from the editor"
                    }
                    .into(),
                ),
                sent: true,
                close,
            }
        }
        Err(err) => SendEnd {
            status: Some(err.to_string()),
            sent: matches!(err, SendFailure::MaybeSent(_)),
            close: false,
        },
    }
}

/// The mailbox could not record how the send of `id` ended.
fn send_unrecorded(hub: &DraftHub, id: &str) -> bool {
    hub.with_session(id, |session| {
        session
            .snapshot()
            .notices
            .iter()
            .any(|notice| notice.starts_with("could not record how this send ended"))
    })
    .unwrap_or(false)
}

/// What went wrong with a send of `id`, for the inbox. `None` for a send
/// that went out and was recorded.
fn send_failure_line(
    hub: &DraftHub,
    id: &str,
    outcome: &Result<fell_core::SentMessage, SendFailure>,
) -> Option<String> {
    match outcome {
        // Worded as the inbox's other notices are: lowercase, outcome first.
        Ok(_) if send_unrecorded(hub, id) => Some(
            "sent  ·  the mailbox did not record it, so this draft reads as possibly sent".into(),
        ),
        Ok(_) => None,
        Err(_)
            if hub.with_session(id, |session| session.send_lock())
                == Some(Some(SendLock::Sent)) =>
        {
            None
        }
        Err(SendFailure::MaybeSent(_)) => Some(fell_core::compose::MAYBE_SENT_NOTICE.into()),
        Err(SendFailure::NotSent(detail)) => Some(format!("not sent  ·  {detail}")),
        Err(SendFailure::Unavailable(error)) => Some(format!("not sent  ·  {}", error.recovery)),
        Err(SendFailure::CredentialsRejected(_)) => {
            Some(format!("SMTP sign-in failed  ·  {SMTP_AUTH_RECOVERY}"))
        }
        Err(SendFailure::Locked(lock)) => Some(lock.reason().into()),
    }
}

/// The lock a finished send leaves on its draft.
fn lock_after(result: &Result<fell_core::SentMessage, SendFailure>) -> Option<SendLock> {
    match result {
        Ok(_) => Some(SendLock::Sent),
        Err(SendFailure::MaybeSent(_)) => Some(SendLock::MaybeSent),
        // A refused claim leaves the other send's lock in place.
        Err(SendFailure::Locked(lock)) => Some(*lock),
        Err(
            SendFailure::NotSent(_)
            | SendFailure::CredentialsRejected(_)
            | SendFailure::Unavailable(_),
        ) => None,
    }
}

/// Check and send the draft on screen in one call. Blocks on SMTP, so the
/// window uses [`prepare_from_editor`] and transmits off its thread.
pub fn send_from_editor(
    session: &mut fell_core::compose::DraftSession,
    backend: &dyn MailBackend,
) -> Result<fell_core::SentMessage, SendFailure> {
    let prepared = prepare_from_editor(session)?;
    // This call holds the session throughout, so the claim cannot be lost.
    let result = prepared.transmit_checked(
        backend,
        || true,
        |stored| {
            if stored.is_err() {
                session.report_sent_copy_failure();
            }
        },
    );
    log_send_result(&result);
    session.end_send(lock_after(&result));
    result
}

/// The message the editor is about to send, checked and built while the
/// draft lock is held, so what was on screen is what goes out.
pub struct PreparedSend {
    outgoing: fell_core::compose::Outgoing,
    files: Vec<fell_core::SubmittedFile>,
    sent_copy: Option<fell_core::compose::SentCopy>,
}

/// Run the editor's send checks, read the attachments, and claim the draft
/// for this send. No network. Every success must be followed by
/// [`fell_core::compose::DraftSession::end_send`].
pub fn prepare_from_editor(
    session: &mut fell_core::compose::DraftSession,
) -> Result<PreparedSend, SendFailure> {
    if let Some(lock) = session.send_lock() {
        return Err(SendFailure::Locked(lock));
    }
    let outgoing = session.prepare_send().map_err(SendFailure::NotSent)?;
    let files = session
        .resolved_files()
        .into_iter()
        .map(|file| fell_core::SubmittedFile {
            name: file.display_name,
            bytes: file.bytes,
            inline: file.inline,
        })
        .collect();
    let sent_copy = session.sent_copy(&outgoing);
    if let Err(err) = session.begin_send(&outgoing.message_id) {
        // A lock only the mailbox knew of stays a lock; anything else (the
        // claim could not be recorded) sent nothing.
        return Err(match session.send_lock() {
            Some(lock) => SendFailure::Locked(lock),
            None => SendFailure::NotSent(err),
        });
    }
    Ok(PreparedSend {
        outgoing,
        files,
        sent_copy,
    })
}

/// The backend for a send from the window: the demo mailbox, or the account
/// file's login and SMTP settings for this account id. Resolves the account
/// password, so call it off the UI thread.
type SendBackend = Box<dyn MailBackend + Send>;
type StoredSentCopy = fell_core::Result<(
    fell_core::ThreadId,
    fell_core::Message,
    crate::present::Rich,
)>;

fn account_backend(draft: &Draft) -> Result<SendBackend, SendFailure> {
    let config =
        crate::mailbox::send_account_config(&draft.account_id).map_err(SendFailure::Unavailable)?;
    fell_core::backend_for_send(draft, config.as_ref()).map_err(SendFailure::from_core)
}

/// Transmit a send [`prepare_from_editor`] claimed and record how it ended on
/// the draft, even if the window closed meanwhile. Blocks on SMTP.
pub(crate) fn transmit_from_hub(
    hub: &DraftHub,
    id: &str,
    prepared: PreparedSend,
    backend: impl FnOnce(&Draft) -> Result<SendBackend, SendFailure>,
) -> (
    Result<fell_core::SentMessage, SendFailure>,
    Option<StoredSentCopy>,
) {
    // While the lock is held every edit path is refused, so the prepared
    // message is still the draft. Only a send that lost its lock stops.
    let mut copy = None;
    let result = backend(&prepared.outgoing.draft).and_then(|backend| {
        prepared.transmit_checked(
            backend.as_ref(),
            || {
                hub.with_session(id, |session| session.send_lock())
                    .flatten()
                    == Some(SendLock::InFlight)
            },
            |stored| copy = Some(stored),
        )
    });
    log_send_result(&result);
    hub.with_session(id, |session| session.end_send(lock_after(&result)));
    (result, copy)
}

fn log_send_result(result: &Result<fell_core::SentMessage, SendFailure>) {
    match result {
        Ok(_) => fell_core::diagnostic!(INFO, "Message sent"),
        Err(SendFailure::MaybeSent(_)) => {
            fell_core::diagnostic!(WARN, "Message delivery uncertain")
        }
        Err(SendFailure::CredentialsRejected(_)) => {
            fell_core::diagnostic!(WARN, "SMTP credentials rejected")
        }
        Err(_) => fell_core::diagnostic!(WARN, "Message not sent"),
    }
}

/// Keep confirmed recipients for completion and Bcc for the Sent copy.
/// A draft whose transmission failed leaves no record.
/// The write runs on its own thread with a few retries: the mail already
/// went out, so a busy mailbox must neither hold up the send nor lose this.
fn remember_sent_recipients(record: fell_core::compose::SentCopy, confirmed: bool) {
    std::thread::spawn(move || {
        if record.remember_recipients(confirmed).is_err() {
            fell_core::diagnostic!(WARN, "Could not record recipients for a send");
        }
    });
}

impl PreparedSend {
    /// Submit and confirm through `backend`. Blocks on SMTP. `still_claimed`
    /// is asked right before the message is handed to SMTP; if this send
    /// no longer holds the draft's lock, nothing is sent.
    fn transmit_checked(
        self,
        backend: &dyn MailBackend,
        still_claimed: impl FnOnce() -> bool,
        saved: impl FnOnce(StoredSentCopy),
    ) -> Result<fell_core::SentMessage, SendFailure> {
        fell_core::diagnostic!(DEBUG, "Preparing SMTP transmission");
        let pending = backend
            .submit_composed(self.outgoing.draft, self.outgoing.mime, self.files)
            .map_err(SendFailure::from_core)?;
        if !still_claimed() {
            return Err(SendFailure::NotSent(
                "the draft is no longer being sent; nothing was sent".into(),
            ));
        }
        let confirm = confirmation_from_ui(&pending);
        let sent_copy = self.sent_copy.map(|record| (record, pending.mime.clone()));
        let result = backend
            .confirm_send(pending, confirm)
            .map_err(SendFailure::from_core);
        if let Some((record, mime)) = sent_copy {
            match &result {
                Ok(_) => {
                    let stored =
                        record
                            .save(&mime, backend.append_sent())
                            .map(|(thread, message)| {
                                let rich = crate::mail_body::prepare_sent(&message);
                                (thread, message, rich)
                            });
                    if stored.is_err() {
                        fell_core::diagnostic!(WARN, "Could not save local Sent copy");
                        remember_sent_recipients(record, true);
                    }
                    saved(stored);
                }
                Err(SendFailure::MaybeSent(_)) => remember_sent_recipients(record, false),
                Err(_) => {}
            }
        }
        result
    }
}

fn header(
    heading: &'static str,
    attribution: Option<SharedString>,
    from_label: gpui::Div,
    layout: identity::HeaderLayout,
    colors: Palette,
    can_pick_from: bool,
    cx: &mut Context<ComposeView>,
) -> gpui::Div {
    let title = div()
        .flex_1()
        .flex()
        .flex_wrap()
        .gap_x_2()
        .min_w(px(0.))
        .child(
            div()
                .min_w_0()
                .font_weight(identity::HEADER_TITLE_WEIGHT)
                .child(heading),
        )
        .children(attribution.map(|agent| {
            div()
                .whitespace_nowrap()
                .text_color(rgb(colors.accent))
                .child(agent)
        }));
    div()
        .flex()
        .justify_between()
        .gap(rems(identity::HEADER_GAP_REM))
        .when(layout.stacked, |header| header.flex_col().gap_y_1())
        .px_4()
        .py_2()
        .bg(rgb(colors.panel))
        .border_b_1()
        .border_color(rgb(colors.selection))
        .child(title)
        .child(
            div()
                .id("compose-from")
                .w(layout.sender_width)
                .flex_none()
                .justify_end()
                .min_w_0()
                .flex()
                .items_center()
                .text_color(rgb(colors.dim))
                .when(can_pick_from, |from| {
                    from.cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open_identity_picker();
                            cx.notify();
                        }))
                })
                .child(from_label),
        )
}

/// An agent id as the header shows it: without the `agent:` prefix, and
/// without format characters (bidi overrides, zero-width marks) that could
/// make the sentence around it read differently.
fn agent_label(agent: &str) -> String {
    display_safe(agent.strip_prefix("agent:").unwrap_or(agent))
}

const FIELDS_PADDING: f32 = space::LG;
const FIELD_INDENT: f32 = space::XS;
const FIELD_GAP: f32 = space::XS;
const FIELD_END_PADDING: f32 = space::XS;

#[derive(Clone, Copy)]
struct FieldLayout {
    label_width: Pixels,
    line_height: Pixels,
}

impl FieldLayout {
    fn new(viewport: Pixels, ui_px: f32) -> Self {
        Self {
            label_width: px(96. * (ui_px / 15.)).min(viewport / 4.),
            line_height: recipient_rows::line_height(ui_px),
        }
    }

    fn value_width(self, viewport: Pixels) -> Pixels {
        viewport
            - self.label_width
            - px(2. * FIELDS_PADDING
                + FIELD_INDENT
                + FIELD_GAP
                + crate::recipient_menu::TEXT_INSET
                + FIELD_END_PADDING)
    }
}

/// The four input outlines and the To error tone fade. The caret follows input.
#[derive(Default)]
struct FieldFocus {
    target: Option<[bool; 5]>,
    opacity: [f32; 5],
    from: [f32; 5],
    fade: Option<Transition>,
    clock: motion::Clock,
}

impl FieldFocus {
    fn frame(
        &mut self,
        field: Field,
        missing_to: bool,
        motion: Motion,
        real: Instant,
    ) -> ([f32; 5], bool) {
        let now = self.clock.frame(real);
        let target = [
            field == Field::To,
            field == Field::Cc,
            field == Field::Bcc,
            field == Field::Subject,
            missing_to,
        ];
        if self.target != Some(target) {
            self.fade = self.target.and_then(|_| motion.start(motion::FADE, now));
            self.from = self.opacity;
            self.target = Some(target);
        }
        self.fade = self
            .fade
            .filter(|fade| motion.enabled() && fade.running(now));
        self.opacity = if let Some(fade) = self.fade {
            let incoming = fade.progress(now);
            let outgoing = fade.remaining(now);
            std::array::from_fn(|index| {
                if target[index] {
                    motion::lerp(self.from[index], 1., incoming)
                } else {
                    self.from[index] * outgoing
                }
            })
        } else {
            self.clock.idle();
            target.map(|target| if target { 1. } else { 0. })
        };
        (self.opacity, self.fade.is_some())
    }
}

fn field_row(
    label: &str,
    label_color: u32,
    opacity: f32,
    colors: Palette,
    layout: FieldLayout,
    shown: gpui::Div,
    overlay: Option<gpui::Deferred>,
) -> gpui::Div {
    div()
        .flex()
        .gap(px(FIELD_GAP))
        .pl(px(FIELD_INDENT))
        .py_1()
        .child(
            div()
                .w(layout.label_width)
                .flex_shrink_0()
                .line_height(layout.line_height)
                .text_color(rgb(label_color))
                .child(label.to_string()),
        )
        .child(
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .children((opacity > 0.).then(|| {
                    div()
                        .absolute()
                        .inset_0()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(colors.input_border))
                        .opacity(opacity)
                }))
                .child(
                    shown
                        .min_h(layout.line_height)
                        .line_height(layout.line_height)
                        .pl(px(crate::recipient_menu::TEXT_INSET))
                        .pr(px(FIELD_END_PADDING)),
                )
                .children(overlay),
        )
}

fn subject_value(subject: &str, active: bool, opacity: f32, colors: Palette) -> gpui::Div {
    div()
        .relative()
        .flex()
        .items_center()
        .font_weight(FontWeight(560.))
        .child(subject.to_string())
        .when(active, |row| row.child(caret(colors, Mode::Insert)))
        .children((subject.is_empty() && opacity > 0.).then(|| {
            div()
                .absolute()
                .top_0()
                .left(px(crate::recipient_menu::TEXT_INSET + space::SM))
                .font_weight(FontWeight(400.))
                .text_color(rgb(colors.muted))
                .opacity(opacity)
                .child("Add a subject")
        }))
}

/// Why send is blocked when To is empty.
const NO_RECIPIENT: &str = "add at least one recipient";
const SEND_UNAVAILABLE: &str = "send unavailable for this account";

/// To addresses the original's Reply-To sent the reply to instead of its
/// sender. Empty when the reply goes to the sender.
fn redirects(snap: &Snapshot) -> HashSet<String> {
    let Some(parent) = &snap.reply_context else {
        return HashSet::new();
    };
    let sender = parent.sender_email.trim().to_lowercase();
    parent
        .reply_to
        .iter()
        .flatten()
        .filter(|email| **email != sender)
        .cloned()
        .collect()
}

fn reply_row(
    snap: &Snapshot,
    redirects: &HashSet<String>,
    colors: Palette,
    layout: FieldLayout,
    fit: &dyn Fn(&str, &str, &str) -> String,
) -> gpui::Div {
    match (&snap.reply_context, snap.in_reply_to.as_deref()) {
        (Some(parent), _) => {
            // When Reply-To sends the answer elsewhere, the sender's own
            // address shows, so the difference from To is plain.
            let redirected = snap
                .to
                .iter()
                .any(|address| redirects.contains(&address.email.trim().to_lowercase()));
            // The person's own message is "me", as the inbox says it.
            let mine = fell_core::compose::email_of(&snap.from)
                .is_some_and(|me| me.eq_ignore_ascii_case(parent.sender_email.trim()));
            let sender = if mine {
                "me".to_string()
            } else if redirected && parent.sender_email != parent.sender {
                format!("{} <{}>", parent.sender, parent.sender_email)
            } else {
                parent.sender.clone()
            };
            let who = display_safe(&sender);
            let when = format!(
                "\u{a0}({})",
                crate::present::relative_date(now_unix_secs(), parent.date_unix)
            );
            let subject = display_safe(&parent.subject);
            let what = fit(&who, &dot_before(&subject), &when);
            if what.chars().count() < 12 && who != parent.sender && !mine {
                // Too little room beside the sender's address: the subject
                // and date take the next line.
                let what = fit("", &subject, &when);
                return context_lines(
                    "In reply to",
                    &who,
                    "",
                    None,
                    Some((what, when)),
                    colors,
                    layout,
                );
            }
            context_row("In reply to", &who, &what, Some(when), colors, layout)
        }
        // The original is gone from the mailbox: said in words, as the
        // drafts list says it, not as a raw Message-ID.
        (None, Some(id)) if !id.trim().is_empty() => context_row(
            "In reply to",
            crate::present::REPLY_GONE,
            "",
            None,
            colors,
            layout,
        ),
        _ => context_row("In reply to", "New message", "", None, colors, layout),
    }
}

fn reply_to_notice(check: ReplyCheck, colors: Palette) -> gpui::Div {
    let (title, detail, color) = match check {
        ReplyCheck::Waiting => (
            "Reply-To unverified",
            "Enter recipients, or sync from the inbox to check.",
            colors.error,
        ),
        ReplyCheck::Checking => (
            "Checking Reply-To…",
            "Enter recipients now, or wait for verification.",
            colors.accent,
        ),
        ReplyCheck::Unavailable => (
            "Reply-To check unavailable",
            "Enter recipients, or retry sync from the inbox.",
            colors.error,
        ),
        ReplyCheck::Verified => (
            "Reply-To verified",
            "Start a new reply from the inbox to fill in recipients.",
            colors.accent,
        ),
    };
    div()
        .my_1()
        .px_2()
        .py_1()
        .border_l(px(2.))
        .border_color(rgb(color))
        .text_size(px(15.))
        .child(
            div()
                .font_weight(FontWeight(620.))
                .text_color(rgb(color))
                .child(title),
        )
        .child(detail)
}

/// " · subject", joined so it never breaks from what comes before.
fn dot_before(text: &str) -> String {
    format!("\u{a0}·\u{a0}{text}")
}

/// `text`, cut with an ellipsis so it measures at most `max_px`. Empty when
/// not even the ellipsis fits.
fn fit_px(text: &str, max_px: f32, measure: &dyn Fn(&str) -> f32) -> String {
    if measure(text) <= max_px {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    for keep in (0..chars.len()).rev() {
        let cut: String = chars[..keep].iter().collect();
        let candidate = format!("{}…", cut.trim_end());
        if measure(&candidate) <= max_px {
            return candidate;
        }
    }
    String::new()
}

/// "In reply to" or "Forwarding": who, then what, then when. The subject
/// comes fitted, so the date stays on the line in a narrow window.
fn context_row(
    label: &str,
    who: &str,
    what: &str,
    when: Option<String>,
    colors: Palette,
    layout: FieldLayout,
) -> gpui::Div {
    context_lines(label, who, what, when, None, colors, layout)
}

/// One line of who, what and when; or, with `below`, who alone and then
/// what and when on the next line.
fn context_lines(
    label: &str,
    who: &str,
    what: &str,
    when: Option<String>,
    below: Option<(String, String)>,
    colors: Palette,
    layout: FieldLayout,
) -> gpui::Div {
    let words = |line: gpui::Div, what: &str, when: Option<String>| {
        let mut line = line;
        if !what.is_empty() {
            line = line.child(
                div()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(what.to_string()),
            );
        }
        if let Some(when) = when {
            line = line.child(div().flex_shrink_0().child(when));
        }
        line
    };
    let first = words(
        div()
            .flex()
            .min_w(px(0.))
            .child(div().flex_shrink_0().child(who.to_string())),
        what,
        when,
    );
    let mut value = div().flex().flex_col().flex_1().min_w(px(0.)).child(first);
    if let Some((what, when)) = below {
        value = value.child(words(div().flex().min_w(px(0.)), &what, Some(when)));
    }
    field_row(
        label,
        colors.muted,
        0.,
        colors,
        layout,
        value.text_color(rgb(colors.muted)),
        None,
    )
}

fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// The agent-edit bar: one line at every width. What the edit is and where
/// it sits, then the keys, joined by dots. The keys never wrap or cut:
/// the words give way first (fewer of them, then none, then the name),
/// and only a window too narrow even for that drops the move keys.
fn hunk_banner(
    snap: &Snapshot,
    focused: Option<u64>,
    colors: Palette,
    room: f32,
    measure: &dyn Fn(&str) -> f32,
) -> gpui::Div {
    let parts = hunk_banner_parts(snap, focused, room, measure);
    let mut row = review_strip()
        .flex()
        .items_center()
        .gap_2()
        .overflow_hidden()
        .whitespace_nowrap()
        .border_color(rgb(colors.accent))
        .bg(rgb(colors.hunk))
        .text_color(rgb(colors.fg));
    for (index, part) in parts.into_iter().enumerate() {
        if index > 0 {
            row = row.child(div().flex_shrink_0().text_color(rgb(colors.dim)).child("·"));
        }
        row = row.child(div().flex_shrink_0().child(part));
    }
    row
}

fn review_strip() -> gpui::Div {
    div()
        .ml(px(-6.))
        .mr_1()
        .pl_2()
        .pr(px(2.))
        .py_1()
        .border_l(px(2.))
}

/// The bar's parts, the longest set that fits `room` as `measure` lays
/// them out: each part's width plus a dot and 8px either side between.
fn hunk_banner_parts(
    snap: &Snapshot,
    focused: Option<u64>,
    room: f32,
    measure: &dyn Fn(&str) -> f32,
) -> Vec<String> {
    let order = ordered_hunks(snap);
    let at = focused
        .and_then(|focused| order.iter().position(|(hunk, _)| *hunk == focused))
        .unwrap_or(0);
    let hunk = order_hunk(snap, &order, at);
    let count = format!("{} of {}", at + 1, order.len().max(1));
    // Moving between edits needs two of them.
    let keys: &[&str] = if order.len() > 1 {
        &["]h [h move", "Space a k keep", "Space a x reject"]
    } else {
        &["Space a k keep", "Space a x reject"]
    };
    // The edit's names, longest first: its first plain words, then what it
    // changed in two words.
    let mut names: Vec<String> = Vec::new();
    match hunk.map(|hunk| hunk.kind) {
        Some(HunkKind::Recipients) => names.push("agent changed recipients".into()),
        Some(HunkKind::Subject) => names.push("agent changed the subject".into()),
        Some(HunkKind::Attachments) => names.push("agent changed attachments".into()),
        Some(HunkKind::Body) => {
            let hunk = hunk.expect("a body hunk");
            let mut last = None;
            for words in (1..=BANNER_WORDS).rev() {
                let Some(words) = edit_preview_words(snap, hunk, words) else {
                    continue;
                };
                // Fewer words can give the same text (a short edit).
                if last.as_ref() != Some(&words) {
                    names.push(format!("agent edit \u{201c}{words}\u{201d}"));
                }
                last = Some(words);
            }
        }
        None => {}
    }
    names.push("agent edit".into());
    let dot = measure("·") + 16.;
    let width = |parts: &[String]| -> f32 {
        parts.iter().map(|part| measure(part)).sum::<f32>()
            + parts.len().saturating_sub(1) as f32 * dot
    };
    let with_keys = |lead: &[&str], keys: &[&str]| -> Vec<String> {
        lead.iter()
            .chain(keys)
            .map(|part| part.to_string())
            .collect()
    };
    let review = &keys[keys.len() - 2..];
    let mut candidates: Vec<Vec<String>> = names
        .iter()
        .map(|name| with_keys(&[name, &count], keys))
        .collect();
    // "1 of 1" says less than what the edit is: it goes first.
    if order.len() <= 1 {
        candidates.extend(names.iter().map(|name| with_keys(&[name], keys)));
    }
    if order.len() > 1 {
        candidates.push(with_keys(&[&count], keys));
        candidates.push(with_keys(&[], keys));
        candidates.push(with_keys(&[&count], review));
    }
    candidates.push(with_keys(&[], review));
    let fallback = candidates.last().cloned().unwrap_or_default();
    candidates
        .into_iter()
        .find(|parts| width(parts) <= room)
        .unwrap_or(fallback)
}

/// At most this many of an edit's words in the bar: enough to tell edits
/// apart; the tinted block below gives the whole text.
const BANNER_WORDS: usize = 5;

/// The body line (from 1) where a body hunk starts, as the editor counts it.
fn body_edit_line(snap: &Snapshot, hunk: &fell_core::compose::HunkView) -> Option<usize> {
    let (at, _) = hunk_body_range(snap, hunk)?;
    Some(snap.body[..at].matches('\n').count() + 1)
}

/// A body hunk's own range in the body, without the blank space around
/// it: mapped from where it sits in the draft file, never searched for,
/// so the same text earlier in the body is not taken for it.
fn hunk_body_range(snap: &Snapshot, hunk: &fell_core::compose::HunkView) -> Option<(usize, usize)> {
    let (start, end) = snap.body_range(hunk.start, hunk.end)?;
    let slice = snap.body.get(start..end)?;
    let trimmed = slice.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lead = slice.len() - slice.trim_start().len();
    Some((start + lead, start + lead + trimmed.len()))
}

/// How the styled body shows where links go: an agent's draft is the
/// agent's words until sent, so each link says where it goes.
fn draft_links(snap: &Snapshot) -> Links {
    if snap.agent_authored {
        Links::Host
    } else {
        Links::Label
    }
}

/// Every agent edit in reading order: header changes first, then body
/// edits by line. The line is set for body edits.
fn ordered_hunks(snap: &Snapshot) -> Vec<(u64, Option<usize>)> {
    let mut header: Vec<(u64, Option<usize>)> = Vec::new();
    let mut body: Vec<(u64, Option<usize>)> = Vec::new();
    for hunk in &snap.hunks {
        match hunk.kind {
            HunkKind::Body => body.push((hunk.id, body_edit_line(snap, hunk))),
            _ => header.push((hunk.id, None)),
        }
    }
    body.sort_by_key(|(id, line)| (line.unwrap_or(usize::MAX), *id));
    header.extend(body);
    header
}

/// The width of one line of text at `size` pixels in `family`, the face
/// the row paints in (the window's own default face is a different one).
fn text_px(window: &Window, text: &str, size: f32, family: &str) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let mut style = window.text_style();
    style.font_family = SharedString::from(family.to_string());
    let run = style.to_run(text.len());
    let line = window.text_system().shape_line(
        SharedString::from(text.to_string()),
        px(size),
        &[run],
        None,
    );
    f32::from(line.width)
}

/// The edit's first words, at most `limit`, with an ellipsis when cut: as
/// plain text, with markdown marks, link destinations and bare URLs gone.
fn edit_preview_words(
    snap: &Snapshot,
    hunk: &fell_core::compose::HunkView,
    limit: usize,
) -> Option<String> {
    let slice = snap.text.get(hunk.start..hunk.end)?;
    let line = slice
        .lines()
        .map(plain_words)
        .find(|line| !line.is_empty())?;
    let words: Vec<&str> = line.split_whitespace().take(limit).collect();
    if words.is_empty() {
        return None;
    }
    let more = line.split_whitespace().count() > words.len();
    let mut text = words.join(" ");
    if more {
        // "attached…", not "attached,…".
        text = text
            .trim_end_matches([',', ';', ':', '.', '-', '\u{2014}', '\u{2013}'])
            .to_string();
        text.push('…');
    }
    Some(text)
}

/// A markdown line as a reader says it: a link as its label, no bare URLs,
/// no list, heading or emphasis marks.
fn plain_words(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let Some(close) = after.find("](") else {
            break;
        };
        let target = &after[close + 2..];
        let Some(end) = target.find(')') else {
            break;
        };
        // An image's `!` goes with its link.
        out.push_str(rest[..open].strip_suffix('!').unwrap_or(&rest[..open]));
        out.push_str(&after[..close]);
        rest = &target[end + 1..];
    }
    out.push_str(rest);
    let words: Vec<&str> = out
        .split_whitespace()
        .filter(|word| !looks_like_url(word))
        .collect();
    plain_markdown(&words.join(" "))
}

/// A word that is a web or mail address written out: `https://…`,
/// `www.…`, `mailto:…`, or one in angle brackets.
fn looks_like_url(word: &str) -> bool {
    let word = word.trim_start_matches(['<', '(']).to_ascii_lowercase();
    ["http://", "https://", "www.", "mailto:"]
        .iter()
        .any(|scheme| word.starts_with(scheme))
}

fn order_hunk<'a>(
    snap: &'a Snapshot,
    order: &[(u64, Option<usize>)],
    at: usize,
) -> Option<&'a fell_core::compose::HunkView> {
    let (id, _) = order.get(at)?;
    snap.hunks.iter().find(|hunk| hunk.id == *id)
}

/// How the status line names an edit: what it changed. Never its words:
/// the agent-edit bar and the tinted block already give them, and on a
/// narrow window they would push out the key that matters (`u undo`).
fn edit_name(hunk: &fell_core::compose::HunkView) -> String {
    match hunk.kind {
        HunkKind::Recipients => "the recipient change".into(),
        HunkKind::Subject => "the subject change".into(),
        HunkKind::Attachments => "the attachment change".into(),
        HunkKind::Body => "the edit".into(),
    }
}

/// Markdown source shown as plain words: list and heading markers and
/// emphasis marks dropped, so "was *March*" reads like the new text.
fn plain_markdown(text: &str) -> String {
    let line = text.trim();
    let mut line = line[content_byte(line)..].to_string();
    for mark in ["**", "__", "*", "_", "`"] {
        line = strip_paired(&line, mark);
    }
    line.trim().to_string()
}

/// Drop `mark` where it opens and closes a run of words ("*March*"), and
/// leave it inside words ("snake_case", "a*b").
fn strip_paired(text: &str, mark: &str) -> String {
    let opens = |at: usize| {
        let before = text[..at].chars().next_back();
        let after = text[at + mark.len()..].chars().next();
        before.is_none_or(|ch| !ch.is_alphanumeric()) && after.is_some_and(|ch| !ch.is_whitespace())
    };
    let closes = |at: usize| {
        let before = text[..at].chars().next_back();
        let after = text[at + mark.len()..].chars().next();
        before.is_some_and(|ch| !ch.is_whitespace()) && after.is_none_or(|ch| !ch.is_alphanumeric())
    };
    let mut out = String::new();
    let mut rest = 0;
    let mut search = 0;
    while let Some(found) = text[search..].find(mark) {
        let open = search + found;
        if !opens(open) {
            search = open + mark.len();
            continue;
        }
        let inner = open + mark.len();
        let close = text[inner..]
            .match_indices(mark)
            .map(|(at, _)| inner + at)
            .find(|at| *at > inner && closes(*at));
        let Some(close) = close else {
            break;
        };
        out.push_str(&text[rest..open]);
        out.push_str(&text[inner..close]);
        rest = close + mark.len();
        search = rest;
    }
    out.push_str(&text[rest..]);
    out
}

fn content_byte(line: &str) -> usize {
    let column = content_column(line);
    line.char_indices()
        .nth(column)
        .map(|(at, _)| at)
        .unwrap_or(line.len())
}

/// The first column after a line's markdown marker ("- ", "> ", "1. ").
fn content_column(line: &str) -> usize {
    let trimmed = line.trim_start();
    let indent = line.chars().count() - trimmed.chars().count();
    let marker = ["- ", "* ", "+ ", "> ", "# ", "## ", "### "]
        .iter()
        .find(|marker| trimmed.starts_with(**marker))
        .map(|marker| marker.chars().count())
        .or_else(|| {
            let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
            (digits > 0 && trimmed[digits..].starts_with(". ")).then_some(digits + 2)
        })
        .unwrap_or(0);
    indent + marker
}

/// Each body edit: its byte range in the body and the text it replaced.
fn body_edit_ranges(snap: &Snapshot) -> Vec<(usize, usize, String, u64)> {
    snap.hunks
        .iter()
        .filter(|hunk| hunk.kind == HunkKind::Body)
        .filter_map(|hunk| {
            let (start, end) = hunk_body_range(snap, hunk)?;
            Some((start, end, hunk.previous.trim().to_string(), hunk.id))
        })
        .collect()
}

#[cfg(test)]
fn styled_body(
    editor: &Editor,
    folder: &Path,
    hunks: &[(usize, usize, String, u64)],
    focused: Option<u64>,
    links: Links,
    paint: &SourcePaint,
    was_lines: &dyn Fn(&str) -> Vec<String>,
) -> gpui::Div {
    let text = editor.text();
    // Keep the normal block painter for a footer under agent review, so its
    // changed text and the previous version stay visible together.
    let (signature, body_end) = signature_start(editor)
        .map(|row| (row, cursor_byte(&text, row, 0)))
        .filter(|&(_, start)| hunks.iter().all(|(_, end, _, _)| *end <= start))
        .map_or((None, text.len()), |(row, start)| (Some(row), start));
    let body_text = &text[..body_end];
    let doc = markdown_to_doc(body_text);
    let mut column = div().flex().flex_col();
    let mut previous: Option<&BlockBody> = None;
    let mut previous_blank = false;
    let caret = (!editor.caret_hidden && signature.is_none_or(|row| editor.row < row))
        .then_some((editor.row, editor.col));
    let items = body_layout(
        body_text,
        caret,
        &doc,
        signature.is_some() || paint.signature_swap.is_some(),
    );
    for (index, item) in items.into_iter().enumerate() {
        let blank = matches!(item, BodyItem::BlankRow { .. });
        let (body, mut painted) = match item {
            BodyItem::CaretRow => (None, cursor_line_row(editor, paint)),
            BodyItem::BlankRow { caret } => (
                None,
                if caret {
                    cursor_line_row(editor, paint)
                } else {
                    div()
                }
                .h(paint.line_height())
                .flex_none(),
            ),
            BodyItem::Block { index, raw } => {
                let block = &doc.blocks[index];
                let edits: Vec<&(usize, usize, String, u64)> = block
                    .source
                    .map(|(start, end)| {
                        hunks
                            .iter()
                            .filter(|(hunk_start, hunk_end, _, _)| {
                                start < *hunk_end && end > *hunk_start
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let painted = if raw || !edits.is_empty() {
                    raw_source_block(
                        block, &text, editor, &edits, focused, links, paint, was_lines,
                    )
                } else {
                    render_block(
                        block,
                        folder,
                        Paint::compose(links, paint.text_px),
                        paint.colors,
                    )
                };
                // A block in source form spaces like text, not like an image.
                ((!raw && edits.is_empty()).then_some(&block.body), painted)
            }
        };
        if index > 0 && !blank && !previous_blank && !joins_previous(previous, body) {
            painted = painted.mt_2();
        }
        previous = body;
        previous_blank = blank;
        column = column.child(painted);
    }
    column.children(signature_view(editor, signature, Some(links), paint))
}

/// One row of the styled body, top to bottom.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BodyItem {
    /// The cursor line when no block covers it, such as a blank line.
    CaretRow,
    /// A source line reserved above the signature, even without the cursor.
    BlankRow { caret: bool },
    /// A block of the document, in source form when it holds the cursor.
    Block { index: usize, raw: bool },
}

#[cfg(test)]
fn body_layout(
    text: &str,
    caret: Option<(usize, usize)>,
    doc: &StyledDoc,
    keep_blank_lines: bool,
) -> Vec<BodyItem> {
    let mut rows = Vec::new();
    if keep_blank_lines {
        let mut start = 0;
        for (row, line) in text.split_inclusive('\n').enumerate() {
            if line.trim().is_empty() {
                rows.push((
                    start,
                    BodyItem::BlankRow {
                        caret: caret.is_some_and(|(at, _)| row == at),
                    },
                ));
            }
            start += line.len();
        }
    }
    if let Some((row, _)) = caret.filter(|(row, _)| !cursor_line_covered(text, *row, doc)) {
        let start = cursor_byte(text, row, 0);
        if let Err(index) = rows.binary_search_by_key(&start, |&(offset, _)| offset) {
            rows.insert(index, (start, BodyItem::CaretRow));
        }
    }
    let cursor = caret.map(|(row, col)| cursor_byte(text, row, col));
    let mut items = Vec::with_capacity(doc.blocks.len() + rows.len());
    let mut rows = rows.into_iter().peekable();
    for (index, block) in doc.blocks.iter().enumerate() {
        if let Some((start, end)) = block.source {
            while rows.peek().is_some_and(|&(offset, _)| offset < end) {
                let (offset, item) = rows.next().unwrap();
                if offset < start {
                    items.push(item);
                }
            }
        }
        let raw = cursor.is_some_and(|cursor| {
            block.source.map_or_else(
                || caret.is_some_and(|(row, _)| row == 0),
                |range| block_holds_cursor(range, cursor, text.len()),
            )
        });
        items.push(BodyItem::Block { index, raw });
    }
    items.extend(rows.map(|(_, item)| item));
    items
}

/// A block's source range runs up to the first byte of the next line, so its
/// end is exclusive: the cursor there belongs to the next line. The end byte
/// counts only at the end of the buffer, where no next line exists.
#[cfg(test)]
fn block_holds_cursor((start, end): (usize, usize), cursor: usize, len: usize) -> bool {
    cursor >= start && (cursor < end || cursor == end && end == len)
}

/// An image directly under a quote sits against it, without the block gap.
fn joins_previous(previous: Option<&BlockBody>, next: Option<&BlockBody>) -> bool {
    matches!(
        (previous, next),
        (Some(BlockBody::Quote { .. }), Some(BlockBody::Image { .. }))
    )
}

#[cfg(test)]
fn cursor_line_covered(text: &str, row: usize, doc: &StyledDoc) -> bool {
    let start = cursor_byte(text, row, 0);
    let line = text.split_inclusive('\n').nth(row).unwrap_or("");
    if line.is_empty() {
        return false;
    }
    let end = start + line.len();
    doc.blocks.iter().any(|block| {
        block
            .source
            .is_some_and(|(block_start, block_end)| start < block_end && end > block_start)
    })
}

#[cfg(test)]
fn cursor_line_row(editor: &Editor, paint: &SourcePaint) -> gpui::Div {
    let line = editor
        .lines
        .get(editor.row)
        .map(String::as_str)
        .unwrap_or("");
    raw_line(
        line,
        Some(editor.col),
        Urls::Source,
        editor.mode,
        false,
        paint,
    )
}

fn signature_start(editor: &Editor) -> Option<usize> {
    editor
        .lines
        .iter()
        .rposition(|line| line == identity::SIGNATURE_SEPARATOR)
}

fn signature_view(
    editor: &Editor,
    start: Option<usize>,
    links: Option<Links>,
    paint: &SourcePaint,
) -> Option<gpui::AnyElement> {
    let mut footer_paint = SourcePaint {
        font: paint.font.clone(),
        view: paint.view.clone(),
        ..*paint
    };
    footer_paint.colors.signature = true;
    footer_paint.colors.fg = paint.colors.dim;
    footer_paint.colors.accent = paint.colors.dim;
    let rows = |lines: &mut dyn Iterator<Item = &str>, start: Option<usize>| {
        let mut footer = div()
            .flex()
            .flex_col()
            .pt(px(8.))
            .line_height(footer_paint.line_height());
        for (offset, line) in lines.enumerate() {
            let cursor = start
                .filter(|&row| !editor.caret_hidden && row + offset == editor.row)
                .map(|_| editor.col);
            let urls = match (cursor, links) {
                (None, Some(links)) => Urls::Fold(links),
                _ => Urls::Source,
            };
            let line_paint = SourcePaint {
                font: footer_paint.font.clone(),
                view: footer_paint.view.clone(),
                row: start.map_or(footer_paint.row, |start| start + offset),
                interactive: footer_paint.interactive && start.is_some(),
                ..footer_paint
            };
            footer = footer.child(raw_line(
                line,
                cursor,
                urls,
                editor.mode,
                false,
                &line_paint,
            ));
        }
        footer
    };
    let current = start.map(|start| {
        rows(
            &mut editor.lines[start..].iter().map(String::as_str),
            Some(start),
        )
    });
    if let Some(fade) = paint.signature_swap {
        let old = if fade.text.is_empty() {
            div()
        } else {
            rows(&mut fade.text.lines(), None)
        };
        let width =
            (paint.window.viewport_size().width - paint.window.rem_size() * 2.5).max(px(1.));
        Some(crate::view::disclosure::layered(
            f32::from(width),
            [
                old.into_any_element(),
                current.unwrap_or_else(div).into_any_element(),
            ],
            [fade.outgoing, fade.progress],
            fade.progress,
            // The outgoing text is the last content in the editor, so it
            // can finish fading without its glyphs crossing the moving clip.
            [false, true],
        ))
    } else {
        current.map(IntoElement::into_any_element)
    }
}

#[allow(clippy::too_many_arguments)]
#[cfg(test)]
fn raw_source_block(
    block: &fell_core::compose::Block,
    text: &str,
    editor: &Editor,
    edits: &[&(usize, usize, String, u64)],
    focused: Option<u64>,
    links: Links,
    paint: &SourcePaint,
    was_lines: &dyn Fn(&str) -> Vec<String>,
) -> gpui::Div {
    let (start, end) = block.source.unwrap_or_default();
    let rows = SourceRows {
        start,
        end,
        row: text[..start].bytes().filter(|&b| b == b'\n').count(),
        first_item: 0,
    };
    raw_source_block_at(
        block, text, rows, editor, edits, focused, links, paint, was_lines,
    )
}

struct SourceRows {
    start: usize,
    end: usize,
    row: usize,
    first_item: usize,
}

#[allow(clippy::too_many_arguments)]
fn raw_source_block_at(
    block: &fell_core::compose::Block,
    text: &str,
    rows: SourceRows,
    editor: &Editor,
    edits: &[&(usize, usize, String, u64)],
    focused: Option<u64>,
    links: Links,
    paint: &SourcePaint,
    was_lines: &dyn Fn(&str) -> Vec<String>,
) -> gpui::Div {
    let colors = paint.colors;
    let Some((block_start, block_end)) = block.source else {
        return render_block(
            block,
            Path::new(""),
            Paint::compose(links, paint.text_px),
            colors,
        );
    };
    let SourceRows {
        start,
        end,
        row: base_line,
        first_item,
    } = rows;
    let slice = &text[start.min(text.len())..end.min(text.len())];
    let mut column = div().flex().flex_col();
    let mut line_start = start;
    let mut announced = Vec::new();
    let code = paint.interactive && matches!(block.body, BlockBody::Code { .. });
    let quoted = paint.interactive && matches!(block.body, BlockBody::Quote { .. });
    let verbatim = code || matches!(block.body, BlockBody::Verbatim { .. });
    let fence_is_visible = |row| {
        !editor.caret_hidden && editor.row == row
            || paint
                .selection
                .is_some_and(|range| range.touches_rows(row, 1))
    };
    // The agent edit being painted: its lines and what they replaced share
    // one tinted block, so no seam of page colour shows between them.
    let mut tint: Option<(gpui::Div, bool)> = None;
    let partial = start > block_start || end < block_end;
    let source = if partial {
        slice.strip_suffix('\n').unwrap_or(slice)
    } else {
        slice.trim_end_matches('\n')
    };
    for (offset, line) in source.split('\n').enumerate() {
        let row = base_line + offset;
        let mut paint = SourcePaint {
            row,
            font: paint.font.clone(),
            view: paint.view.clone(),
            ..*paint
        };
        if paint.interactive {
            if let BlockBody::Heading { level, .. } = &block.body {
                paint.text_px *= if *level <= 1 { 1.75 } else { 1.375 };
                paint.font.weight = FontWeight(680.);
            }
            if code {
                paint.font = crate::render::code_font(paint.window, paint.font, None);
            }
            if quoted {
                paint.colors.fg = colors.dim;
            }
        }
        let paint = &paint;
        let line_end = line_start + line.len();
        let cursor = (!editor.caret_hidden && row == editor.row).then_some(editor.col);
        // Only the lines an agent changed carry the tint, with what they
        // replaced directly above the first of them.
        let touching: Vec<usize> = edits
            .iter()
            .enumerate()
            .filter(|(_, (from, to, _, _))| {
                *from < line_end.max(line_start + 1) && *to > line_start
            })
            .map(|(index, _)| index)
            .collect();
        // Markers fold off the cursor line. A link's URL does too, except
        // on a line an agent changed: a new destination must be seen.
        let tinted = !touching.is_empty();
        if verbatim
            && line.starts_with("```")
            && (line_start == block_start || line_end + 1 >= block_end)
            && !fence_is_visible(row)
            && !tinted
        {
            line_start = line_end + 1;
            continue;
        }
        let urls = match (verbatim, cursor, tinted) {
            (true, _, _) => Urls::Verbatim,
            (false, Some(_), _) => Urls::Source,
            (false, None, true) => Urls::Bare,
            (false, None, false) => Urls::Fold(links),
        };
        let item_index = first_item + offset;
        let painted = if let BlockBody::List {
            ordered,
            start,
            items,
        } = &block.body
            && item_index < items.len()
            && let Some(marker_end) = fell_core::compose::list_marker(line)
        {
            let label = list_label(*ordered, *start, item_index);
            let marker = list_bullet(&label, paint.text_px, colors);
            let measure = |text: &str, size| text_px(paint.window, text, size, &paint.font.family);
            let mut label_style = paint.window.text_style();
            label_style.font_family = paint.font.family.clone();
            label_style.font_weight = FontWeight(700.);
            let label_width = f32::from(
                paint
                    .window
                    .text_system()
                    .shape_line(
                        label.clone().into(),
                        px(paint.text_px * 1.125),
                        &[label_style.to_run(label.len())],
                        None,
                    )
                    .width,
            );
            let prefix = &line[..marker_end];
            let marker_text = prefix.trim_end();
            let marker_selected = paint
                .selected_columns(line, 0)
                .is_some_and(|columns| columns.start < prefix.chars().count());
            let source_width = measure(marker_text, paint.text_px);
            let gap = 8.;
            let separator = &prefix[marker_text.len()..];
            let overhang = if separator == " " {
                0.
            } else {
                (measure(prefix, paint.text_px) - source_width - gap).max(0.)
            };
            let marker_column = label_width.max(source_width).ceil();
            let width = marker_column + overhang.ceil();
            let marker = if let Some(col) = cursor {
                let caret_in_marker = (col < prefix.chars().count()).then_some(col);
                let source_text = if caret_in_marker.is_some() {
                    prefix
                } else {
                    marker_text
                };
                let source = Source {
                    line: source_text,
                    cursor: source_cursor_byte(source_text, caret_in_marker, editor.mode),
                    mode: editor.mode,
                };
                let mut pieces = Pieces::default();
                source.paint(
                    &mut pieces,
                    (0, source_text.len()),
                    if marker_selected {
                        selected_foreground(colors)
                    } else {
                        colors.marker
                    },
                    FontWeight::NORMAL,
                    StyleKind::Plain,
                );
                // The trailing separator shares the gap before the item.
                // Reserve the same marker column whether the bullet or the
                // editable source marker is visible.
                div().relative().w(px(width)).h(paint.line_height()).child(
                    pieces
                        .into_row(div().flex().items_center(), colors)
                        .absolute()
                        .top_0()
                        .left(px(marker_column - source_width))
                        .whitespace_nowrap(),
                )
            } else {
                marker.w(px(width))
            }
            .when(marker_selected, |marker| {
                let marker = marker
                    .bg(rgb(colors.selection))
                    .text_color(rgb(selected_foreground(colors)));
                #[cfg(test)]
                let marker =
                    marker.debug_selector(move || format!("compose-selected-marker-{row}"));
                marker
            });
            let paint = SourcePaint {
                font: paint.font.clone(),
                view: paint.view.clone(),
                row,
                list_prefix: (prefix, width + gap),
                ..*paint
            };
            let marker = if paint.interactive {
                body_list::row_clicks(
                    marker.cursor_text(),
                    paint.view.clone(),
                    row,
                    line.to_owned(),
                )
            } else {
                marker
            };
            let content = raw_line(line, cursor, urls, editor.mode, tinted, &paint);
            #[cfg(test)]
            let content = content.when(paint.selection.is_none(), |content| {
                content.debug_selector(move || format!("compose-list-source-{row}"))
            });
            list_row(marker, content)
                .line_height(paint.line_height())
                .when(marker_selected && paint.linewise_selection(), |row| {
                    row.bg(rgb(colors.selection))
                })
        } else {
            let content = raw_line(line, cursor, urls, editor.mode, tinted, paint);
            if code {
                let first = item_index == 0 || item_index == 1 && !fence_is_visible(row - 1);
                let last = line_end + 1 >= block_end
                    || editor
                        .lines
                        .get(row + 1)
                        .is_some_and(|next| next.starts_with("```"))
                        && !fence_is_visible(row + 1);
                code_surface(colors)
                    .when(edits.is_empty(), |panel| {
                        panel.w(compose_body_width(paint.window))
                    })
                    .px_2()
                    .when(first, |panel| panel.pt_2())
                    .when(last, |panel| panel.pb_2())
                    .child(content)
            } else if quoted {
                quote_surface(colors).child(content)
            } else {
                content
            }
        };
        if !tinted {
            if let Some((block, _)) = tint.take() {
                column = column.child(block);
            }
            column = column.child(painted);
            line_start = line_end + 1;
            continue;
        }
        // The focused edit carries an accent bar, so the body shows which
        // one the bar, keep and reject are about.
        let is_focused = touching
            .iter()
            .any(|index| Some(edits[*index].3) == focused);
        // A new edit right under another one starts its own block.
        let fresh = touching.iter().any(|index| !announced.contains(index));
        let (mut block, gap) = match tint.take() {
            Some((block, was_focused)) if !fresh && was_focused == is_focused => (block, false),
            Some((block, _)) => {
                column = column.child(block);
                (hunk_block(is_focused, colors), fresh)
            }
            None => (hunk_block(is_focused, colors), false),
        };
        if gap {
            block = block.mt(px(6.));
        }
        for index in &touching {
            if announced.contains(index) {
                continue;
            }
            announced.push(*index);
            if first_item > 0 && edits[*index].0 < start {
                continue;
            }
            let previous = plain_markdown(&edits[*index].2);
            if !previous.is_empty() {
                block = block.child(
                    div()
                        .flex()
                        .gap_2()
                        .text_color(rgb(colors.dim))
                        .child(div().flex_shrink_0().child("was"))
                        // Broken into lines here, not by the text layout,
                        // so a line's strike ends at its last word, never
                        // through the space where it wrapped.
                        .child(div().flex().flex_col().min_w(px(0.)).children(
                            was_lines(&previous).into_iter().map(|line| {
                                div()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .line_through()
                                    .child(line)
                            }),
                        )),
                );
            }
        }
        tint = Some((block.child(painted), is_focused));
        line_start = line_end + 1;
    }
    if let Some((block, _)) = tint {
        column = column.child(block);
    }
    column
}

/// The tinted block an agent edit's lines sit in. Its 3px bar sits in the
/// margin, so the text lines up with the lines around the block.
fn hunk_block(focused: bool, colors: Palette) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .overflow_hidden()
        .ml(px(-10.))
        .pl(px(7.))
        .bg(rgb(if focused {
            colors.hunk_focus
        } else {
            colors.hunk
        }))
        .border_l(px(3.))
        .border_color(rgb(if focused { colors.accent } else { colors.hunk }))
}

/// How a source line shows a link's `](url)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Urls {
    /// The line is literal text and has no Markdown links or markers.
    Verbatim,
    /// As written: the cursor line and the raw view.
    Source,
    /// The brackets fold like the other markers, and the whole target
    /// shows after the label: a line an agent changed, off the cursor, so
    /// a new destination is seen.
    Bare,
    /// Folded away, with the destination after the label when `Links`
    /// says the reader needs it, as the styled body shows it.
    Fold(Links),
}

/// Whether a span of a source line is left out: markers off the cursor
/// line, and a link's `](url)` when URLs fold.
fn folds(kind: StyleKind, show_markers: bool, urls: Urls) -> bool {
    match kind {
        StyleKind::Marker => !show_markers,
        StyleKind::LinkUrl => urls != Urls::Source,
        _ => false,
    }
}

/// What a source line shows after a link's `](url)` span, if anything:
/// where a folded link goes when the label alone could mislead, or an
/// IDN host in `xn--` form beside a URL shown as written.
fn url_note(label: &str, url_span: &str, urls: Urls) -> Option<String> {
    let href = span_href(url_span)?;
    match urls {
        Urls::Verbatim => None,
        Urls::Source => idn_place(href).map(|place| format!("({place})")),
        Urls::Bare => Some(format!("({})", ascii_target(href))),
        Urls::Fold(links) => shown_target(&plain_markdown(label), href, links),
    }
}

/// The target inside a link's `](url "title")` span.
fn span_href(span: &str) -> Option<&str> {
    let inner = span.strip_prefix("](")?.strip_suffix(')')?;
    let href = inner.split_whitespace().next()?;
    let href = href
        .strip_prefix('<')
        .and_then(|href| href.strip_suffix('>'))
        .unwrap_or(href);
    (!href.is_empty()).then_some(href)
}

struct SourcePaint<'a> {
    colors: Palette,
    font: gpui::Font,
    text_px: f32,
    view: gpui::WeakEntity<ComposeView>,
    row: usize,
    window: &'a Window,
    /// The text and width already drawn in a list marker's own column.
    list_prefix: (&'a str, f32),
    signature_swap: Option<identity::FooterFade<'a>>,
    line_styles: Option<&'a body_list::LineStyles>,
    interactive: bool,
    /// Whether the caret asks the list to scroll to it, and how.
    follow_caret: Option<CaretFollow>,
    selection: Option<registers::Selection>,
}

/// How the caret's row scrolls the body list to the caret.
#[derive(Clone, Copy)]
enum CaretFollow {
    /// Scroll only as far as needed to show it.
    Reveal,
    /// Put its bottom at the bottom of a viewport whose content is this
    /// tall, even when it is already visible.
    Bottom(gpui::Pixels),
}

impl SourcePaint<'_> {
    fn line_height(&self) -> gpui::Pixels {
        if self.colors.signature {
            px((20. * self.text_px / 15.).round())
        } else {
            body_line_height(self.text_px)
        }
    }

    fn selected_columns(&self, line: &str, prefix_len: usize) -> Option<Range<usize>> {
        self.selection?
            .selected_columns(self.row, prefix_len + line.chars().count())
    }

    fn linewise_selection(&self) -> bool {
        matches!(self.selection, Some(registers::Selection::Lines { .. }))
    }

    /// Text runs already paint the character range. Fill the rest of a
    /// linewise row, or give a selected empty line one visible cell.
    fn paint_selection(&self, row: gpui::Div, empty: bool, height: Pixels) -> gpui::Div {
        let color = rgb(self.colors.selection);
        let row = if self.linewise_selection() {
            row.bg(color)
        } else if empty {
            row.relative().child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .w(px(8.))
                    .h(height)
                    .bg(color),
            )
        } else {
            row
        };
        #[cfg(test)]
        let row = {
            let source_row = self.row;
            row.debug_selector(move || format!("compose-selected-{source_row}"))
        };
        row
    }
}

/// One source line. On an agent edit's `tinted` background, a link's URL
/// and where it goes take the body colour, so they keep AA there.
fn raw_line(
    line: &str,
    cursor: Option<usize>,
    urls: Urls,
    mode: Mode,
    tinted: bool,
    paint: &SourcePaint,
) -> gpui::Div {
    let prefix = paint.list_prefix.0;
    let styles: std::rc::Rc<[StyleSpan]> = if urls == Urls::Verbatim {
        verbatim_styles(line).into()
    } else if let Some(cache) = paint.line_styles {
        cache.get(line)
    } else {
        line_styles(line).into()
    };
    if paint.interactive
        || !prefix.is_empty()
        || (urls != Urls::Verbatim && cursor.is_some() && line.contains("]("))
    {
        let list_styles;
        let styles = if prefix.is_empty() {
            &*styles
        } else {
            list_styles = list_content_styles(styles.to_vec(), prefix.len());
            &list_styles
        };
        let content = &line[prefix.len()..];
        let source_link = urls == Urls::Source && has_source_link(content, styles);
        if paint.interactive || !prefix.is_empty() || source_link {
            let cursor = cursor.and_then(|col| col.checked_sub(prefix.chars().count()));
            let source = Source {
                line: content,
                cursor: source_cursor_byte(content, cursor, mode),
                mode,
            };
            return clickable_source_line(source, styles, urls, tinted, paint, source_link, None);
        }
    }
    let row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .w_full()
        .min_h(paint.line_height())
        .items_center();
    let colors = paint.colors;
    source_pieces_with_styles(
        line,
        cursor,
        urls == Urls::Source,
        urls,
        mode,
        tinted,
        colors,
        &styles,
    )
    .into_row(row, colors)
}

#[cfg(test)]
fn list_item_styles(line: &str, marker_end: usize) -> Vec<StyleSpan> {
    list_content_styles(line_styles(line), marker_end)
}

fn list_content_styles(mut styles: Vec<StyleSpan>, marker_end: usize) -> Vec<StyleSpan> {
    // Recognize the list marker at the start of the source line. A quote,
    // heading or number at the start of the item itself is literal text.
    styles.retain_mut(|span| {
        if span.start < marker_end {
            return false;
        }
        span.start -= marker_end;
        span.end -= marker_end;
        true
    });
    styles
}

fn has_source_link(line: &str, styles: &[StyleSpan]) -> bool {
    styles.iter().enumerate().any(|(index, span)| {
        span.kind == StyleKind::LinkUrl
            && styles[..index]
                .iter()
                .rev()
                .find(|span| span.kind != StyleKind::LinkText)
                .is_some_and(|span| {
                    span.kind == StyleKind::Marker && &line[span.start..span.end] == "["
                })
    })
}

struct ClickableSourceText {
    text: String,
    runs: Vec<gpui::TextRun>,
    /// Display byte ranges with no counterpart in the Markdown.
    notes: Vec<Range<usize>>,
    /// Source byte counts omitted at each display offset.
    folds: Vec<(usize, usize)>,
    caret: Option<usize>,
}

fn clickable_source_text(
    source: Source<'_>,
    styles: &[StyleSpan],
    urls: Urls,
    tinted: bool,
    font: &gpui::Font,
    colors: Palette,
) -> ClickableSourceText {
    let Source { line, cursor, .. } = source;
    let quiet = if tinted { colors.fg } else { colors.muted };
    let mut text = String::with_capacity(line.len());
    let mut runs = Vec::new();
    let mut notes = Vec::new();
    let mut folds_at = Vec::new();
    let mut label = "";
    let mut caret = cursor;
    for span in styles {
        let slice = &line[span.start..span.end];
        if span.kind == StyleKind::LinkText {
            label = slice;
        }
        let folded = folds(span.kind, urls == Urls::Source, urls);
        if folded {
            folds_at.push((text.len(), slice.len()));
        } else {
            text.push_str(slice);
        }
        // The closing label bracket takes the same color as the opening one.
        let close =
            span.start + usize::from(span.kind == StyleKind::LinkUrl && slice.starts_with(']'));
        for (range, kind) in [
            (span.start..close, StyleKind::Marker),
            (close..span.end, span.kind),
        ] {
            if folded || range.is_empty() {
                continue;
            }
            let mut font = font.clone();
            match kind {
                StyleKind::Strong => font.weight = colors.strong(),
                StyleKind::Em => font.style = gpui::FontStyle::Italic,
                StyleKind::Code => font.family = "monospace".into(),
                _ => {}
            }
            runs.push(gpui::TextRun {
                len: range.len(),
                font,
                color: rgb(source_color(kind, quiet, colors)).into(),
                background_color: (kind == StyleKind::Code).then(|| rgb(colors.code).into()),
                underline: (kind == StyleKind::LinkText).then_some(gpui::UnderlineStyle {
                    thickness: px(1.),
                    ..Default::default()
                }),
                strikethrough: None,
            });
        }
        if span.kind == StyleKind::LinkUrl
            && let Some(note) = url_note(label, slice, urls)
        {
            let start = text.len();
            text.push(' ');
            text.push_str(&display_safe(&note));
            let len = text.len() - start;
            notes.push(start..text.len());
            runs.push(gpui::TextRun {
                len,
                font: font.clone(),
                color: rgb(quiet).into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            });
            if cursor.is_some_and(|cursor| cursor >= span.end)
                && let Some(at) = &mut caret
            {
                *at += len;
            }
        }
    }
    ClickableSourceText {
        text,
        runs,
        notes,
        folds: folds_at,
        caret,
    }
}

fn source_col(
    line: &str,
    notes: &[Range<usize>],
    folds: &[(usize, usize)],
    display_byte: usize,
) -> usize {
    line[..source_byte(line.len(), notes, folds, display_byte)]
        .chars()
        .count()
}

fn source_byte(
    line_len: usize,
    notes: &[Range<usize>],
    folds: &[(usize, usize)],
    display_byte: usize,
) -> usize {
    let added: usize = notes
        .iter()
        .take_while(|note| note.start < display_byte)
        .map(|note| note.end.min(display_byte) - note.start)
        .sum();
    let removed: usize = folds
        .iter()
        .take_while(|(at, _)| *at <= display_byte)
        .map(|(_, count)| count)
        .sum();
    (display_byte - added + removed).min(line_len)
}

fn selected_foreground(colors: Palette) -> u32 {
    crate::theme::ensure_all(colors.fg, &[colors.selection], crate::theme::TEXT_CONTRAST)
}

fn mark_selected_runs(runs: &mut Vec<gpui::TextRun>, range: Range<usize>, colors: Palette) {
    let foreground = rgb(selected_foreground(colors));
    let mut start = 0;
    let old = std::mem::take(runs);
    for run in old {
        let end = start + run.len;
        let left = range.start.clamp(start, end);
        let right = range.end.clamp(left, end);
        for (bytes, selected) in [
            (start..left, false),
            (left..right, true),
            (right..end, false),
        ] {
            if bytes.is_empty() {
                continue;
            }
            let mut part = gpui::TextRun {
                len: bytes.len(),
                ..run.clone()
            };
            if selected {
                part.background_color = Some(rgb(colors.selection).into());
                part.color = foreground.into();
            }
            runs.push(part);
        }
        start = end;
    }
}

/// Pick soft breaks from the shaped advances. Prefer a nearby separator,
/// but use the available space when a URL segment stretches past the edge.
fn focused_link_breaks(
    text: &str,
    shaped: &gpui::WrappedLine,
    width: gpui::Pixels,
) -> Option<Vec<usize>> {
    let mut stops: Vec<_> = shaped
        .runs()
        .iter()
        .flat_map(|run| {
            run.glyphs
                .iter()
                .map(|glyph| (glyph.index, glyph.position.x))
        })
        .collect();
    if !stops.iter().map(|(byte, _)| byte).is_sorted() || !stops.iter().map(|(_, x)| x).is_sorted()
    {
        // Let the platform wrap text whose glyphs reordered for bidi.
        return None;
    }
    stops.dedup_by_key(|(byte, _)| *byte);
    stops.push((text.len(), shaped.unwrapped_layout.width));
    let mut breaks = Vec::new();
    let mut start = 0;
    while start + 1 < stops.len() {
        let limit = stops[start].1 + width;
        let fit = (stops
            .partition_point(|(_, x)| *x <= limit)
            .saturating_sub(1))
        .max(start + 1);
        if fit + 1 == stops.len() {
            break;
        }
        let near_edge = limit - width / 4.;
        let next = (start + 1..=fit)
            .rev()
            .take_while(|&index| stops[index].1 >= near_edge)
            .find(|&index| {
                let at = stops[index].0;
                text[..at].ends_with([' ', '-', '.', '?', '&', '=', '#'])
                    || text[..at].ends_with([':', '/']) && !text[at..].starts_with('/')
            })
            .unwrap_or(fit);
        breaks.push(stops[next].0);
        start = next;
    }
    Some(breaks)
}

/// Materialize visual rows for GPUI while keeping their break bytes out of
/// the editor's source coordinates. Each inserted newline belongs to the
/// preceding text run.
fn wrap_focused_link(
    text: &str,
    runs: Vec<gpui::TextRun>,
    breaks: &[usize],
) -> (String, Vec<gpui::TextRun>, Vec<usize>) {
    let mut wrapped = String::with_capacity(text.len() + breaks.len());
    let mut wrapped_runs = Vec::new();
    let mut newlines = Vec::with_capacity(breaks.len());
    let mut breaks = breaks.iter().copied().peekable();
    let mut start = 0;
    for run in runs {
        let end = start + run.len;
        while let Some(&at) = breaks.peek().filter(|&&at| at <= end) {
            wrapped.push_str(&text[start..at]);
            newlines.push(wrapped.len());
            wrapped.push('\n');
            wrapped_runs.push(gpui::TextRun {
                len: at - start + 1,
                ..run.clone()
            });
            breaks.next();
            start = at;
        }
        if end > start {
            wrapped.push_str(&text[start..end]);
            wrapped_runs.push(gpui::TextRun {
                len: end - start,
                ..run
            });
        }
        start = end;
    }
    (wrapped, wrapped_runs, newlines)
}

fn compose_body_width(window: &Window) -> Pixels {
    // The compose body fills the window, less its two px_5 gutters.
    (window.viewport_size().width - window.rem_size() * 2.5).max(px(1.))
}

/// Shape the whole source line so style and caret boundaries cannot split
/// it into flex columns. The same layout supplies the click and caret positions.
fn clickable_source_line(
    source: Source<'_>,
    styles: &[StyleSpan],
    urls: Urls,
    tinted: bool,
    paint: &SourcePaint,
    source_link: bool,
    joined_rows: Option<body_list::JoinedRows>,
) -> gpui::Div {
    let line = source.line;
    let mode = source.mode;
    let ClickableSourceText {
        text,
        mut runs,
        notes,
        folds,
        mut caret,
    } = clickable_source_text(source, styles, urls, tinted, &paint.font, paint.colors);
    let (prefix, indent) = paint.list_prefix;
    let prefix_len = prefix.chars().count();
    let selected = paint.selected_columns(line, prefix_len);
    let selected_text = selected.as_ref().is_some_and(|range| {
        let display_at = |col: usize| {
            let byte = byte_index(line, col.saturating_sub(prefix_len));
            text.char_indices()
                .map(|(at, _)| at)
                .find(|&at| source_byte(line.len(), &notes, &folds, at) >= byte)
                .unwrap_or(text.len())
        };
        let bytes = display_at(range.start)..display_at(range.end);
        if bytes.is_empty() {
            return false;
        }
        mark_selected_runs(&mut runs, bytes, paint.colors);
        true
    });
    let width = (compose_body_width(paint.window) - px(indent)).max(px(1.));
    let breaks = source_link
        .then(|| {
            paint
                .window
                .text_system()
                .shape_text(text.clone().into(), px(paint.text_px), &runs, None, None)
                .ok()
                .and_then(|lines| focused_link_breaks(&text, lines.first()?, width))
        })
        .flatten();
    let flat_wrap = breaks.is_some();
    let (text, runs, newlines) = match breaks {
        Some(breaks) if !breaks.is_empty() => {
            if let Some(at) = &mut caret {
                *at += breaks.partition_point(|break_at| *break_at <= *at);
            }
            wrap_focused_link(&text, runs, &breaks)
        }
        _ => (text, runs, Vec::new()),
    };
    let empty = text.is_empty();
    let text = gpui::StyledText::new(text).with_runs(runs);
    let layout = text.layout().clone();
    let click_layout = layout.clone();
    let scroll_layout = layout.clone();
    let source_height = paint.line_height();
    let follow = paint.follow_caret;
    let scroll_to_caret = caret.zip(follow).map(|(at, follow)| {
        gpui::canvas(
            move |bounds, window, _| {
                let line_height = scroll_layout.line_height().max(source_height);
                let mut origin = scroll_layout
                    .position_for_index(at)
                    .unwrap_or(bounds.origin);
                if !flat_wrap
                    && let Some(line) = scroll_layout.line_layout_for_index(at)
                    && line
                        .wrap_boundaries()
                        .iter()
                        .any(|wrap| line.runs()[wrap.run_ix].glyphs[wrap.glyph_ix].index == at)
                {
                    origin.y += line_height;
                }
                let bottom = origin.y + line_height;
                // A target as tall as the viewport, ending at the caret, puts
                // the caret's bottom at the viewport's bottom: GPUI aligns a
                // target's top when it is above the viewport and its bottom
                // when it is below.
                let top = match follow {
                    CaretFollow::Reveal => origin.y,
                    CaretFollow::Bottom(room) => bottom - room.max(line_height),
                };
                window.request_autoscroll(gpui::Bounds::from_corners(
                    gpui::point(origin.x, top),
                    gpui::point(origin.x + px(2.), bottom),
                ));
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    });
    let view = paint.view.clone();
    let row = paint.row;
    let line = line.to_owned();
    let expected = format!("{prefix}{line}");
    let colors = paint.colors;
    let block_caret = caret.filter(|_| mode != Mode::Insert && !empty).map(|at| {
        let start = newlines
            .iter()
            .rev()
            .find(|&&newline| newline < at)
            .map_or(0, |newline| newline + 1);
        source_block_caret(layout.clone(), start, at - start, colors)
    });
    let click = std::rc::Rc::new(
        move |event: &gpui::MouseDownEvent, middle: bool, cx: &mut gpui::App| {
            let mut position = event.position - click_layout.bounds().origin;
            let height = click_layout.line_height();
            let row_start = if flat_wrap {
                let visual_row = (position.y / height) as usize;
                position.y = px(0.);
                if visual_row == 0 {
                    0
                } else {
                    let Some(start) = newlines.get(visual_row - 1) else {
                        return;
                    };
                    start + 1
                }
            } else {
                0
            };
            let byte = click_layout
                .line_layout_for_index(row_start)
                .map_or(0, |shaped| {
                    let index = if mode == Mode::Insert {
                        shaped.closest_index_for_position(position, height)
                    } else {
                        shaped.index_for_position(position, height)
                    };
                    row_start + index.unwrap_or_else(|end| end)
                });
            let byte = byte - newlines.partition_point(|newline| *newline < byte);
            let col = source_col(&line, &notes, &folds, byte);
            let _ = view.update(cx, |this, cx| {
                let (row, expected, col) = joined_rows
                    .as_ref()
                    .map_or((row, expected.as_str(), prefix_len + col), |rows| {
                        rows.position(col)
                    });
                if this.place_source_cursor(row, expected, col, cx) && middle {
                    this.paste_primary(cx);
                }
            });
        },
    );
    div()
        .relative()
        .flex()
        .flex_col()
        .w_full()
        .min_w(px(0.))
        .min_h(paint.line_height())
        .text_size(px(paint.text_px))
        .line_height(paint.line_height())
        .cursor_text()
        .when(
            selected.is_some() && (selected_text || empty || paint.linewise_selection()),
            |row| paint.paint_selection(row, empty, paint.line_height()),
        )
        .when(flat_wrap, |row| row.whitespace_nowrap())
        .on_mouse_down(gpui::MouseButton::Left, {
            let click = click.clone();
            move |event, _, cx| click(event, false, cx)
        })
        // Middle-click pastes the primary selection at the pointer.
        .on_mouse_down(gpui::MouseButton::Middle, move |event, _, cx| {
            cx.stop_propagation();
            click(event, true, cx)
        })
        .child(text)
        .children(scroll_to_caret)
        .children(block_caret)
        .when(empty && caret.is_some(), |row| {
            row.child(
                self::caret(colors, mode)
                    .absolute()
                    .top_0()
                    .left_0()
                    .h(paint.line_height()),
            )
        })
        .children(caret.filter(|_| mode == Mode::Insert && !empty).map(|at| {
            gpui::canvas(
                |_, _, _| (),
                move |_, (), window, _| {
                    let Some(mut position) = layout.position_for_index(at) else {
                        return;
                    };
                    let line_height = layout.line_height();
                    // GPUI assigns the wrap boundary to the preceding row.
                    // Draw before the next character on the continuation instead.
                    if !flat_wrap
                        && let Some(shaped) = layout.line_layout_for_index(at)
                        && shaped.wrap_boundaries().iter().any(|wrap| {
                            shaped.runs()[wrap.run_ix].glyphs[wrap.glyph_ix].index == at
                        })
                    {
                        position.x = layout.bounds().left();
                        position.y += line_height;
                    }
                    window.paint_quad(gpui::fill(
                        gpui::Bounds::new(position, gpui::size(px(2.), line_height)),
                        rgb(colors.caret),
                    ));
                },
            )
            .absolute()
            .inset_0()
        }))
}

/// Paint over the cursor's shaped cluster using the same glyphs and positions
/// as the text. A differently coloured text run would break shaping at the
/// caret, changing kerning and ligatures.
fn source_block_caret(
    layout: gpui::TextLayout,
    line_start: usize,
    at: usize,
    colors: Palette,
) -> impl IntoElement {
    gpui::canvas(
        |_, _, _| (),
        move |_, (), window, _| {
            let Some(line) = layout.line_layout_for_index(line_start) else {
                return;
            };
            let Some(mut origin) = layout.position_for_index(line_start) else {
                return;
            };
            origin.x = layout.bounds().left();
            let line_height = layout.line_height();
            paint_source_block_caret(&line, origin, line_height, at, colors, window);
        },
    )
    .absolute()
    .inset_0()
}

fn paint_source_block_caret(
    line: &gpui::WrappedLineLayout,
    origin: gpui::Point<Pixels>,
    line_height: Pixels,
    at: usize,
    colors: Palette,
    window: &mut Window,
) {
    let glyphs = || {
        line.runs().iter().enumerate().flat_map(|(run_ix, run)| {
            run.glyphs.iter().enumerate().map(move |(glyph_ix, glyph)| {
                (gpui::WrapBoundary { run_ix, glyph_ix }, run.font_id, glyph)
            })
        })
    };
    // A ligature or combining sequence can cover several source characters.
    let Some(cluster) = glyphs()
        .map(|(_, _, glyph)| glyph.index)
        .filter(|&index| index <= at)
        .max()
    else {
        if line.len() == 0 {
            window.paint_quad(gpui::fill(
                gpui::Bounds::new(origin, gpui::size(px(12.), line_height)),
                rgb(colors.caret),
            ));
        }
        return;
    };
    let mut glyphs = glyphs().peekable();
    let mut wraps = line.wrap_boundaries().iter().peekable();
    let mut row = 0;
    let mut row_start_x = px(0.);
    while let Some((boundary, _, glyph)) = glyphs.peek() {
        if wraps.next_if_eq(&boundary).is_some() {
            row += 1;
            row_start_x = glyph.position.x;
        }
        if glyph.index == cluster {
            break;
        }
        glyphs.next();
    }
    let Some((_, _, first)) = glyphs.peek() else {
        return;
    };
    let x = first.position.x;
    let mut cluster_glyphs = SmallVec::<[_; 4]>::new();
    while let Some((_, font, glyph)) = glyphs.next_if(|(_, _, glyph)| glyph.index == cluster) {
        cluster_glyphs.push((font, glyph));
    }
    let end = glyphs
        .peek()
        .map_or(line.unwrapped_layout.width, |(_, _, glyph)| {
            glyph.position.x
        });
    let origin = origin + gpui::point(x - row_start_x, line_height * row as f32);
    let bounds = gpui::Bounds::new(origin, gpui::size((end - x).max(px(1.)), line_height));
    window.paint_quad(gpui::fill(bounds, rgb(colors.caret)));
    let baseline = origin.y + (line_height + line.ascent() - line.descent()) / 2.;
    window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
        for (font, glyph) in cluster_glyphs {
            let position = gpui::point(origin.x + glyph.position.x - x, baseline);
            if glyph.is_emoji {
                let _ = window.paint_emoji(position, font, glyph.id, line.font_size());
            } else {
                let _ = window.paint_glyph(
                    position,
                    font,
                    glyph.id,
                    line.font_size(),
                    rgb(colors.bg).into(),
                );
            }
        }
    });
}

fn source_word(text: String, at: Option<usize>, colors: Palette, word: gpui::Div) -> gpui::Div {
    let Some(at) = at else {
        return word.child(text);
    };
    let text = gpui::StyledText::new(text);
    let layout = text.layout().clone();
    word.relative()
        .child(text)
        .child(source_block_caret(layout, 0, at, colors))
}

fn source_cursor_byte(line: &str, cursor: Option<usize>, mode: Mode) -> Option<usize> {
    cursor.map(|col| {
        let col = if mode == Mode::Insert {
            col
        } else {
            col.min(line.chars().count().saturating_sub(1))
        };
        byte_index(line, col)
    })
}

fn source_color(kind: StyleKind, quiet: u32, colors: Palette) -> u32 {
    match kind {
        StyleKind::Marker => colors.marker,
        StyleKind::LinkUrl => quiet,
        StyleKind::LinkText => colors.accent,
        _ => colors.fg,
    }
}

fn verbatim_styles(line: &str) -> Vec<StyleSpan> {
    if line.is_empty() {
        Vec::new()
    } else {
        vec![StyleSpan {
            start: 0,
            end: line.len(),
            kind: StyleKind::Plain,
        }]
    }
}

#[cfg(test)]
fn source_pieces(
    line: &str,
    cursor: Option<usize>,
    show_markers: bool,
    urls: Urls,
    mode: Mode,
    tinted: bool,
    colors: Palette,
) -> Pieces {
    let styles = if urls == Urls::Verbatim {
        verbatim_styles(line)
    } else {
        line_styles(line)
    };
    source_pieces_with_styles(
        line,
        cursor,
        show_markers,
        urls,
        mode,
        tinted,
        colors,
        &styles,
    )
}

/// What a source line shows, piece by piece.
#[allow(clippy::too_many_arguments)]
fn source_pieces_with_styles(
    line: &str,
    cursor: Option<usize>,
    show_markers: bool,
    urls: Urls,
    mode: Mode,
    tinted: bool,
    colors: Palette,
    styles: &[StyleSpan],
) -> Pieces {
    let quiet = if tinted { colors.fg } else { colors.muted };
    if styles.is_empty() {
        let mut pieces = Pieces::default();
        if cursor.is_some() {
            pieces.push(Piece::Caret(mode));
        }
        return pieces;
    }
    let cursor_byte = source_cursor_byte(line, cursor, mode);
    let mut pieces = Pieces::default();
    let mut label = "";
    for span in styles {
        let span_start = span.start.min(line.len());
        let span_end = span.end.min(line.len());
        let slice = &line[span_start..span_end];
        if span.kind == StyleKind::LinkText {
            label = slice;
        }
        let note = (span.kind == StyleKind::LinkUrl)
            .then(|| url_note(label, slice, urls))
            .flatten();
        if folds(span.kind, show_markers, urls) {
            if span.start == 0 && span.kind == StyleKind::Marker {
                pieces.drawn(folded_marker(line, slice, colors));
            }
            if let Some(note) = note {
                pieces.note(note, quiet);
            }
            continue;
        }
        if span.start == 0
            && span.kind == StyleKind::Marker
            && matches!(slice, "- " | "-" | "* " | "*")
        {
            pieces.drawn(
                div()
                    .font_weight(FontWeight(400.))
                    .text_color(rgb(colors.marker))
                    .pr(px(6.))
                    .child(slice.trim().to_string()),
            );
            continue;
        }
        let weight = match span.kind {
            StyleKind::Strong => colors.strong(),
            _ => FontWeight(400.),
        };
        let source = Source {
            line,
            cursor: cursor_byte,
            mode,
        };
        if span.kind == StyleKind::LinkUrl && slice.starts_with(']') {
            // `]` is a marker like the `[` before the label, so both
            // brackets take the same colour.
            source.paint(
                &mut pieces,
                (span_start, span_start + 1),
                colors.marker,
                weight,
                StyleKind::Marker,
            );
            source.paint(
                &mut pieces,
                (span_start + 1, span_end),
                quiet,
                weight,
                span.kind,
            );
        } else {
            let color = source_color(span.kind, quiet, colors);
            source.paint(
                &mut pieces,
                (span_start, span_end),
                color,
                weight,
                span.kind,
            );
        }
        if let Some(note) = note {
            pieces.note(note, quiet);
        }
    }
    if cursor_byte.is_some_and(|at| at >= line.len()) {
        pieces.push(Piece::Caret(mode));
    }
    pieces
}

/// The pieces of a wrapping line of text. The spaces between two pieces
/// join the end of the first one, so a piece the row wraps onto a new
/// line starts at the margin, not a space in.
#[derive(Default)]
struct Pieces(Vec<Piece>);

enum Piece {
    /// Text in one style.
    Span {
        text: String,
        color: u32,
        weight: FontWeight,
        kind: StyleKind,
        caret: Option<usize>,
    },
    Caret(Mode),
    /// Text in the style around it.
    Words(String),
    /// A link's label in the weight around it.
    Link(String),
    /// Anything else, drawn already.
    Drawn(Box<gpui::Div>),
    /// A piece and the spaces after it, which stay on its line.
    Spaced(Box<Piece>, String, Option<usize>),
}

impl Piece {
    /// The piece as row items, word by word, each with whether the row may
    /// break after it: only after a space, as in running text.
    fn render_into(self, out: &mut Vec<(gpui::Div, bool)>, colors: Palette) {
        match self {
            Piece::Span {
                text,
                color,
                weight,
                kind,
                caret,
            } => {
                let mut start = 0;
                for word in words(&text) {
                    let end = start + word.len();
                    let at = caret
                        .filter(|at| (start..end).contains(at))
                        .map(|at| at - start);
                    let item = source_word(
                        word.to_owned(),
                        at,
                        colors,
                        span_style(color, weight, kind, colors.code),
                    );
                    out.push((item.min_w(px(0.)), word.ends_with(' ')));
                    start = end;
                }
            }
            Piece::Words(text) => {
                for word in words(&text) {
                    let item = div().min_w(px(0.)).child(word.to_string());
                    out.push((item, word.ends_with(' ')));
                }
            }
            Piece::Link(text) => {
                for word in words(&text) {
                    let item = div()
                        .min_w(px(0.))
                        .text_color(rgb(colors.accent))
                        .underline()
                        .child(word.to_string());
                    out.push((item, word.ends_with(' ')));
                }
            }
            Piece::Caret(mode) => out.push((caret(colors, mode), false)),
            Piece::Drawn(div) => out.push((*div, false)),
            Piece::Spaced(piece, spaces, at) => {
                piece.render_into(out, colors);
                let gap = source_word(spaces, at, colors, div().flex_shrink_0());
                match out.pop() {
                    Some((last, _)) => {
                        out.push((div().flex().min_w(px(0.)).child(last).child(gap), true))
                    }
                    None => out.push((gap, true)),
                }
            }
        }
    }
}

/// A run of text cut after each run of spaces: "is attached, " gives
/// "is ", "attached, ". A leading indent stays with the first word.
fn words(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let lead = rest.len() - rest.trim_start_matches(' ').len();
        let word = rest[lead..].find(' ').map_or(rest.len(), |at| lead + at);
        let end = word + (rest[word..].len() - rest[word..].trim_start_matches(' ').len());
        let (head, tail) = rest.split_at(end);
        rest = tail;
        Some(head)
    })
}

impl Pieces {
    fn push(&mut self, piece: Piece) {
        self.0.push(piece);
    }

    fn drawn(&mut self, piece: gpui::Div) {
        self.push(Piece::Drawn(Box::new(piece)));
    }

    /// Spaces after the last piece, wherever the row breaks.
    fn space(&mut self, spaces: &str, caret: Option<usize>) {
        if spaces.is_empty() {
            return;
        }
        match self.0.pop() {
            Some(Piece::Spaced(piece, mut more, at)) => {
                let at = at.or_else(|| caret.map(|caret| more.len() + caret));
                more.push_str(spaces);
                self.push(Piece::Spaced(piece, more, at));
            }
            Some(last) => self.push(Piece::Spaced(Box::new(last), spaces.to_string(), caret)),
            None => self.push(Piece::Words(spaces.to_string())),
        }
    }

    /// A note after a link, a space away from it.
    fn note(&mut self, note: String, color: u32) {
        self.space(" ", None);
        self.push(Piece::Span {
            text: display_safe(&note),
            color,
            weight: FontWeight(400.),
            kind: StyleKind::Plain,
            caret: None,
        });
    }

    /// Text whose leading spaces join the piece before it. A line's own
    /// indent stays where it is.
    fn text(&mut self, text: &str, paint: impl FnOnce(String) -> Piece) {
        self.text_at(text, None, |text, _| paint(text));
    }

    fn text_at(
        &mut self,
        text: &str,
        caret: Option<usize>,
        paint: impl FnOnce(String, Option<usize>) -> Piece,
    ) {
        let lead = if self.0.is_empty() {
            0
        } else {
            text.len() - text.trim_start_matches(' ').len()
        };
        self.space(&text[..lead], caret.filter(|&at| at < lead));
        if lead < text.len() {
            self.push(paint(
                text[lead..].to_string(),
                caret.and_then(|at| at.checked_sub(lead)),
            ));
        }
    }

    /// The row, flowing like running text: it breaks only after a space,
    /// so a word split by the cursor or by a style change (`plan](url)`)
    /// stays whole, and a word wider than the row breaks inside itself.
    fn into_row(self, row: gpui::Div, colors: Palette) -> gpui::Div {
        let mut items = Vec::new();
        for piece in self.0 {
            piece.render_into(&mut items, colors);
        }
        let mut row = row;
        let mut word: Vec<gpui::Div> = Vec::new();
        let flush = |row: gpui::Div, word: &mut Vec<gpui::Div>| match word.len() {
            0 => row,
            1 => row.children(word.drain(..)),
            _ => row.child(div().flex().min_w(px(0.)).children(word.drain(..))),
        };
        for (item, breaks) in items {
            word.push(item);
            if breaks {
                row = flush(row, &mut word);
            }
        }
        flush(row, &mut word)
    }
}

/// A source line being painted, with the cursor in it if it has one.
struct Source<'a> {
    line: &'a str,
    cursor: Option<usize>,
    mode: Mode,
}

impl Source<'_> {
    /// Paint bytes `start..end` in one style. Only the insert caret takes
    /// space in the row.
    fn paint(
        &self,
        pieces: &mut Pieces,
        (start, end): (usize, usize),
        color: u32,
        weight: FontWeight,
        kind: StyleKind,
    ) {
        let slice = &self.line[start..end];
        let span = |text, caret| Piece::Span {
            text,
            color,
            weight,
            kind,
            caret,
        };
        let caret = self
            .cursor
            .filter(|at| (start..end).contains(at))
            .map(|at| at - start);
        if self.mode == Mode::Insert
            && let Some(at) = caret
        {
            let (left, right) = split_at_char_boundary(slice, at);
            pieces.text_at(left, None, span);
            pieces.push(Piece::Caret(self.mode));
            pieces.text_at(right, None, span);
        } else {
            pieces.text_at(slice, caret, span);
        }
    }
}

fn folded_marker(line: &str, source: &str, colors: Palette) -> gpui::Div {
    let trimmed = line.trim_start();
    let indent = " ".repeat(line.len() - trimmed.len());
    if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
        return div()
            .font_weight(FontWeight(700.))
            .text_color(rgb(colors.accent))
            .child(format!("{indent}• "));
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 && trimmed.as_bytes().get(digits) == Some(&b'.') {
        return styled_span(
            &format!("{indent}{}. ", &trimmed[..digits]),
            colors.accent,
            FontWeight(400.),
            StyleKind::Plain,
            colors.code,
        );
    }
    if trimmed.starts_with('>') {
        // Reserve the raw prefix's width in the current font so showing
        // the Markdown marker leaves the quote text in place.
        return div()
            .relative()
            .whitespace_nowrap()
            .font_weight(FontWeight::NORMAL)
            .child(div().opacity(0.).child(source.to_owned()))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .text_color(rgb(colors.dim))
                    .child("│"),
            );
    }
    div()
}

fn styled_span(
    text: &str,
    color: u32,
    weight: FontWeight,
    kind: StyleKind,
    code_bg: u32,
) -> gpui::Div {
    span_style(color, weight, kind, code_bg).child(text.to_string())
}

fn span_style(color: u32, weight: FontWeight, kind: StyleKind, code_bg: u32) -> gpui::Div {
    let mut node = div().text_color(rgb(color)).font_weight(weight);
    if kind == StyleKind::Code {
        node = node.font_family("monospace").bg(rgb(code_bg)).rounded_sm();
    }
    if kind == StyleKind::Em {
        node = node.italic();
    }
    if kind == StyleKind::LinkText {
        node = node.underline();
    }
    node
}

fn caret(colors: Palette, mode: Mode) -> gpui::Div {
    let width = if mode == Mode::Insert { 5. } else { 12. };
    div()
        .w(px(width))
        .h(px(22.))
        .flex_shrink_0()
        .bg(rgb(colors.caret))
}

/// A compose draft in the inbox's reading pane: the compose window's
/// rendering, at the inbox's text size. Links show where they go by the
/// editor's rules: an agent's draft shows each link's host, the person's
/// own a label that reads as an address and goes elsewhere. Its text loses
/// bidi and invisible format characters, as headers do.
pub(crate) fn render_draft_doc(
    doc: &StyledDoc,
    agent: bool,
    theme: &crate::theme::Theme,
) -> gpui::Div {
    let links = if agent { Links::Host } else { Links::Label };
    let paint = Paint {
        mono_family: theme.mono_family.as_deref(),
        ..Paint::compose(links, theme.ui_px)
    };
    render_doc(
        &safe_doc(doc),
        Path::new(""),
        paint,
        palette_from_theme(theme),
    )
}

/// `doc` with each text run through [`text_safe`].
fn safe_doc(doc: &StyledDoc) -> StyledDoc {
    fn inlines(items: &[fell_core::compose::Inline]) -> Vec<fell_core::compose::Inline> {
        use fell_core::compose::Inline;
        items
            .iter()
            .map(|item| match item {
                Inline::Text(text) => Inline::Text(text_safe(text)),
                Inline::LineBreak => Inline::LineBreak,
                Inline::Code(text) => Inline::Code(text_safe(text)),
                Inline::Em(inner) => Inline::Em(inlines(inner)),
                Inline::Strong(inner) => Inline::Strong(inlines(inner)),
                Inline::Link { text, href } => Inline::Link {
                    text: text_safe(text),
                    href: href.clone(),
                },
                Inline::Image { alt, src } => Inline::Image {
                    alt: text_safe(alt),
                    src: src.clone(),
                },
            })
            .collect()
    }
    fn safe_block(block: &fell_core::compose::Block) -> fell_core::compose::Block {
        let body = match &block.body {
            BlockBody::Heading {
                level,
                inlines: items,
            } => BlockBody::Heading {
                level: *level,
                inlines: inlines(items),
            },
            BlockBody::Paragraph {
                inlines: items,
                break_rows,
            } => BlockBody::Paragraph {
                inlines: inlines(items),
                break_rows: break_rows.clone(),
            },
            BlockBody::List {
                ordered,
                start,
                items,
            } => BlockBody::List {
                ordered: *ordered,
                start: *start,
                items: items.iter().map(|item| inlines(item)).collect(),
            },
            BlockBody::Quote { blocks } => BlockBody::Quote {
                blocks: blocks.iter().map(safe_block).collect(),
            },
            BlockBody::Code { text } => BlockBody::Code {
                text: text_safe(text),
            },
            BlockBody::Verbatim { text } => BlockBody::Verbatim {
                text: text_safe(text),
            },
            BlockBody::Image { alt, src } => BlockBody::Image {
                alt: text_safe(alt),
                src: src.clone(),
            },
        };
        fell_core::compose::Block {
            source: block.source,
            body,
        }
    }
    StyledDoc {
        blocks: doc.blocks.iter().map(safe_block).collect(),
    }
}

/// Body text without bidi controls and invisible format characters, which
/// could reorder what a line reads as. Line breaks and tabs stay.
fn text_safe(text: &str) -> String {
    text.split('\n')
        .map(|line| {
            line.split('\t')
                .map(display_safe)
                .collect::<Vec<_>>()
                .join("\t")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_doc(doc: &StyledDoc, folder: &Path, mut paint: Paint<'_>, colors: Palette) -> gpui::Div {
    let pitch = px(ReaderText::Body.line_height(paint.text_px));
    paint.reading = true;
    paint.line_height = pitch;
    render_blocks(
        div().text_size(px(paint.text_px)).line_height(pitch),
        &doc.blocks,
        folder,
        paint,
        colors,
        None,
    )
}

#[cfg(test)]
#[test]
fn a_wrapped_preview_heading_fits_its_font_on_every_line() {
    use std::{cell::Cell, rc::Rc};

    let mut app = gpui::TestAppContext::single();
    let window = app.add_empty_window();
    for ui_px in [13., 15., 30.] {
        let font_size = px(ui_px * 1.75);
        let width = font_size * 4.;
        let heights = Rc::new(Cell::new([px(0.); 2]));
        let measured = heights.clone();
        window.draw(
            gpui::point(px(0.), px(0.)),
            gpui::size(width, px(300.)),
            |_, _| {
                div()
                    .w(width)
                    .flex()
                    .flex_col()
                    .children(["# Gate", "# Gate Gate Gate"].map(|source| {
                        render_doc(
                            &markdown_to_doc(source),
                            Path::new(""),
                            Paint::compose(Links::Target, ui_px),
                            palette(ThemeKind::Dark),
                        )
                    }))
                    .on_children_prepainted(move |bounds, _, _| {
                        measured.set([bounds[0].size.height, bounds[1].size.height]);
                    })
            },
        );
        let [one_line, wrapped] = heights.get();
        assert!(one_line >= font_size, "{ui_px}px UI: {one_line:?}");
        assert!(
            (one_line - font_size * 1.25).abs() <= px(0.5),
            "{ui_px}px UI"
        );
        assert!(
            (wrapped - one_line * 3.).abs() <= px(1.),
            "{ui_px}px UI: {wrapped:?}"
        );
    }
}

fn quote_scroll_fade(scroll: gpui::ScrollHandle, background: u32, top: bool) -> impl IntoElement {
    gpui::canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let offset = scroll.offset().y;
            let hidden = if top {
                -offset
            } else {
                scroll.max_offset().y + offset
            };
            if hidden > px(1.) {
                window.paint_quad(gpui::fill(
                    bounds,
                    crate::theme::scroll_fade(background, top),
                ));
            }
        },
    )
    .absolute()
    .left_0()
    .right_0()
    .when(top, |fade| fade.top_0())
    .when(!top, |fade| fade.bottom_0())
    .h(px(24.))
}

fn render_structured_quote(
    doc: &fell_render::StyledDocument,
    window: &Window,
    paint: Paint<'_>,
    colors: Palette,
) -> gpui::Div {
    use crate::render::{
        BlockColumn, BlockColumns, ImageGallery, ListMarkerFont, blocks_column_spaced,
        reading_measure,
    };

    let palette = crate::render::Palette {
        background: colors.bg,
        foreground: colors.fg,
        dimmed: colors.dim,
        accent: colors.accent,
        quote: motion::mix(colors.bg, colors.fg, 0.42),
        code_bg: colors.code,
        border: motion::mix(colors.bg, colors.fg, 0.2),
        surface: colors.panel,
    };
    let mut style = window.text_style();
    style.font_size = px(paint.text_px).into();
    let markers = ListMarkerFont::new(window, style, paint.mono_family);
    let width = (f32::from(window.viewport_size().width) - 44.0).max(1.0);
    let measure = width.min(reading_measure(paint.text_px));
    let column = BlockColumn::reading(
        (width, 0.0),
        (measure, 0.0, measure),
        0.0,
        (width, width),
        colors.bg,
    );
    blocks_column_spaced(
        &doc.blocks,
        &palette,
        false,
        &ImageGallery::default(),
        BlockColumns::from(column).with_links(false),
        fell_render::reader_paragraph_gap(paint.text_px),
        &markers,
    )
    .text_size(px(paint.text_px))
}

fn render_blocks(
    container: gpui::Div,
    blocks: &[fell_core::compose::Block],
    folder: &Path,
    paint: Paint<'_>,
    colors: Palette,
    source: Option<body_list::StyledSource<'_>>,
) -> gpui::Div {
    let mut column = container.flex().flex_col();
    let mut previous = None;
    for block in blocks {
        let mut painted = render_block_with_source(
            block,
            folder,
            paint,
            colors,
            source.and_then(|source| source.block(block.source)),
        );
        if previous.is_some() && !joins_previous(previous, Some(&block.body)) {
            painted = if paint.reading {
                let gap = match (previous, &block.body) {
                    (_, BlockBody::Heading { .. }) => paint.text_px,
                    (Some(BlockBody::Heading { .. }), _) => paint.text_px * 0.35,
                    _ => fell_render::reader_paragraph_gap(paint.text_px),
                };
                painted.mt(px(gap))
            } else if matches!(block.body, BlockBody::Heading { .. }) {
                painted.mt_4()
            } else {
                painted.mt_2()
            };
        }
        previous = Some(&block.body);
        column = column.child(painted);
    }
    column
}

/// How a styled link shows where it goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Links {
    /// The draft as the recipient reads it: the label alone, as on a line
    /// the cursor is not on. A label that reads as an address but goes
    /// somewhere else still shows where.
    Label,
    /// The label, then the host it goes to, dimmed: an agent's draft,
    /// whose every link the person has not yet checked.
    Host,
    /// The label, then the destination, dimmed: the HTML preview before
    /// send and the quoted original.
    Target,
}

/// Where a link goes, muted after its label.
/// How styled blocks paint: how links show, and the body text size that
/// headings and list markers scale from.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Paint<'a> {
    links: Links,
    text_px: f32,
    mono_family: Option<&'a str>,
    preserve_quote_tabs: bool,
    reading: bool,
    line_height: gpui::Pixels,
    attachments: Option<&'a [AttachmentView]>,
}

impl Paint<'_> {
    fn compose(links: Links, text_px: f32) -> Self {
        Self {
            links,
            text_px,
            mono_family: None,
            preserve_quote_tabs: false,
            reading: false,
            line_height: body_line_height(text_px),
            attachments: None,
        }
    }
}

fn render_block(
    block: &fell_core::compose::Block,
    folder: &Path,
    paint: Paint<'_>,
    colors: Palette,
) -> gpui::Div {
    render_block_with_source(block, folder, paint, colors, None)
}

fn render_block_with_source(
    block: &fell_core::compose::Block,
    folder: &Path,
    paint: Paint<'_>,
    colors: Palette,
    source: Option<body_list::StyledSource<'_>>,
) -> gpui::Div {
    let links = paint.links;
    let clickable = |element| match source {
        Some(source) => source.clickable(element, source.lines.first()),
        None => element,
    };
    match &block.body {
        BlockBody::Heading { level, inlines } => {
            let font_size = paint.text_px * if *level <= 1 { 1.75 } else { 1.375 };
            clickable(
                div()
                    .font_weight(FontWeight(680.))
                    .text_size(px(font_size))
                    .when(paint.reading, |heading| {
                        heading.line_height(px(ReaderText::Heading.line_height(font_size)))
                    })
                    .child(render_inlines(inlines, links, colors)),
            )
        }
        BlockBody::Paragraph {
            inlines,
            break_rows,
        } => {
            let mut starts = source
                .into_iter()
                .flat_map(|source| source.paragraph_lines(break_rows));
            let mut with_row = |row: gpui::Div| {
                let row = row.when(!break_rows.is_empty(), |row| {
                    row.line_height(paint.line_height).min_h(paint.line_height)
                });
                match source {
                    Some(source) => source.clickable(row, starts.next()),
                    None => row,
                }
            };
            if let Some(lines) = plain_lines(inlines) {
                // Plain text wraps at the window's edge, one line per break.
                lines
                    .into_iter()
                    .fold(div().flex().flex_col(), |column, line| {
                        let line = if paint.preserve_quote_tabs && line.contains('\t') {
                            expand_quote_tabs(&line).into_owned()
                        } else {
                            line
                        };
                        column.child(with_row(div().w_full().child(line)))
                    })
            } else if let Some(lines) = split_hard_breaks(inlines, links, colors) {
                lines
                    .into_iter()
                    .fold(div().flex().flex_col(), |column, line| {
                        column.child(with_row(inline_row(line, colors)))
                    })
            } else {
                clickable(div().child(render_inlines(inlines, links, colors)))
            }
        }
        BlockBody::List {
            ordered,
            start,
            items,
        } => {
            let mut markers = source.into_iter().flat_map(|source| {
                source
                    .lines
                    .iter()
                    .filter(|line| fell_core::compose::list_marker(line.text).is_some())
            });
            let mut list = styled_list(paint);
            for (index, item) in items.iter().enumerate() {
                let row = styled_list_item(*ordered, *start, index, item, paint, colors);
                let row = match source {
                    Some(source) => source.clickable(row, markers.next()),
                    None => row,
                };
                list = list.child(row);
            }
            list
        }
        BlockBody::Quote { blocks } => {
            let lines = source.map(body_list::StyledSource::dequoted);
            render_blocks(
                quote_surface(colors),
                blocks,
                folder,
                Paint {
                    preserve_quote_tabs: true,
                    ..paint
                },
                colors,
                source
                    .zip(lines.as_deref())
                    .map(|(source, lines)| body_list::StyledSource { lines, ..source }),
            )
        }
        BlockBody::Code { text } => clickable(code_surface(colors).p_2().child(
            crate::render::PreText::new(
                &expand_quote_tabs(text),
                paint.mono_family.map(SharedString::new),
            ),
        )),
        BlockBody::Verbatim { text } => {
            let mut starts = source
                .into_iter()
                .flat_map(|source| source.lines.iter().skip(1));
            text.split('\n')
                .fold(div().flex().flex_col(), |column, line| {
                    let row = div().w_full().min_h(px(24.)).child(line.to_string());
                    column.child(match source {
                        Some(source) => source.clickable(row, starts.next()),
                        None => row,
                    })
                })
        }
        BlockBody::Image { alt, src } => {
            clickable(image_block(alt, src, folder, paint.attachments, colors))
        }
    }
}

fn styled_list(paint: Paint<'_>) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .when(paint.reading, |list| {
            list.gap(px(fell_render::reader_list_gap(paint.text_px)))
        })
        .line_height(paint.line_height)
}

fn styled_list_item(
    ordered: bool,
    start: u64,
    index: usize,
    item: &[fell_core::compose::Inline],
    paint: Paint<'_>,
    colors: Palette,
) -> gpui::Div {
    let label = list_label(ordered, start, index);
    let marker = list_bullet(&label, paint.text_px, colors);
    #[cfg(test)]
    let marker = marker.debug_selector(move || format!("compose-styled-marker-{label}"));
    list_row(marker, render_inlines(item, paint.links, colors))
}

/// Split an explicit break while retaining inline styling on both sides.
fn split_hard_breaks(
    inlines: &[fell_core::compose::Inline],
    links: Links,
    colors: Palette,
) -> Option<Vec<Pieces>> {
    use fell_core::compose::Inline;
    if !inlines.iter().any(Inline::has_line_break) {
        return None;
    }
    let mut rows = vec![Pieces::default()];
    for inline in inlines {
        if matches!(inline, Inline::LineBreak) {
            rows.push(Pieces::default());
            continue;
        }
        if let Inline::Link { text, href } = inline
            && text.contains('\n')
        {
            for (index, label) in text.split('\n').enumerate() {
                if index > 0 {
                    rows.push(Pieces::default());
                }
                rows.last_mut().unwrap().push(Piece::Link(label.to_owned()));
            }
            if let Some(target) = shown_target(text, href, links) {
                rows.last_mut().unwrap().note(target, colors.muted);
            }
            continue;
        }
        if let Inline::Em(inner) | Inline::Strong(inner) = inline
            && let Some(children) = split_hard_breaks(inner, links, colors)
        {
            for (index, child) in children.into_iter().enumerate() {
                if index > 0 {
                    rows.push(Pieces::default());
                }
                let child = inline_row(child, colors);
                let wrapped = match inline {
                    Inline::Em(_) => div().italic().child(child),
                    _ => div().font_weight(colors.strong()).child(child),
                };
                rows.last_mut().unwrap().drawn(wrapped);
            }
        } else {
            push_inline_piece(rows.last_mut().unwrap(), inline, links, colors);
        }
    }
    Some(rows)
}

#[cfg(test)]
#[test]
fn a_multiline_link_warns_once_based_on_its_whole_label() {
    let inlines = [fell_core::compose::Inline::Link {
        text: "example.com\nread more".into(),
        href: "https://other.example/page".into(),
    }];
    let rows = split_hard_breaks(&inlines, Links::Label, palette(ThemeKind::Dark)).unwrap();
    assert!(matches!(rows[0].0.as_slice(), [Piece::Link(_)]));
    assert!(
        matches!(rows[1].0.as_slice(), [_, Piece::Span { text, .. }] if text == "(other.example)")
    );
}

fn quote_surface(colors: Palette) -> gpui::Div {
    div()
        .border_l(px(2.))
        .border_color(rgb(colors.dim))
        .pl_3()
        .text_color(rgb(colors.dim))
}

fn code_surface(colors: Palette) -> gpui::Div {
    div().w_full().bg(rgb(colors.panel))
}

/// Expand tabs at the same eight-column stops as the HTML quote.
fn expand_quote_tabs(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('\t') {
        return text.into();
    }
    let mut expanded = String::with_capacity(text.len());
    let mut column = 0;
    for ch in text.chars() {
        if ch == '\t' {
            let spaces = 8 - column % 8;
            expanded.extend(std::iter::repeat_n(' ', spaces));
            column += spaces;
        } else {
            expanded.push(ch);
            column = if ch == '\n' { 0 } else { column + 1 };
        }
    }
    expanded.into()
}

#[cfg(test)]
#[test]
fn quoted_tabs_keep_empty_table_columns_in_the_composer() {
    assert_eq!(
        expand_quote_tabs("Route\t\tReady\nPier\t\tYes"),
        "Route           Ready\nPier            Yes",
    );
}

fn body_line_height(text_px: f32) -> gpui::Pixels {
    px(ReaderText::Body.line_height(text_px).round())
}

fn list_label(ordered: bool, start: u64, index: usize) -> String {
    if ordered {
        format!("{}.", start.saturating_add(index as u64))
    } else {
        "•".into()
    }
}

fn list_bullet(label: &str, text_px: f32, colors: Palette) -> gpui::Div {
    div()
        .whitespace_nowrap()
        .text_size(px(text_px * 1.125))
        .font_weight(FontWeight(700.))
        .text_color(rgb(colors.accent))
        .child(label.to_owned())
}

fn list_row(marker: gpui::Div, content: gpui::Div) -> gpui::Div {
    div()
        .flex()
        .items_start()
        .gap_2()
        .child(marker.flex_shrink_0())
        .child(content.flex_1().min_w(px(0.)))
}

/// A paragraph that is only text, split at its line breaks. `None` when it
/// has links, emphasis, code or images, which keep their inline layout.
fn plain_lines(inlines: &[fell_core::compose::Inline]) -> Option<Vec<String>> {
    let mut text = String::new();
    for inline in inlines {
        match inline {
            fell_core::compose::Inline::Text(part) => text.push_str(part),
            fell_core::compose::Inline::LineBreak => text.push('\n'),
            _ => return None,
        }
    }
    Some(text.split('\n').map(str::to_string).collect())
}

fn render_inlines(
    inlines: &[fell_core::compose::Inline],
    links: Links,
    colors: Palette,
) -> gpui::Div {
    inline_row(inline_pieces(inlines, links, colors), colors)
}

fn inline_row(pieces: Pieces, colors: Palette) -> gpui::Div {
    pieces.into_row(div().flex().flex_row().flex_wrap(), colors)
}

fn inline_pieces(inlines: &[fell_core::compose::Inline], links: Links, colors: Palette) -> Pieces {
    let mut pieces = Pieces::default();
    for inline in inlines {
        push_inline_piece(&mut pieces, inline, links, colors);
    }
    pieces
}

fn push_inline_piece(
    pieces: &mut Pieces,
    inline: &fell_core::compose::Inline,
    links: Links,
    colors: Palette,
) {
    match inline {
        fell_core::compose::Inline::Text(text) => {
            pieces.text(text, Piece::Words);
        }
        fell_core::compose::Inline::LineBreak => pieces.drawn(div().w_full().h_0().flex_none()),
        fell_core::compose::Inline::Strong(inner) => pieces.drawn(
            div()
                .font_weight(colors.strong())
                .child(render_inlines(inner, links, colors)),
        ),
        fell_core::compose::Inline::Em(inner) => {
            pieces.drawn(div().italic().child(render_inlines(inner, links, colors)));
        }
        fell_core::compose::Inline::Code(text) => pieces.drawn(
            div()
                .font_family("monospace")
                .bg(rgb(colors.code))
                .px_1()
                .rounded_sm()
                .child(text.clone()),
        ),
        fell_core::compose::Inline::Link { text, href } => {
            pieces.push(Piece::Link(text.clone()));
            if let Some(target) = shown_target(text, href, links) {
                pieces.note(target, colors.muted);
            }
        }
        fell_core::compose::Inline::Image { alt, .. } => {
            pieces.drawn(div().child(alt.clone()));
        }
    }
}

fn image_block(
    alt: &str,
    src: &str,
    folder: &Path,
    attachments: Option<&[AttachmentView]>,
    colors: Palette,
) -> gpui::Div {
    let block = div().flex().flex_col().items_start().gap_1();
    let expected = attachments
        .and_then(|files| files.iter().find(|file| file.path == src))
        .and_then(|file| file.file_stamp);
    if attachments.is_some() && expected.is_none() {
        return missing_image(block, alt, colors);
    }
    let Some(preview) = preview_file(folder, src, expected) else {
        return missing_image(block, alt, colors);
    };
    block.child(
        div().pb(px(16.)).child(
            img(preview.image)
                .w(px(preview.width))
                .h(px(preview.height))
                .object_fit(gpui::ObjectFit::Contain),
        ),
    )
}

fn missing_image(block: gpui::Div, alt: &str, colors: Palette) -> gpui::Div {
    block.child(div().text_color(rgb(colors.dim)).child(alt.to_string()))
}

struct Preview {
    image: Arc<RenderImage>,
    width: f32,
    height: f32,
}

const MAX_FILE_BYTES: u64 = 4_000_000;
const MAX_DECODE_EDGE: u32 = 8_192;
const MAX_DECODE_ALLOC: u64 = 64 * 1024 * 1024;
const DISPLAY_WIDTH: u32 = 420;
const MAX_CACHE_ENTRIES: usize = 8;
const MAX_CACHE_BYTES: usize = 16 * 1024 * 1024;

enum Slot {
    Ready {
        stamp: FileStamp,
        used: u64,
        bytes: usize,
        image: Arc<RenderImage>,
        width: f32,
        height: f32,
    },
    Rejected {
        stamp: FileStamp,
        used: u64,
    },
}

impl Slot {
    fn used(&self) -> u64 {
        match self {
            Slot::Ready { used, .. } | Slot::Rejected { used, .. } => *used,
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Slot::Ready { bytes, .. } => *bytes,
            Slot::Rejected { .. } => 0,
        }
    }
}

struct PreviewCache {
    entries: HashMap<PathBuf, Slot>,
    clock: u64,
}

fn preview_cache() -> &'static Mutex<PreviewCache> {
    static CACHE: std::sync::OnceLock<Mutex<PreviewCache>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(PreviewCache {
            entries: HashMap::new(),
            clock: 0,
        })
    })
}

/// Drops previews for a draft that is no longer open.
fn release_previews(folder: &Path) {
    let Ok(mut cache) = preview_cache().lock() else {
        return;
    };
    cache.entries.retain(|path, _| !path.starts_with(folder));
}

fn preview_file(folder: &Path, src: &str, expected: Option<FileStamp>) -> Option<Preview> {
    let path = fell_core::compose::image_file(folder, src)?;
    let mut cache = preview_cache().lock().ok()?;
    cache.entries.retain(|cached, _| cached.is_file());
    let meta = std::fs::metadata(&path).ok()?;
    let stamp = FileStamp::of(&meta);
    if expected.is_some_and(|expected| expected != stamp) {
        return None;
    }
    if !meta.is_file() || stamp.len > MAX_FILE_BYTES {
        remember(&mut cache, &path, stamp, None);
        return None;
    }
    if let Some(hit) = cache.entries.get(&path) {
        let same = match hit {
            Slot::Ready {
                stamp: cached_stamp,
                ..
            }
            | Slot::Rejected {
                stamp: cached_stamp,
                ..
            } => *cached_stamp == stamp,
        };
        if same {
            return match hit {
                Slot::Ready {
                    image,
                    width,
                    height,
                    ..
                } => Some(Preview {
                    image: Arc::clone(image),
                    width: *width,
                    height: *height,
                }),
                Slot::Rejected { .. } => None,
            };
        }
    }
    drop(cache);
    let (bytes, read_stamp) = fell_core::compose::read_image_preview(folder, src, MAX_FILE_BYTES)?;
    if read_stamp != stamp {
        return None;
    }
    let preview = preview_bytes(&bytes);
    let mut cache = preview_cache().lock().ok()?;
    if FileStamp::of(&std::fs::metadata(&path).ok()?) != stamp {
        return None;
    }
    remember(&mut cache, &path, stamp, preview.as_ref());
    preview
}

fn remember(cache: &mut PreviewCache, path: &Path, stamp: FileStamp, preview: Option<&Preview>) {
    cache.clock = cache.clock.wrapping_add(1);
    let used = cache.clock;
    let slot = if let Some(preview) = preview {
        let bytes = (preview.width * preview.height * 4.) as usize;
        if bytes > MAX_CACHE_BYTES {
            cache.entries.remove(path);
            return;
        }
        Slot::Ready {
            stamp,
            used,
            bytes,
            image: Arc::clone(&preview.image),
            width: preview.width,
            height: preview.height,
        }
    } else {
        Slot::Rejected { stamp, used }
    };
    cache.entries.insert(path.to_path_buf(), slot);
    while cache.entries.len() > MAX_CACHE_ENTRIES
        || cache.entries.values().map(Slot::bytes).sum::<usize>() > MAX_CACHE_BYTES
    {
        let Some(oldest) = cache
            .entries
            .iter()
            .filter(|(cached, _)| *cached != path)
            .min_by_key(|(_, slot)| slot.used())
            .map(|(cached, _)| cached.clone())
        else {
            break;
        };
        cache.entries.remove(&oldest);
    }
}

fn preview_bytes(bytes: &[u8]) -> Option<Preview> {
    if bytes.is_empty() || u64::try_from(bytes.len()).ok()? > MAX_FILE_BYTES {
        return None;
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODE_EDGE);
    limits.max_image_height = Some(MAX_DECODE_EDGE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits);
    let image = reader.decode().ok()?;
    let (width, height) = fitted(image.width(), image.height())?;
    let image = if image.width() == width && image.height() == height {
        image
    } else {
        image.resize(width, height, image::imageops::FilterType::Triangle)
    };
    Some(Preview {
        image: render_rgba(image.into_rgba8()),
        width: width as f32,
        height: height as f32,
    })
}

fn fitted(width: u32, height: u32) -> Option<(u32, u32)> {
    if width == 0 || height == 0 {
        return None;
    }
    if width <= DISPLAY_WIDTH {
        return Some((width, height));
    }
    let height = u32::try_from(u64::from(height) * u64::from(DISPLAY_WIDTH) / u64::from(width))
        .ok()?
        .max(1);
    Some((DISPLAY_WIDTH, height))
}

fn render_rgba(mut data: image::RgbaImage) -> Arc<RenderImage> {
    for pixel in data.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let frame = Frame::new(data);
    let frames = SmallVec::<[Frame; 1]>::from_vec(vec![frame]);
    Arc::new(RenderImage::new(frames))
}

fn attachment_row(snap: &Snapshot, colors: Palette, wide: bool) -> gpui::Div {
    let own = snap
        .attachments
        .iter()
        .map(|file| {
            if file.missing {
                format!("{} missing", display_safe(&file.name))
            } else if file.inline {
                format!("{} inline", file.name)
            } else {
                file.name.clone()
            }
        })
        .collect::<Vec<_>>()
        .join("  ·  ");
    // Surface omitted files even while the forwarded quote is folded.
    let dropped = snap
        .forwarded
        .as_ref()
        .and_then(|forward| forward.not_forwarded.as_deref())
        .map(|names| format!("{} not forwarded", display_safe(names)));
    let empty = own.is_empty() && dropped.is_none();
    let row = div()
        .flex()
        .when(!wide, |row| row.flex_col())
        .min_w(px(0.))
        .px_5()
        .py_2()
        .bg(rgb(colors.panel))
        .text_color(rgb(colors.fg))
        .border_t_1()
        .border_color(rgb(colors.rule))
        .child(
            div()
                .min_w(px(0.))
                .when(empty, |label| label.text_color(rgb(colors.muted)))
                .child(if empty {
                    "No attachments".to_string()
                } else if own.is_empty() {
                    "Attachments\u{a0}\u{a0}".to_string()
                } else {
                    format!("Attachments\u{a0}\u{a0}{own}")
                }),
        );
    // The dropped files are the value when the draft has none of its own;
    // beside files it has, they follow a dot. A narrow window gives them a
    // line of their own rather than cut them.
    row.children(dropped.map(|dropped| {
        let lead = if own.is_empty() || !wide {
            ""
        } else {
            "\u{a0}\u{a0}·\u{a0}\u{a0}"
        };
        div()
            .min_w(px(0.))
            .text_color(rgb(colors.error))
            .child(format!("{lead}{dropped}"))
    }))
}

/// Outcomes are kept in memory for each draft, including sends whose editor
/// was closed or switched to another draft before SMTP answered.
#[derive(Default)]
struct SendAttempts {
    next: u64,
    by_draft: HashMap<String, (u64, Option<SendFailure>)>,
}

impl gpui::Global for SendAttempts {}

impl SendAttempts {
    fn start(&mut self, id: &str) -> u64 {
        self.next += 1;
        self.by_draft.insert(id.to_string(), (self.next, None));
        self.next
    }

    fn finish(&mut self, id: &str, generation: u64, failure: Option<SendFailure>) -> bool {
        let Some((current, seen)) = self.by_draft.get_mut(id) else {
            return false;
        };
        if *current != generation {
            return false;
        }
        if failure.is_some() {
            *seen = failure;
        } else {
            self.clear(id);
        }
        true
    }

    fn failure(&self, id: &str) -> Option<&SendFailure> {
        self.by_draft
            .get(id)
            .and_then(|(_, failure)| failure.as_ref())
    }

    fn clear(&mut self, id: &str) {
        self.by_draft.remove(id);
    }
}

#[derive(Default)]
struct SendFeedbackState {
    /// Changes with the draft or an explicit send, invalidating older reads.
    generation: u64,
    readiness: Option<AccountConfigError>,
}

impl SendFeedbackState {
    fn invalidate_readiness(&mut self) {
        self.generation += 1;
    }

    fn switch_draft(&mut self) {
        self.invalidate_readiness();
        self.readiness = None;
    }

    fn update_readiness(&mut self, generation: u64, readiness: Option<AccountConfigError>) -> bool {
        if generation != self.generation || self.readiness == readiness {
            return false;
        }
        self.readiness = readiness;
        true
    }

    fn update_account_config(
        &mut self,
        session: &mut fell_core::compose::DraftSession,
        generation: u64,
        result: Result<Option<fell_core::AccountConfig>, AccountConfigError>,
    ) -> bool {
        if generation != self.generation {
            return false;
        }
        let changed = match &result {
            Ok(Some(config)) => session.set_identities(config.compose_identities()),
            _ => false,
        };
        self.update_readiness(generation, result.err()) || changed
    }

    fn feedback<'a>(
        &'a self,
        lock: Option<SendLock>,
        attempt: Option<&'a SendFailure>,
    ) -> Option<SendFeedback<'a>> {
        match (lock, attempt) {
            (Some(SendLock::Sent), _) => Some(SendFeedback::Confirmed),
            (Some(SendLock::MaybeSent), Some(SendFailure::MaybeSent(detail))) => {
                Some(SendFeedback::Uncertain(Some(detail)))
            }
            (Some(SendLock::MaybeSent), _) => Some(SendFeedback::Uncertain(None)),
            (None, Some(SendFailure::Unavailable(error))) => Some(SendFeedback::Unavailable {
                error,
                attempted: true,
            }),
            (None, Some(SendFailure::NotSent(detail))) => Some(SendFeedback::NotSent(detail)),
            (None, Some(SendFailure::CredentialsRejected(detail))) => {
                Some(SendFeedback::CredentialsRejected(detail))
            }
            (None, _) => self
                .readiness
                .as_ref()
                .map(|error| SendFeedback::Unavailable {
                    error,
                    attempted: false,
                }),
            _ => None,
        }
    }
}

enum SendFeedback<'a> {
    Unavailable {
        error: &'a AccountConfigError,
        attempted: bool,
    },
    NotSent(&'a str),
    CredentialsRejected(&'a str),
    Uncertain(Option<&'a str>),
    Confirmed,
}

impl<'a> SendFeedback<'a> {
    fn detail(&self) -> Option<&'a str> {
        match self {
            Self::Unavailable { error, .. } => Some(&error.detail),
            Self::NotSent(detail) | Self::CredentialsRejected(detail) => Some(detail),
            Self::Uncertain(detail) => *detail,
            Self::Confirmed => None,
        }
    }
}

/// Delivery feedback wraps independently of the editor's one-line key hints.
fn send_feedback_view(
    feedback: SendFeedback<'_>,
    state: SendPanel,
    scroll: &gpui::ScrollHandle,
    colors: Palette,
) -> gpui::Div {
    let (title, guidance, sent_help, actions) = match (&feedback, state) {
        (_, SendPanel::ConfirmUnlock) => (
            "Unlock this draft?",
            "Sending again may deliver a duplicate. Unlocking only restores editing and Send.",
            None,
            "y unlock  ·  Esc cancel",
        ),
        (
            SendFeedback::Unavailable {
                error,
                attempted: true,
            },
            _,
        ) => ("Not sent", error.recovery, None, ":details  ·  :dismiss"),
        (
            SendFeedback::Unavailable {
                error,
                attempted: false,
            },
            _,
        ) => ("Send unavailable", error.recovery, None, ":details"),
        (SendFeedback::NotSent(_), _) => (
            "Not sent",
            "Edit the draft and try again.",
            None,
            ":details  ·  :dismiss",
        ),
        (SendFeedback::CredentialsRejected(_), _) => (
            "Not sent · SMTP sign-in failed",
            SMTP_AUTH_RECOVERY,
            None,
            ":details  ·  :dismiss",
        ),
        (SendFeedback::Uncertain(detail), _) => (
            "Delivery uncertain",
            "Close with :q, open Sent with gs, then sync with Space s.",
            Some("A matching copy confirms the send. Until then, delivery is unknown."),
            if detail.is_some() {
                ":details  ·  :unlock"
            } else {
                ":unlock"
            },
        ),
        (SendFeedback::Confirmed, _) => (
            "Send confirmed",
            "This draft is read-only. Open Sent with gs in the inbox.",
            None,
            ":q close",
        ),
    };
    div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap_1()
        .px_4()
        .py_2()
        .border_t_1()
        .border_color(rgb(colors.rule))
        .bg(rgb(colors.panel))
        .text_size(px(14.))
        .child(
            div()
                .text_color(rgb(if matches!(feedback, SendFeedback::Confirmed) {
                    colors.accent
                } else {
                    colors.error
                }))
                .font_weight(FontWeight(600.))
                .child(title),
        )
        .child(guidance)
        .children(sent_help.map(|line| div().child(line)))
        .children(if state == SendPanel::Details {
            feedback.detail().map(|detail| {
                div()
                    .id("send-details")
                    .max_h(px(170.))
                    .overflow_y_scroll()
                    .track_scroll(scroll)
                    .text_color(rgb(colors.fg))
                    .child(
                        detail
                            .lines()
                            .map(display_safe)
                            .collect::<Vec<_>>()
                            .join("\n"),
                    )
            })
        } else {
            None
        })
        .child(
            div()
                .text_color(rgb(colors.accent))
                .child(if state == SendPanel::Details {
                    "Esc close  ·  j/k scroll"
                } else {
                    actions
                }),
        )
}

/// Why send is blocked, as the status bar says it. A new draft has nobody
/// to send to yet: that is a block only once the person tries to send it.
fn shown_send_block(snap: &Snapshot, send_tried: bool) -> Option<&String> {
    snap.send_block
        .as_ref()
        .filter(|reason| send_tried || reason.as_str() != NO_RECIPIENT)
}

/// Whether the status line already gives the reason send is blocked, as a
/// failed send does.
fn repeats_block(status: &str, reason: &str) -> bool {
    !idle_status(status) && status.contains(reason)
}

/// A status that says nothing the mode word does not.
fn idle_status(status: &str) -> bool {
    matches!(status, "" | "normal" | "insert")
}

struct ComposeStatus<'a> {
    keymap: &'a crate::keymap::Keymap,
    mode: &'a str,
    note: &'a str,
    notice_opacity: Option<f32>,
    draft_save: Option<(DraftSaveStatus, f32)>,
    invalid_recipients: bool,
    ui_px: f32,
    hidden_fresh: usize,
}

/// One line, in the inbox's style: mode and hints on the left, send on
/// the right, `key action` pairs separated by ` · `, in the mono face.
/// `measure` gives a text's width at a size, in the bar's face.
type StatusMeasure<'a> = &'a dyn Fn(&str, f32) -> f32;

fn status_bar(
    status: ComposeStatus<'_>,
    snap: &Snapshot,
    send_tried: bool,
    colors: Palette,
    width: f32,
    measure: StatusMeasure<'_>,
) -> gpui::Div {
    let wide = width >= crate::present::DRAFT_STATUS_WIDE;
    let ComposeStatus {
        keymap,
        mode,
        note,
        notice_opacity,
        draft_save,
        invalid_recipients,
        ui_px,
        hidden_fresh,
    } = status;
    let idle = idle_status(note);
    let saved =
        draft_save.filter(|(status, _)| idle && (hidden_fresh == 0 || status.warning().is_some()));
    let warning = saved.is_some_and(|(status, _)| status.warning().is_some());
    let missing_attachment = snap.attachments.iter().any(|file| file.missing);
    let size = ui_px - if wide { 1. } else { 2. };
    let right = if invalid_recipients || warning {
        Vec::new()
    } else {
        status_right(snap, note, send_tried, wide, keymap)
    };
    let gap = 8.;
    let dot_px = measure("·", size);
    let parts_px = |parts: &[(String, Tone, bool)]| -> f32 {
        let texts: f32 = parts.iter().map(|(text, _, _)| measure(text, size)).sum();
        let joins = parts.len().saturating_sub(1) as f32;
        texts + joins * (dot_px + 2. * gap)
    };
    // The room the message has: the row, less its padding, the right
    // group, the 16px between the groups, the mode and its dot, and a
    // little for the shaped width running under the painted.
    let mode_px = if mode.is_empty() {
        0.
    } else {
        measure(mode, size) + dot_px + 2. * gap
    };
    let has_right = !right.is_empty();
    let right_room = if has_right {
        parts_px(&right) + 16.
    } else {
        0.
    };
    let room = width - 32. - right_room - mode_px - 4.;
    let recipient_note = if idle && saved.is_none() && hidden_fresh > 0 {
        let noun = if hidden_fresh == 1 {
            "recipient"
        } else {
            "recipients"
        };
        let full = format!("{hidden_fresh} first-time {noun} hidden");
        let compact = format!("{hidden_fresh} first-time hidden");
        [full, compact]
            .into_iter()
            .find(|label| measure(label, size) <= room)
            .unwrap_or_default()
    } else {
        String::new()
    };
    let (message, color, opacity) = match saved {
        Some((DraftSaveStatus::Local, alpha)) => ("saved", colors.dim, alpha),
        Some((DraftSaveStatus::Server, alpha)) => {
            let label = if measure("saved to Drafts", size) <= room {
                "saved to Drafts"
            } else {
                "saved"
            };
            (label, colors.dim, alpha)
        }
        Some((DraftSaveStatus::ServerFailed, alpha)) if missing_attachment => {
            (crate::present::DRAFT_SAVE_PREFIX, colors.error, alpha)
        }
        Some((status, alpha)) => (
            status.warning().unwrap_or_default(),
            if status == DraftSaveStatus::ServerFailed {
                colors.error
            } else {
                colors.warning
            },
            alpha,
        ),
        None if idle => (recipient_note.as_str(), colors.fg, 1.),
        None => notice_opacity.map_or((note, colors.fg, 1.), |alpha| (note, colors.dim, alpha)),
    };
    let message = std::borrow::Cow::Borrowed(message);
    let log_key = (!missing_attachment
        && saved.is_some_and(|(status, _)| status == DraftSaveStatus::ServerFailed))
    .then(|| crate::keymap::binding_text(keymap, crate::keymap::Action::OpenDiagnosticLog));
    let log_tail = log_key.as_ref().map(|key| format!(" · {key} for log"));
    let message = log_tail
        .as_ref()
        .map_or(message.clone(), |tail| format!("{message}{tail}").into());
    const INVALID_PREFIX: &str = "invalid address ";
    let invalid = message
        .strip_prefix("invalid address `")
        .and_then(|s| s.strip_suffix('`'));
    let plain = invalid.map(|fragment| format!("{INVALID_PREFIX}{fragment}"));
    let with_key = |text: &str| {
        if let Some(key) = &log_key
            && let Some(base) = log_tail.as_deref().and_then(|tail| text.strip_suffix(tail))
        {
            return measure(base, size)
                + measure(" · ", size)
                + measure(key, size)
                + measure(" for log", size);
        }
        measure(text, size)
    };
    let message = fit_status(plain.as_deref().unwrap_or(&message), room, &with_key);
    let dot = || div().text_color(rgb(colors.dim)).child("·");
    let mut left = div()
        .flex()
        .flex_1()
        .gap_2()
        .min_w(px(0.))
        .overflow_hidden();
    if !mode.is_empty() {
        left = left.child(
            div()
                .flex_shrink_0()
                .text_color(rgb(colors.dim))
                .child(mode.to_string()),
        );
    }
    if !message.is_empty() {
        let invalid_span = (invalid.is_some() && message.len() > INVALID_PREFIX.len())
            .then(|| INVALID_PREFIX.len()..message.len());
        let fitted = log_tail
            .as_deref()
            .and_then(|tail| message.strip_suffix(tail));
        let text = if let (Some(base), Some(key)) = (fitted, log_key) {
            div()
                .flex()
                .items_baseline()
                .child(format!("{base} · "))
                .child(div().text_color(rgb(colors.accent)).child(key))
                .child(" for log")
        } else {
            div().child(
                gpui::StyledText::new(message).with_highlights(invalid_span.map(|span| {
                    (
                        span,
                        gpui::HighlightStyle {
                            color: Some(rgb(colors.error).into()),
                            ..Default::default()
                        },
                    )
                })),
            )
        };
        if !mode.is_empty() {
            left = left.child(dot().opacity(opacity));
        }
        left = left.child(
            div()
                .min_w(px(0.))
                .whitespace_nowrap()
                .overflow_hidden()
                .text_color(rgb(color))
                .opacity(opacity)
                .child(text),
        );
    }
    let mut right_group = div().flex().flex_shrink_0().gap_2();
    for (index, (text, tone, bold)) in right.into_iter().enumerate() {
        if index > 0 {
            right_group = right_group.child(dot());
        }
        let part = div().text_color(rgb(tone.of(colors))).child(text);
        right_group = right_group.child(if bold {
            part.font_weight(FontWeight(600.))
        } else {
            part
        });
    }
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_x(px(16.))
        .px(px(16.))
        .h(px((size * 1.35).ceil() + 13.))
        .bg(rgb(colors.panel))
        .border_t_1()
        .border_color(rgb(colors.rule))
        .text_size(px(size))
        .child(left)
        .when(has_right, |bar| bar.child(right_group))
}

/// Drop trailing status parts as units. Only the first part can be shortened.
fn fit_status(text: &str, room: f32, measure: &dyn Fn(&str) -> f32) -> String {
    let mut prefix = text;
    while measure(prefix) > room {
        let Some((rest, _)) = prefix.rsplit_once(" · ") else {
            return fit_words(prefix, room, measure);
        };
        prefix = rest;
    }
    prefix.to_owned()
}

/// Which palette colour a status part takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Fg,
    Dim,
    Accent,
}

impl Tone {
    fn of(self, colors: Palette) -> u32 {
        match self {
            Tone::Fg => colors.fg,
            Tone::Dim => colors.dim,
            Tone::Accent => colors.accent,
        }
    }
}

/// The status bar's right group, as (text, colour, bold) parts joined by
/// dots: send and the unreviewed count, or why send is blocked.
fn status_right(
    snap: &Snapshot,
    status: &str,
    send_tried: bool,
    wide: bool,
    keymap: &crate::keymap::Keymap,
) -> Vec<(String, Tone, bool)> {
    match shown_send_block(snap, send_tried) {
        // The message on the left already says why: one message at a time.
        Some(reason) if repeats_block(status, reason) => Vec::new(),
        Some(reason)
            if snap
                .issues
                .iter()
                .any(|issue| issue.missing_attachment.is_some() && &issue.message == reason) =>
        {
            Vec::new()
        }
        // The confirmation panel already says the draft went out.
        Some(_) if snap.send_lock_reason() == Some(SendLock::Sent.reason()) => Vec::new(),
        Some(reason) if reason.as_str() == SendLock::InFlight.reason() => {
            vec![("Sending…".into(), Tone::Fg, false)]
        }
        // The delivery panel already supplies the outcome and recovery.
        Some(reason) if reason == SendLock::MaybeSent.reason() || reason == SEND_UNAVAILABLE => {
            Vec::new()
        }
        // Narrow: the reason alone says send is blocked, and leaves the
        // message on the left its room. A missing recipient says so in two
        // words, so "send blocked" stays and reads as a block, not advice.
        Some(reason) => {
            let mut parts = Vec::new();
            if wide || reason.as_str() == NO_RECIPIENT {
                parts.push(("send blocked".into(), Tone::Dim, false));
            }
            parts.push((
                if !wide && reason.as_str() == NO_RECIPIENT {
                    "no recipient".to_string()
                } else {
                    reason.clone()
                },
                Tone::Fg,
                false,
            ));
            parts
        }
        None => {
            let key = crate::keymap::binding_text(keymap, crate::keymap::Action::SendDraft);
            let mut parts = vec![(format!("{key} send"), Tone::Fg, false)];
            if snap.unreviewed > 0 {
                // Sending accepts these, so they stand out.
                parts.push((
                    format!("{} unreviewed", snap.unreviewed),
                    Tone::Accent,
                    true,
                ));
            }
            parts
        }
    }
}

/// `text` broken into lines no wider than `max_px`, at spaces, with no
/// space kept at either end of a line. A word wider than a line is broken
/// inside itself.
fn break_lines(text: &str, max_px: f32, measure: &dyn Fn(&str) -> f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let joined = if line.is_empty() {
            word.to_string()
        } else {
            format!("{line} {word}")
        };
        if measure(&joined) <= max_px {
            line = joined;
            continue;
        }
        if !line.is_empty() {
            lines.push(std::mem::take(&mut line));
        }
        // A word too wide for a line of its own: as many characters as fit
        // on each line, at least one.
        let mut rest = word;
        while measure(rest) > max_px {
            let chars: Vec<(usize, char)> = rest.char_indices().collect();
            let cut = (1..chars.len())
                .rev()
                .map(|count| chars[count].0)
                .find(|at| measure(&rest[..*at]) <= max_px)
                .unwrap_or_else(|| chars.get(1).map_or(rest.len(), |(at, _)| *at));
            lines.push(rest[..cut].to_string());
            rest = &rest[cut..];
            if rest.is_empty() {
                break;
            }
        }
        line = rest.to_string();
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// `text` cut to `max_px` at a word, with `…`: never mid-glyph, never
/// ending on a separator. A single word too long for the room is cut
/// inside itself.
fn fit_words(text: &str, max_px: f32, measure: &dyn Fn(&str) -> f32) -> String {
    if measure(text) <= max_px {
        return text.to_string();
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    for keep in (1..words.len()).rev() {
        let mut kept = words[..keep].to_vec();
        while kept
            .last()
            .is_some_and(|word| !word.chars().any(char::is_alphanumeric))
        {
            kept.pop();
        }
        if kept.is_empty() {
            continue;
        }
        let joined = kept.join(" ");
        // A word already cut ("is…”") says the text goes on.
        let candidate = if joined.trim_end_matches(['\u{201d}', '"']).ends_with('…') {
            joined
        } else {
            format!("{joined}…")
        };
        if measure(&candidate) <= max_px {
            return candidate;
        }
    }
    fit_px(text, max_px, measure)
}

fn which_key(
    colors: Palette,
    width: Pixels,
    preview: bool,
    group: LeaderGroup,
    keymap: &crate::keymap::Keymap,
) -> gpui::Div {
    let is_root = group == LeaderGroup::Root;
    let entries: Vec<_> = if is_root {
        LeaderGroup::GROUPS
            .iter()
            .map(|&(key, label, _)| (key, label))
            .collect()
    } else {
        group.actions().to_vec()
    };
    // Align to the edit's edges in the editor and sit inside the frame
    // when the HTML preview is open.
    let (left, right, bottom) = if preview {
        let inset = 2. * PREVIEW_INSET;
        (inset, inset, inset)
    } else {
        (10., 20., 12.)
    };
    div()
        .absolute()
        .bottom(px(bottom))
        .left(px(left))
        .w(px(232.).min((width - px(left + right)).max(px(0.))))
        .flex()
        .flex_col()
        .gap_1()
        .bg(rgb(colors.panel))
        .border_1()
        .border_color(rgb(colors.selection))
        .p_3()
        .text_sm()
        .child(
            div()
                .pb_1()
                .text_color(rgb(colors.dim))
                .font_family("monospace")
                .child(group.prefix(keymap)),
        )
        .children(entries.into_iter().map(|(key, label)| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .w_4()
                        .flex_none()
                        .font_family("monospace")
                        .text_color(rgb(colors.accent))
                        .child(key),
                )
                .child(div().flex_1().child(label))
                .children(is_root.then(|| div().text_color(rgb(colors.dim)).child("›")))
        }))
}

const DISCARD_DRAFT_LABEL: &str = "Discard draft";

fn palette_view(
    query: &str,
    commands: &'static str,
    can_discard: bool,
    can_pick_from: bool,
    colors: Palette,
) -> gpui::Div {
    let discard_selected = palette_action(query) == Some("discard");
    let from_selected = palette_action(query) == Some("from");
    div()
        .absolute()
        .top(px(80.))
        .left(px(80.))
        .right(px(80.))
        .bg(rgb(colors.panel))
        .border_1()
        .border_color(rgb(colors.accent))
        .p_3()
        .child(format!(":{query}"))
        .child(div().text_sm().text_color(rgb(colors.dim)).child(commands))
        .when(
            can_discard && (query.trim().is_empty() || discard_selected),
            |panel| {
                panel.child(
                    div()
                        .mt_2()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .text_sm()
                        .when(discard_selected, |row| row.bg(rgb(colors.selection)))
                        .child(DISCARD_DRAFT_LABEL)
                        .child(div().text_color(rgb(colors.dim)).child("Space m d")),
                )
            },
        )
        .when(
            can_pick_from && (query.trim().is_empty() || from_selected),
            |panel| {
                panel.child(
                    div()
                        .mt_2()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .text_sm()
                        .when(from_selected, |row| row.bg(rgb(colors.selection)))
                        .child("Choose From")
                        .child(
                            div()
                                .text_color(rgb(colors.dim))
                                .child("Ctrl-f · Space c f"),
                        ),
                )
            },
        )
}

/// The HTML preview before send. It covers the fields and the body, from
/// under the header to the Attachments divider, inset 12px on every side.
/// Deferred,
/// so it paints over the scrim that dims the rest of the window.
fn preview_panel(
    snap: &Snapshot,
    colors: Palette,
    text_px: f32,
    theme: &crate::theme::Theme,
) -> gpui::Deferred {
    let doc = markdown_to_doc(&snap.body);
    deferred(
        div()
            .absolute()
            .inset_0()
            .bg(rgb(colors.bg))
            .p(px(PREVIEW_INSET))
            .child(
                div()
                    .id("html-preview")
                    .size_full()
                    .border_1()
                    .border_color(rgb(colors.accent))
                    .bg(rgb(colors.bg))
                    .map(|panel| elevation::panel(panel, theme))
                    .p_4()
                    .overflow_y_scroll()
                    // 4px over the line leading: an 8px gap to the first line.
                    .child(
                        div()
                            .mb_1()
                            .text_sm()
                            .text_color(rgb(colors.dim))
                            .child("HTML preview"),
                    )
                    .child(render_doc(
                        &doc,
                        Path::new(""),
                        Paint::compose(Links::Target, text_px),
                        colors,
                    )),
            ),
    )
}

const PREVIEW_INSET: f32 = 12.;

fn join_addrs(addresses: &[fell_core::compose::AddressView]) -> String {
    addresses
        .iter()
        .map(|address| address.raw.clone())
        .collect::<Vec<_>>()
        .join(", ")
}

fn empty_snapshot(id: &str) -> Snapshot {
    Snapshot {
        id: id.to_string(),
        revision: 0,
        frame: DraftFrame::default(),
        from: String::new(),
        to: Vec::new(),
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: String::new(),
        body: String::new(),
        in_reply_to: None,
        hunks: Vec::new(),
        issues: Vec::new(),
        notices: Vec::new(),
        attachments: Vec::new(),
        unreviewed: 0,
        quoted: None,
        structured_quote: None,
        quoted_excerpt: false,
        quoted_excerpt_lines: None,
        open: false,
        focused: false,
        send_block: None,
        text: String::new(),
        send_requested_by: None,
        reply_context: None,
        reply_to_unverified: false,
        forwarded: None,
        agent_authored: false,
    }
}

/// Stores the editor text. One insert burst is one undo step: the group the
/// first keystroke opened stays open until the insert ends.
fn record_body(session: &mut fell_core::compose::DraftSession, body: String, mode: Mode) {
    session.set_body_from_user(body);
    if mode != Mode::Insert {
        session.end_user_change();
    }
}

fn stored_quote(snap: &Snapshot) -> Option<&str> {
    snap.quoted
        .as_deref()
        .filter(|html| !html.trim().is_empty())
}

/// The destination shown after a link label, so a changed URL is visible
/// before send. Omitted when the label already is the URL.
fn link_target(text: &str, href: &str) -> Option<String> {
    let href = href.trim();
    if href.is_empty() || href == text.trim() && idn_place(href).is_none() {
        return None;
    }
    Some(format!("({})", ascii_target(href)))
}

/// The destination a styled link shows after its label, if any.
///
/// The person's own words show the label alone, unless the label reads as
/// an address that is not where the link goes. An agent's words show the
/// host too, unless the label already names it. A host in another script
/// always shows, in its `xn--` form, so a look-alike cannot pass.
fn shown_target(text: &str, href: &str, links: Links) -> Option<String> {
    let href = href.trim();
    if href.is_empty() {
        return None;
    }
    match links {
        Links::Target => link_target(text, href),
        Links::Host | Links::Label => {
            let mut places = text
                .split_whitespace()
                .filter_map(|word| place_of_word(word, links))
                .peekable();
            (idn_place(href).is_some()
                || (links == Links::Host && places.peek().is_none())
                || place_mismatch(places, place_of_href(href).as_ref(), without_www))
            .then(|| format!("({})", link_host(href)))
        }
    }
}

/// Where a link goes, in brief: its host (`xn--` for an IDN), the address
/// of a `mailto:`, or else the whole target.
fn link_host(href: &str) -> String {
    match place_of_href(href) {
        Some(Place::Host(host)) => without_www(&host).to_owned(),
        Some(Place::Mail { address, .. }) => address,
        Some(Place::UserInfo) | None => ascii_target(href),
    }
}

/// The whole target, an IDN host or mail domain in `xn--` form.
fn ascii_target(href: &str) -> String {
    let href = href.trim();
    if href.is_ascii() {
        return href.to_string();
    }
    let Ok(url) = url::Url::parse(href) else {
        return href.to_string();
    };
    match mail_addresses(&url) {
        // A mail address has no host to the URL parser, so its domain
        // would show percent-encoded: it shows as the address it is.
        Some(addresses) => {
            let query = url.query().map(|query| format!("?{query}"));
            format!(
                "mailto:{}{}",
                addresses.join(","),
                query.unwrap_or_default()
            )
        }
        None => url.to_string(),
    }
}

/// The `xn--` form of where a link goes, when it is not plain ASCII: the
/// host, or a `mailto:` address, whose domain is a host too.
fn idn_place(href: &str) -> Option<String> {
    let url = url::Url::parse(href.trim()).ok()?;
    let idn = |host: &str| host.split('.').any(|label| label.starts_with("xn--"));
    if let Some(addresses) = mail_addresses(&url) {
        return addresses
            .iter()
            .any(|address| {
                address
                    .rsplit_once('@')
                    .is_some_and(|(_, domain)| idn(domain))
            })
            .then(|| addresses.join(","));
    }
    let host = url.host_str()?;
    idn(host).then(|| host.to_string())
}

/// The addresses of a `mailto:` link, each domain in lowercase `xn--`
/// form. `None` for any other link.
fn mail_addresses(url: &url::Url) -> Option<Vec<String>> {
    if !url.scheme().eq_ignore_ascii_case("mailto") {
        return None;
    }
    let addresses = url
        .path()
        .split(',')
        .filter_map(|one| {
            let (local, domain) = one.trim().rsplit_once('@')?;
            Some(format!(
                "{}@{}",
                local.to_lowercase(),
                ascii_domain(domain)?
            ))
        })
        .collect::<Vec<_>>();
    (!addresses.is_empty()).then_some(addresses)
}

/// A place a label or a link names: a host, or a mail address.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Place {
    /// Lowercase ASCII form, including the `www.` label if present.
    Host(String),
    Mail {
        address: String,
        domain: String,
    },
    /// A URL label with credentials can give the impression of another host.
    UserInfo,
}

impl Place {
    fn domain(&self) -> Option<&str> {
        match self {
            Place::Host(host) | Place::Mail { domain: host, .. } => Some(host),
            Place::UserInfo => None,
        }
    }
}

/// The ASCII (`xn--`) lowercase form of a domain, without the root's
/// trailing dot. A percent-encoded name decodes first.
fn ascii_domain(host: &str) -> Option<String> {
    let url = url::Url::parse(&format!("http://{host}/")).ok()?;
    let host = url.host_str()?;
    Some(host.strip_suffix('.').unwrap_or(host).to_string())
}

fn without_www(host: &str) -> &str {
    host.strip_prefix("www.").unwrap_or(host)
}

fn place_of_href(href: &str) -> Option<Place> {
    let url = url::Url::parse(href.trim()).ok()?;
    if let Some(addresses) = mail_addresses(&url) {
        // More than one address reads as none of them alone.
        let (_, domain) = addresses.last()?.rsplit_once('@')?;
        return Some(Place::Mail {
            domain: domain.to_string(),
            address: addresses.join(","),
        });
    }
    if url.scheme().eq_ignore_ascii_case("mailto") {
        return None;
    }
    ascii_domain(url.host_str()?).map(Place::Host)
}

/// The place one word of a label reads as, if it reads as one at all:
/// a scheme (`https://…`), an address with `@`, or a dotted name ending
/// in letters. In the user's draft a bare IP can also name a host.
fn place_of_word(word: &str, links: Links) -> Option<Place> {
    let word_char =
        |ch: char| ch.is_alphanumeric() || matches!(ch, '/' | '-' | '_' | '@' | ':' | '%' | '~');
    if links == Links::Label {
        // Keep IPv6 brackets long enough to distinguish an optional port.
        let literal = word.trim_matches(|ch| !(word_char(ch) || matches!(ch, '[' | ']')));
        if let Some(host) = literal_ip_host(literal) {
            return Some(Place::Host(host));
        }
    }
    let word = word.trim_matches(|ch| !word_char(ch));
    let lower = word.to_lowercase();
    let lower = lower.strip_prefix("mailto:").unwrap_or(&lower);
    if let Some((_, rest)) = lower.split_once("://") {
        let url = url::Url::parse(lower).ok()?;
        // The parser can discard an empty userinfo marker, but it is still
        // present in the label the reader sees.
        let authority = rest.split(['/', '\\', '?', '#']).next().unwrap_or_default();
        if authority.contains('@') || !url.username().is_empty() || url.password().is_some() {
            return Some(Place::UserInfo);
        }
        return url.host_str().and_then(ascii_domain).map(Place::Host);
    }
    if let Some((local, domain)) = lower.rsplit_once('@')
        && !local.is_empty()
    {
        let domain = domain.split(['?', '#']).next()?;
        let domain = ascii_domain(dotted_name(domain.strip_suffix('.').unwrap_or(domain))?)?;
        let address = format!("{local}@{domain}");
        return Some(Place::Mail { address, domain });
    }
    let name = lower.split(['/', '?', '#']).next()?;
    let name = without_port(name);
    // `paypal.com./login` names paypal.com: the root's dot is no part of it.
    let name = name.strip_suffix('.').unwrap_or(name);
    ascii_domain(dotted_name(name)?).map(Place::Host)
}

fn without_port(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(host, port)| {
        if port.chars().all(|ch| ch.is_ascii_digit()) {
            host
        } else {
            name
        }
    })
}

/// A bare IP in the same form as a URL host.
fn literal_ip_host(word: &str) -> Option<String> {
    let name = word.split(['/', '?', '#']).next()?;
    // For IPv6 without brackets, every colon belongs to the address.
    if let Ok(ip) = name.parse::<Ipv6Addr>() {
        return Some(url::Host::<String>::Ipv6(ip).to_string());
    }
    let name = without_port(name);
    if !name.starts_with('[')
        && !name
            .chars()
            .next()
            .is_some_and(|ch| ch.is_numeric() || ch == '%')
    {
        return None;
    }
    match url::Host::parse(name).ok()? {
        url::Host::Ipv4(ip) => {
            let label = name.strip_suffix('.').unwrap_or(name);
            let mut fields = label.rsplit('.');
            let tail = fields.next()?;
            // A short decimal or version label is ordinary text. Retain
            // shorthand when the last field actually packs multiple octets,
            // and let the URL parser normalize hexadecimal and escapes.
            let ordinary_number = label.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                && match fields.count() {
                    0 => ip.octets()[0] == 0,
                    1 | 2 => tail.parse::<u8>().is_ok(),
                    _ => false,
                };
            (!ordinary_number).then(|| ip.to_string())
        }
        ip @ url::Host::Ipv6(_) => Some(ip.to_string()),
        url::Host::Domain(_) => None,
    }
}

/// `name` when it reads as a domain: two or more dotted parts, the last
/// of them letters.
fn dotted_name(name: &str) -> Option<&str> {
    let parts: Vec<&str> = name.split('.').collect();
    let last = parts.last()?;
    let letters = last.chars().count() >= 2 && last.chars().all(char::is_alphabetic)
        || last.starts_with("xn--");
    (parts.len() >= 2 && parts.iter().all(|part| !part.is_empty()) && letters).then_some(name)
}

/// The destination to show in the reader and whether the label names
/// another registrable domain or mailbox.
pub(crate) fn reader_link_destination(text: &str, href: &str) -> Option<(String, bool)> {
    let target = place_of_href(href)?;
    let words = text.split_whitespace();
    let mismatch = if let Place::Mail { address, .. } = &target {
        let places = words.flat_map(reader_mailto_word_places).filter(|place| {
            !matches!(place, Place::Mail { address: word, .. }
                if address.split(',').any(|recipient| recipient == word))
        });
        place_mismatch(places, Some(&target), registrable_domain)
    } else {
        let places = words.filter_map(|word| place_of_word(word, Links::Label));
        place_mismatch(places, Some(&target), registrable_domain)
    };
    let destination = match target {
        Place::Host(host) => host,
        Place::Mail { address, .. } => address,
        Place::UserInfo => return None,
    };
    Some((destination, mismatch))
}

/// Read both the mailboxes and any destinations visible in the query.
fn reader_mailto_word_places(word: &str) -> impl Iterator<Item = Place> {
    let mailbox_path = |path: &str| path.contains('@') && !path.contains("://");
    let (path, query) = if let Some(query) = word.strip_prefix(['?', '&']) {
        ("", query)
    } else {
        word.split_once('?')
            .filter(|(path, _)| mailbox_path(path))
            .unwrap_or((word, ""))
    };
    let split_recipients = mailbox_path(path);
    let recipients = path.split(move |ch| split_recipients && ch == ',');
    let fields = query
        .split('&')
        .map(|field| field.split_once('=').map_or(field, |(_, value)| value));
    recipients.chain(fields).filter_map(move |word| {
        if mailbox_path(word) {
            // Match the launcher's mailbox spelling, including encoded local parts.
            let mailbox = word
                .get(.."mailto:".len())
                .filter(|prefix| prefix.eq_ignore_ascii_case("mailto:"))
                .map_or(word, |prefix| &word[prefix.len()..]);
            if let Some(target) = fell_render::reader_link_target(&format!("mailto:{mailbox}")) {
                return place_of_href(&target);
            }
        }
        place_of_word(word, Links::Label)
    })
}

pub(crate) fn registrable_domain(host: &str) -> &str {
    if host.parse::<std::net::Ipv4Addr>().is_ok() || host.starts_with('[') {
        return host;
    }
    psl::domain_str(host).unwrap_or(host)
}

fn place_mismatch(
    mut places: impl Iterator<Item = Place>,
    target: Option<&Place>,
    domain: impl Fn(&str) -> &str,
) -> bool {
    places.any(|place| match (target, &place) {
        (None, _) | (_, Place::UserInfo) => true,
        (Some(Place::Mail { address, .. }), Place::Mail { address: word, .. }) => address != word,
        (Some(target), place) => target.domain().map(&domain) != place.domain().map(&domain),
    })
}

#[cfg(test)]
fn canonical_body(body: &str) -> String {
    if body.is_empty() || body == "\n" {
        return "\n".to_string();
    }
    if body.ends_with('\n') {
        body.to_string()
    } else {
        format!("{body}\n")
    }
}

fn byte_index(text: &str, chars: usize) -> usize {
    text.char_indices()
        .nth(chars)
        .map(|(index, _)| index)
        .unwrap_or(text.len())
}

fn cursor_byte(text: &str, row: usize, col: usize) -> usize {
    let mut byte = 0;
    for (index, line) in text.split_inclusive('\n').enumerate() {
        if index == row {
            let without = line.trim_end_matches('\n');
            return byte + byte_index(without, col);
        }
        byte += line.len();
    }
    text.len()
}

fn palette_action(query: &str) -> Option<&'static str> {
    let query = query.trim().to_ascii_lowercase();
    if query.is_empty() {
        return None;
    }
    // Vim's `:q`. `quote` still runs from `:qu`.
    if query == "q" || query == "quit" {
        return Some("close");
    }
    // Spelled out in full: it lets a draft that may have gone out be sent
    // again.
    if query == "unlock" {
        return Some("unlock");
    }
    match query.as_str() {
        "complete recipient" | "complete" => return Some("complete recipient"),
        "details" => return Some("details"),
        "choose from" => return Some("from"),
        "paste as plain text" => return Some("paste plain"),
        query if query.len() > "paste ".len() && "paste plain".starts_with(query) => {
            return Some("paste plain");
        }
        "dismiss" => return Some("dismiss"),
        "diagnostic log" | "open diagnostic log" => return Some("diagnostic log"),
        _ => {}
    }
    let mut found = None;
    for name in [
        "send", "preview", "raw", "quote", "theme", "keep", "reject", "undo", "close", "from",
        "paste",
    ] {
        if name.starts_with(&query) {
            if found.is_some() {
                return None;
            }
            found = Some(name);
        }
    }
    found.or_else(|| {
        (query == "d"
            || (query.len() > 1 && crate::keymap::fuzzy(&query, DISCARD_DRAFT_LABEL).is_some()))
        .then_some("discard")
    })
}

/// The key as the compose window matches it. GPUI names keys ("space",
/// "bracketright", "semicolon"); the window matches what they type: " ",
/// "]", ":". Keys that type nothing keep their names ("escape", "enter").
fn compose_key(stroke: &gpui::Keystroke) -> String {
    if stroke.key == "space" {
        return " ".into();
    }
    let named = matches!(
        stroke.key.as_str(),
        "escape" | "enter" | "backspace" | "tab" | "up" | "down" | "left" | "right" | "delete"
    );
    if !named
        && !stroke.modifiers.control
        && !stroke.modifiers.platform
        && let Some(text) = stroke.key_char.as_deref()
        && text.chars().count() == 1
        && !text.chars().any(char::is_control)
    {
        return text.to_string();
    }
    stroke.key.clone()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn split_at_char_boundary(text: &str, at: usize) -> (&str, &str) {
    let at = at.min(text.len());
    if text.is_char_boundary(at) {
        text.split_at(at)
    } else {
        (text, "")
    }
}

pub fn demo_body() -> &'static str {
    "# Q3 numbers\n\nThe quarter closed **ahead** of plan. See the [board note](https://example.com/q3).\n\nShip the `q3` figure, and keep it in *draft*.\n\n- Revenue up\n- Margin held\n\n> A quote from the last review\n\n![chart](chart.png)\n"
}

/// The demo draft's quoted part. Real drafts paint what the session stores.
fn demo_quote() -> &'static str {
    "<p>Earlier note on the quarter.</p><ul><li>Revenue</li></ul><blockquote><p>Keep the margin.</p></blockquote>"
}

pub fn open_demo(
    root: PathBuf,
    theme: ThemeKind,
) -> Result<(Arc<DraftHub>, String, PathBuf), String> {
    let fields = fell_core::compose::DraftFields {
        from: "jon@example.com".into(),
        to: vec!["Ada <ada@example.com>".into()],
        cc: vec![],
        bcc: vec!["audit@example.com".into()],
        subject: "Re: Q3 numbers".into(),
        in_reply_to: Some("<q3@example.com>".into()),
        attachments: vec![],
    };
    let folder = fell_core::compose::materialize_in(
        &root,
        "demo",
        &fields,
        demo_body(),
        &AccountId("local".into()),
    )?;
    std::fs::write(folder.join("chart.png"), crate::png::chart_png())
        .map_err(|err| err.to_string())?;
    let mut session = fell_core::compose::DraftSession::create(
        folder.clone(),
        "demo",
        AccountId("local".into()),
        fields,
        demo_body(),
    )?;
    // A send is recorded in the mailbox before it starts, so the demo draft
    // gets a mailbox of its own beside it.
    let db = root.join("mail.db");
    let store = fell_core::Store::open(&db).map_err(|err| err.to_string())?;
    store
        .upsert_account(&fell_core::Account {
            id: AccountId("local".into()),
            display_name: "Jon".into(),
            email: "jon@example.com".into(),
            backend_kind: fell_core::BackendKind::Bridge,
        })
        .map_err(|err| err.to_string())?;
    drop(store);
    session.bind_store(&db);
    session.flush()?;
    session.open_for_edit();
    session.set_known_recipients(["jon@example.com".into()].into_iter().collect());
    session.set_quote(Some(demo_quote().into()));
    let hub = Arc::new(DraftHub::new());
    hub.insert(session);
    let _ = theme;
    Ok((hub, "demo".into(), folder))
}

#[cfg(test)]
#[path = "../../../tests/agent/compose.rs"]
mod agent_e2e;

#[cfg(test)]
mod tests {
    use super::{Editor, cursor_line_covered, fit_px, plain_markdown};
    use fell_core::compose::markdown_to_doc;

    #[test]
    fn a_context_subject_gives_way_with_an_ellipsis() {
        let measure = |text: &str| text.chars().count() as f32;
        assert_eq!(fit_px(" · Plans", 20.0, &measure), " · Plans");
        assert_eq!(
            fit_px(" · Sent copies in the thread", 12.0, &measure),
            " · Sent cop…"
        );
        assert_eq!(fit_px("abc", 0.5, &measure), "");
    }

    #[test]
    fn an_uncertain_send_uses_the_feedback_panel_after_reopening() {
        use super::{SendFailure, SendFeedback, SendFeedbackState, SendLock};
        let state = SendFeedbackState::default();
        let lock = Some(SendLock::MaybeSent);
        let failure = SendFailure::MaybeSent("SMTP connection closed".into());
        assert_eq!(
            state.feedback(lock, Some(&failure)).unwrap().detail(),
            Some("SMTP connection closed"),
        );
        assert!(matches!(
            state.feedback(Some(SendLock::Sent), Some(&failure)),
            Some(SendFeedback::Confirmed),
        ));
        assert!(matches!(
            state.feedback(lock, None),
            Some(SendFeedback::Uncertain(None)),
        ));
        let mut snap = super::empty_snapshot("d");
        snap.send_block = Some(SendLock::MaybeSent.reason().into());
        for wide in [true, false] {
            assert!(super::status_right(&snap, "", false, wide, &Default::default()).is_empty());
        }
    }

    #[test]
    fn stale_readiness_cannot_replace_a_confirmed_attempts_smtp_rejection() {
        use super::{
            AccountConfigError, SendAttempts, SendFailure, SendFeedback, SendFeedbackState,
        };
        let missing =
            AccountConfigError::new("account file does not exist", "Run fell account setup.");
        let mut state = SendFeedbackState::default();
        let mut attempts = SendAttempts::default();
        let before_send = state.generation;
        assert!(state.update_readiness(before_send, Some(missing.clone())));

        // The file was restored and the user sent against the restored
        // settings, but the displayed readiness is still stale.
        state.invalidate_readiness();
        let attempt = attempts.start("draft");
        let during_send = state.generation;
        assert!(attempts.finish(
            "draft",
            attempt,
            Some(SendFailure::NotSent("554 submission refused".into()))
        ));
        state.invalidate_readiness();
        assert!(!state.update_readiness(before_send, None));
        assert!(!state.update_readiness(during_send, None));
        assert!(matches!(
            state.feedback(None, attempts.failure("draft")),
            Some(SendFeedback::NotSent("554 submission refused")),
        ));
        assert!(state.update_readiness(state.generation, None));
        assert_eq!(
            state
                .feedback(None, attempts.failure("draft"))
                .unwrap()
                .detail(),
            Some("554 submission refused")
        );
    }

    #[test]
    fn a_send_time_config_failure_survives_restored_readiness_until_the_next_send() {
        use super::{
            AccountConfigError, SendAttempts, SendFailure, SendFeedback, SendFeedbackState,
        };
        let missing =
            AccountConfigError::new("account file does not exist", "Run fell account setup.");
        let mut state = SendFeedbackState::default();
        let mut attempts = SendAttempts::default();
        state.invalidate_readiness();
        let attempt = attempts.start("draft");
        assert!(attempts.finish(
            "draft",
            attempt,
            Some(SendFailure::Unavailable(missing.clone()))
        ));
        state.invalidate_readiness();
        assert!(state.update_readiness(state.generation, Some(missing.clone())));
        assert!(state.update_readiness(state.generation, None));
        assert!(matches!(
            state.feedback(None, attempts.failure("draft")),
            Some(SendFeedback::Unavailable { error, attempted: true }) if error == &missing,
        ));
        let before_switch = state.generation;
        state.switch_draft();
        assert!(!state.update_readiness(before_switch, Some(missing.clone())));
        assert!(
            state
                .feedback(None, attempts.failure("other draft"))
                .is_none()
        );
        assert_eq!(
            state
                .feedback(None, attempts.failure("draft"))
                .unwrap()
                .detail(),
            Some(missing.detail.as_str())
        );

        attempts.start("draft");
        assert!(!attempts.finish("draft", attempt, Some(SendFailure::Unavailable(missing))));
        assert!(state.feedback(None, attempts.failure("draft")).is_none());
    }

    #[test]
    fn was_text_drops_emphasis_marks_but_not_marks_inside_words() {
        assert_eq!(
            plain_markdown("- Launch moves to *March*"),
            "Launch moves to March"
        );
        assert_eq!(
            plain_markdown("**Hiring** closes `Friday`"),
            "Hiring closes Friday"
        );
        assert_eq!(
            plain_markdown("rename snake_case_name"),
            "rename snake_case_name"
        );
        assert_eq!(plain_markdown("2*3*4 is _fine_"), "2*3*4 is fine");
    }

    #[test]
    fn compose_keys_match_what_they_type() {
        let stroke = |key: &str, char: Option<&str>| gpui::Keystroke {
            modifiers: gpui::Modifiers::default(),
            key: key.into(),
            key_char: char.map(str::to_string),
        };
        assert_eq!(super::compose_key(&stroke("space", Some(" "))), " ");
        assert_eq!(super::compose_key(&stroke("bracketright", Some("]"))), "]");
        assert_eq!(super::compose_key(&stroke("semicolon", Some(":"))), ":");
        assert_eq!(super::compose_key(&stroke("escape", None)), "escape");
        assert_eq!(super::compose_key(&stroke("enter", Some("\n"))), "enter");
        assert_eq!(super::compose_key(&stroke("h", Some("h"))), "h");
    }

    #[test]
    fn edits_are_ordered_header_first_then_by_body_line() {
        let mut snap = super::empty_snapshot("d");
        snap.body = "one\ntwo\nthree\n".into();
        snap.text = format!("---\nto: []\n---\n{}", snap.body);
        let at = |needle: &str| snap.text.find(needle).unwrap();
        let hunk = |id: u64, kind, needle: &str| fell_core::compose::HunkView {
            id,
            kind,
            start: at(needle),
            end: at(needle) + needle.len(),
            label: String::new(),
            previous: String::new(),
        };
        snap.hunks = vec![
            hunk(7, super::HunkKind::Body, "three"),
            hunk(3, super::HunkKind::Body, "one"),
            hunk(9, super::HunkKind::Recipients, "to: []"),
        ];
        assert_eq!(
            super::ordered_hunks(&snap),
            vec![(9, None), (3, Some(1)), (7, Some(3))]
        );
        assert_eq!(
            super::edit_preview_words(&snap, &snap.hunks[0], 4).as_deref(),
            Some("three")
        );
    }

    #[test]
    fn agent_names_lose_format_characters() {
        assert_eq!(super::agent_label("agent:claude-code"), "claude-code");
        assert_eq!(
            super::agent_label("agent:bot\u{202E}dneS\u{200B}"),
            "botdneS"
        );
    }

    #[test]
    fn a_reply_sender_and_subject_cannot_reorder_the_row() {
        assert_eq!(
            super::display_safe("Jon\u{202E}gnisab\u{202C}\nRe: plan"),
            "JongnisabRe: plan"
        );
    }

    #[test]
    fn compose_text_meets_aa_on_every_stock_theme() {
        use crate::theme::{MARK_CONTRAST, TEXT_CONTRAST, contrast, every_test_theme};
        let themes = every_test_theme();
        assert!(themes.len() > 10);
        for theme in themes {
            let colors = super::palette_from_theme(&theme);
            let name = &theme.name;
            assert!(
                contrast(colors.input_border, colors.panel) >= MARK_CONTRAST,
                "{name} compose input outline"
            );
            // A link's URL and where it goes take the body colour on an
            // agent edit's tint, focused or not.
            let tints = [colors.hunk, colors.hunk_focus];
            for bg in [colors.bg, colors.panel, colors.code]
                .into_iter()
                .chain(tints)
            {
                assert!(
                    contrast(colors.fg, bg) >= TEXT_CONTRAST,
                    "{name} fg on {bg:06x}"
                );
            }
            for bg in [colors.bg, colors.panel].into_iter().chain(tints) {
                assert!(
                    contrast(colors.dim, bg) >= TEXT_CONTRAST,
                    "{name} dim on {bg:06x}"
                );
            }
            // The link text on a tint.
            for bg in [colors.bg, colors.panel].into_iter().chain(tints) {
                assert!(
                    contrast(colors.accent, bg) >= TEXT_CONTRAST,
                    "{name} accent on {bg:06x}"
                );
            }
            // Where a link goes, off the tints: AA, and quieter than the
            // prose, so it reads as an aside.
            for bg in [colors.bg, colors.panel, colors.code] {
                assert!(
                    contrast(colors.muted, bg) >= TEXT_CONTRAST,
                    "{name} muted on {bg:06x}"
                );
            }
            assert!(
                contrast(colors.muted, colors.bg) < contrast(colors.fg, colors.bg),
                "{name} muted"
            );
            assert!(
                contrast(colors.error, colors.bg) >= TEXT_CONTRAST,
                "{name} error"
            );
            assert!(
                contrast(colors.marker, colors.bg) >= MARK_CONTRAST,
                "{name} marker"
            );
            // Markers stay quieter than the prose they mark.
            assert!(
                contrast(colors.marker, colors.bg) < contrast(colors.fg, colors.bg),
                "{name}"
            );
        }
    }

    fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend((data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let mut crc_bytes = kind.to_vec();
        crc_bytes.extend_from_slice(data);
        let mut crc = 0xffff_ffffu32;
        for byte in &crc_bytes {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                let mask = 0u32.wrapping_sub(crc & 1);
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
        out.extend((!crc).to_be_bytes());
    }

    #[test]
    fn an_attached_png_decodes_to_its_own_pixels() {
        let preview = super::preview_bytes(&crate::png::chart_png()).expect("chart");
        assert!((preview.width - 240.).abs() < 0.1);
        assert!((preview.height - 105.).abs() < 0.1);
        let image = image::load_from_memory(&crate::png::chart_png())
            .unwrap()
            .to_rgba8();
        let tall = image.get_pixel(90, 20).0;
        let short = image.get_pixel(20, 20).0;
        assert_ne!(tall, short);
    }

    #[test]
    fn the_tallest_demo_bar_is_inset_from_the_top_edge() {
        let image = image::load_from_memory(&crate::png::chart_png())
            .unwrap()
            .to_rgba8();
        let background = image.get_pixel(0, 0).0;
        for y in 0..12 {
            assert_eq!(image.get_pixel(160, y).0, background, "row {y}");
        }
        assert_ne!(image.get_pixel(160, 12).0, background);
        let bottom = image.height() - 1;
        assert_eq!(image.get_pixel(160, bottom).0, background);
    }

    #[test]
    fn a_wide_photo_is_downscaled_instead_of_discarded() {
        let image = image::RgbaImage::from_pixel(3000, 100, image::Rgba([9, 8, 7, 255]));
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(image)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        let preview = super::preview_bytes(&bytes).expect("wide");
        assert!((preview.width - 420.).abs() < 0.1);
        assert!((preview.height - 14.).abs() < 0.1);
    }

    #[test]
    fn an_image_past_the_decoder_edge_is_refused() {
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let mut ihdr = Vec::new();
        ihdr.extend(20_000u32.to_be_bytes());
        ihdr.extend(20_000u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        png_chunk(&mut png, b"IHDR", &ihdr);
        png_chunk(&mut png, b"IEND", &[]);
        assert!(super::preview_bytes(&png).is_none());
    }

    #[test]
    fn preview_cache_rejects_without_rereading_and_drops() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        assert!(super::preview_file(&root, ".", None).is_none());

        let huge = root.join("huge.bin");
        let file = std::fs::File::create(&huge).unwrap();
        file.set_len(super::MAX_FILE_BYTES + 1).unwrap();
        drop(file);
        assert!(super::preview_file(&root, "huge.bin", None).is_none());
        assert!(super::preview_file(&root, "huge.bin", None).is_none());

        let bad = root.join("bad.png");
        let chart = crate::png::chart_png();
        std::fs::write(&bad, vec![0u8; chart.len()]).unwrap();
        let metadata = std::fs::metadata(&bad).unwrap();
        let old_stamp = super::FileStamp::of(&metadata);
        assert!(super::preview_file(&root, "bad.png", Some(old_stamp)).is_none());
        let replacement = root.join("replacement.png");
        std::fs::write(&replacement, &chart).unwrap();
        std::fs::File::open(&replacement)
            .unwrap()
            .set_modified(metadata.modified().unwrap())
            .unwrap();
        std::fs::rename(replacement, &bad).unwrap();
        assert!(
            super::preview_file(&root, "bad.png", Some(old_stamp)).is_none(),
            "a frame cannot show bytes from a replacement file"
        );
        let new_stamp = super::FileStamp::of(&std::fs::metadata(&bad).unwrap());
        assert_eq!(
            (new_stamp.len, new_stamp.mtime),
            (old_stamp.len, old_stamp.mtime)
        );
        assert!(super::preview_file(&root, "bad.png", Some(new_stamp)).is_some());

        std::fs::remove_file(&bad).unwrap();
        let other = root.join("other.png");
        std::fs::write(&other, &chart).unwrap();
        assert!(super::preview_file(&root, "other.png", None).is_some());
        let cache = super::preview_cache().lock().unwrap();
        assert!(!cache.entries.contains_key(&bad));
        drop(cache);

        for index in 0..super::MAX_CACHE_ENTRIES + 3 {
            let name = format!("n{index}.png");
            let path = root.join(&name);
            std::fs::write(&path, &chart).unwrap();
            assert!(super::preview_file(&root, &name, None).is_some());
        }
        let cache = super::preview_cache().lock().unwrap();
        let kept = cache
            .entries
            .keys()
            .filter(|path| path.starts_with(&root))
            .count();
        assert!(kept <= super::MAX_CACHE_ENTRIES);
        drop(cache);

        super::release_previews(&root);
        let cache = super::preview_cache().lock().unwrap();
        assert!(cache.entries.keys().all(|path| !path.starts_with(&root)));
        drop(cache);
    }

    #[test]
    fn a_ready_preview_cannot_be_reused_after_the_file_is_replaced() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path();
        let path = folder.join("chart.png");
        let chart = crate::png::chart_png();
        std::fs::write(&path, &chart).unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        let old_stamp = super::FileStamp::of(&metadata);
        let original = super::preview_file(folder, "chart.png", Some(old_stamp)).unwrap();

        let replacement = folder.join("replacement.png");
        std::fs::write(&replacement, &chart).unwrap();
        std::fs::File::open(&replacement)
            .unwrap()
            .set_modified(metadata.modified().unwrap())
            .unwrap();
        std::fs::rename(replacement, &path).unwrap();
        let new_stamp = super::FileStamp::of(&std::fs::metadata(&path).unwrap());
        assert_ne!(new_stamp.ino, old_stamp.ino);
        assert_eq!(
            (new_stamp.len, new_stamp.mtime),
            (old_stamp.len, old_stamp.mtime)
        );
        assert!(super::preview_file(folder, "chart.png", Some(old_stamp)).is_none());
        let current = super::preview_file(folder, "chart.png", Some(new_stamp)).unwrap();
        assert!(!std::sync::Arc::ptr_eq(&current.image, &original.image));
        super::release_previews(folder);
    }

    #[test]
    fn a_substring_of_send_is_not_a_send_command() {
        assert_eq!(super::palette_action("d"), Some("discard"));
        assert_eq!(super::palette_action("draft"), Some("discard"));
        assert_eq!(super::palette_action("dscrd"), Some("discard"));
        assert_eq!(super::palette_action("a"), None);
        assert_eq!(super::palette_action("e"), None);
        assert_eq!(super::palette_action("n"), None);
        assert_eq!(super::palette_action("end"), None);
        assert_eq!(super::palette_action(""), None);
        assert_eq!(super::palette_action("s"), Some("send"));
        assert_eq!(super::palette_action("send"), Some("send"));
        assert_eq!(super::palette_action("se"), Some("send"));
        assert_eq!(super::palette_action("r"), None);
        assert_eq!(super::palette_action("re"), Some("reject"));
        assert_eq!(super::palette_action("raw"), Some("raw"));
        assert_eq!(super::palette_action("q"), Some("close"));
        assert_eq!(super::palette_action("quit"), Some("close"));
        assert_eq!(super::palette_action("qu"), Some("quote"));
        assert_eq!(super::palette_action("cl"), Some("close"));
        assert_eq!(super::palette_action("details"), Some("details"));
        assert_eq!(super::palette_action("dismiss"), Some("dismiss"));
        assert_eq!(super::palette_action("discard"), Some("discard"));
        assert_eq!(super::palette_action("Discard draft"), Some("discard"));
        assert_eq!(super::palette_action("unl"), None);
        assert_eq!(super::palette_action("unlock"), Some("unlock"));
    }

    #[test]
    fn empty_and_trailing_blank_lines_match_the_session() {
        assert_eq!(super::canonical_body(""), super::canonical_body("\n"));
        let empty = super::Editor::from_body("");
        assert_eq!(
            super::canonical_body(&empty.text()),
            super::canonical_body("")
        );
        let blank = super::Editor::from_body("hello\n\n");
        assert_eq!(blank.text(), "hello\n\n");
        assert_eq!(
            super::canonical_body(&blank.text()),
            super::canonical_body("hello\n\n")
        );
    }

    #[test]
    fn a_blank_cursor_line_is_not_inside_a_block() {
        let text = "# Q3\n\nNext\n";
        let doc = markdown_to_doc(text);
        assert!(cursor_line_covered(text, 0, &doc));
        assert!(!cursor_line_covered(text, 1, &doc));
        assert!(cursor_line_covered(text, 2, &doc));
        let blank = markdown_to_doc("\n");
        assert!(!cursor_line_covered("\n", 0, &blank));
    }

    fn plain_session(
        tag: &str,
        body: &str,
    ) -> (tempfile::TempDir, fell_core::compose::DraftSession) {
        let temp = tempfile::tempdir().unwrap();
        let fields = fell_core::compose::DraftFields {
            from: "jon@example.com".into(),
            to: vec!["ada@example.com".into()],
            subject: "Hello".into(),
            ..fell_core::compose::DraftFields::default()
        };
        let account = fell_core::AccountId("local".into());
        let folder =
            fell_core::compose::materialize_in(temp.path(), tag, &fields, body, &account).unwrap();
        let session = fell_core::compose::DraftSession::testing_create_local(
            folder, tag, account, fields, body,
        )
        .unwrap();
        (temp, session)
    }

    #[test]
    fn one_undo_takes_back_a_whole_insert_burst() {
        let before = "Ship it.\n";
        let (_temp, mut session) = plain_session("undo", before);
        let mut editor = super::Editor::from_body(before);
        editor.row = 0;
        editor.col = editor.lines[0].chars().count();
        editor.mode = super::Mode::Insert;
        for ch in "hello".chars() {
            editor.lines[0].push(ch);
            editor.col += 1;
            super::record_body(&mut session, editor.text(), editor.mode);
        }
        assert_eq!(session.body(), "Ship it.hello\n");
        // Escape ends the insert.
        editor.mode = super::Mode::Normal;
        session.end_user_change();
        assert!(session.undo());
        assert_eq!(session.body(), before);
        assert!(!session.undo(), "the burst was a single step");
    }

    #[test]
    fn a_normal_mode_edit_is_its_own_undo_step() {
        let (_temp, mut session) = plain_session("undo-normal", "abc\n");
        super::record_body(&mut session, "bc\n".into(), super::Mode::Normal);
        super::record_body(&mut session, "c\n".into(), super::Mode::Normal);
        assert!(session.undo());
        assert_eq!(session.body(), "bc\n");
    }

    #[test]
    fn a_block_range_end_belongs_to_the_next_line() {
        use super::block_holds_cursor;
        // "# Q3\n" spans 0..5; byte 5 starts the next line.
        assert!(block_holds_cursor((0, 5), 0, 12));
        assert!(block_holds_cursor((0, 5), 4, 12));
        assert!(!block_holds_cursor((0, 5), 5, 12));
        assert!(!block_holds_cursor((6, 11), 5, 12));
        // At the end of the buffer there is no next line to take the byte.
        assert!(block_holds_cursor((0, 5), 5, 5));
    }

    #[test]
    fn the_block_above_a_blank_cursor_line_keeps_its_style() {
        use super::BodyItem::{Block, CaretRow};
        let text = "# Q3\n\nNext\n";
        let doc = markdown_to_doc(text);
        assert_eq!(
            super::body_layout(text, Some((1, 0)), &doc, false),
            vec![
                Block {
                    index: 0,
                    raw: false
                },
                CaretRow,
                Block {
                    index: 1,
                    raw: false
                },
            ]
        );
        assert_eq!(
            super::body_layout(text, Some((0, 4)), &doc, false),
            vec![
                Block {
                    index: 0,
                    raw: true
                },
                Block {
                    index: 1,
                    raw: false
                },
            ]
        );
    }

    #[test]
    fn the_first_byte_of_the_next_block_does_not_unstyle_the_one_above() {
        use super::BodyItem::Block;
        let text = "# Heading\nParagraph\n";
        let doc = markdown_to_doc(text);
        assert_eq!(doc.blocks.len(), 2);
        assert_eq!(
            super::body_layout(text, Some((1, 0)), &doc, false),
            vec![
                Block {
                    index: 0,
                    raw: false
                },
                Block {
                    index: 1,
                    raw: true
                },
            ]
        );
    }

    #[test]
    fn trailing_and_empty_blank_lines_get_one_caret_row() {
        use super::BodyItem::{Block, CaretRow};
        let text = "hello\n\n";
        let doc = markdown_to_doc(text);
        assert_eq!(
            super::body_layout(text, Some((1, 0)), &doc, false),
            vec![
                Block {
                    index: 0,
                    raw: false
                },
                CaretRow
            ]
        );
        let empty = markdown_to_doc("\n");
        assert_eq!(
            super::body_layout("\n", Some((0, 0)), &empty, false),
            vec![CaretRow]
        );
    }

    #[test]
    fn each_blank_line_above_the_signature_keeps_its_height() {
        struct SignedBody {
            blank_lines: usize,
            row: usize,
            caret_hidden: bool,
        }

        impl gpui::Render for SignedBody {
            fn render(
                &mut self,
                window: &mut gpui::Window,
                _: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                use super::*;
                let mut editor =
                    Editor::from_body(&format!("{}-- \nStudio\n", "\n".repeat(self.blank_lines)));
                editor.row = self.row;
                editor.caret_hidden = self.caret_hidden;
                let paint = SourcePaint {
                    colors: palette(ThemeKind::Dark),
                    font: window.text_style().font(),
                    text_px: 15.,
                    view: gpui::WeakEntity::new_invalid(),
                    row: self.row,
                    window,
                    list_prefix: ("", 0.),
                    signature_swap: None,
                    line_styles: None,
                    interactive: false,
                    follow_caret: None,
                    selection: None,
                };
                // GPUI 0.3 stretches the root element to the window, so
                // measure the body inside it.
                div().child(
                    styled_body(
                        &editor,
                        Path::new(""),
                        &[],
                        None,
                        Links::Label,
                        &paint,
                        &|_| Vec::new(),
                    )
                    .debug_selector(|| "signed-body".to_owned()),
                )
            }
        }

        let mut app = gpui::TestAppContext::single();
        let (view, cx) = app.add_window_view(|_, _| SignedBody {
            blank_lines: 0,
            row: 0,
            caret_hidden: true,
        });
        let footer = cx.debug_bounds("signed-body").unwrap().size.height;
        for blank_lines in [1, 3] {
            for row in 0..=blank_lines {
                for caret_hidden in [false, true] {
                    view.update(cx, |view, cx| {
                        *view = SignedBody {
                            blank_lines,
                            row,
                            caret_hidden,
                        };
                        cx.notify();
                    });
                    cx.run_until_parked();
                    assert_eq!(
                        cx.debug_bounds("signed-body").unwrap().size.height - footer,
                        gpui::px(24. * blank_lines as f32),
                        "caret row {row}, hidden {caret_hidden}",
                    );
                }
            }
        }
    }

    #[test]
    fn an_image_under_a_quote_has_no_block_gap() {
        let doc = markdown_to_doc("> A quote\n\n![chart](chart.png)\n\nAfter\n");
        let [quote, image, after] = doc.blocks.as_slice() else {
            panic!("three blocks");
        };
        assert!(super::joins_previous(Some(&quote.body), Some(&image.body)));
        assert!(!super::joins_previous(Some(&image.body), Some(&after.body)));
        assert!(!super::joins_previous(Some(&quote.body), Some(&after.body)));
        assert!(!super::joins_previous(Some(&quote.body), None));
        assert!(!super::joins_previous(None, Some(&image.body)));
    }

    #[test]
    fn a_link_shows_where_it_goes() {
        assert_eq!(
            super::link_target("board note", "https://example.com/q3").as_deref(),
            Some("(https://example.com/q3)")
        );
        assert_eq!(
            super::link_target("https://example.com", "https://example.com"),
            None
        );
        assert_eq!(super::link_target("empty", "  "), None);
    }

    #[test]
    fn tab_from_subject_keeps_typing_in_the_body() {
        // #157: the body was left in normal mode, so "# Heading" typed
        // after Tab ran as commands and left "ding".
        let mut editor = super::Editor::from_body("");
        assert!(editor.mode == super::Mode::Normal);
        let next = super::leave_header(super::Field::Subject, &mut editor);
        assert!(next == super::Field::Body);
        assert!(editor.mode == super::Mode::Insert, "typing goes on as text");
        assert_eq!((editor.row, editor.col), (0, 0));
    }

    #[test]
    fn tab_between_header_fields_leaves_the_body_alone() {
        let mut editor = super::Editor::from_body("Hi Ada,\n");
        for (from, to) in [
            (super::Field::To, super::Field::Cc),
            (super::Field::Cc, super::Field::Bcc),
            (super::Field::Bcc, super::Field::Subject),
        ] {
            assert!(super::leave_header(from, &mut editor) == to);
            assert!(editor.mode == super::Mode::Normal);
        }
    }

    #[test]
    fn header_focus_cross_fades_from_the_last_drawn_state() {
        use super::{Field, FieldFocus, Motion, motion};
        let now = super::Instant::now();
        let mut focus = FieldFocus::default();
        let full = Motion::new(true);
        let reduced = Motion::new(false);
        let step = motion::FADE / 4;

        assert_eq!(
            focus.frame(Field::To, false, full, now),
            ([1., 0., 0., 0., 0.], false)
        );
        assert_eq!(
            focus.frame(Field::Cc, false, full, now),
            ([1., 0., 0., 0., 0.], true)
        );
        let (mid, running) = focus.frame(Field::Cc, false, full, now + step);
        assert!(running && (0. ..1.).contains(&mid[0]) && (0. ..1.).contains(&mid[1]));
        assert_eq!(
            focus.frame(Field::Subject, false, full, now + step),
            (mid, true)
        );
        let (next, running) = focus.frame(Field::Subject, false, full, now + step * 2);
        assert!(running && next[0] < mid[0] && next[1] < mid[1] && next[3] > 0.);
        assert_eq!(
            focus.frame(Field::Subject, false, reduced, now + step * 3),
            ([0., 0., 0., 1., 0.], false)
        );
        assert_eq!(
            focus.frame(Field::Body, true, reduced, now + step * 4),
            ([0., 0., 0., 0., 1.], false)
        );
    }

    #[test]
    fn a_draft_started_on_its_header_resumes_after_its_text() {
        let mut editor = super::Editor::from_body("Hi Ada,\n\nThanks for the notes\n\n");
        editor.cursor_to_end_of_text(0);
        assert_eq!((editor.row, editor.col), (2, "Thanks for the notes".len()));
        let mut empty = super::Editor::from_body("\n\n");
        empty.row = 1;
        empty.cursor_to_end_of_text(0);
        assert_eq!((empty.row, empty.col), (0, 0));
    }

    #[test]
    fn verbatim_draft_resumes_before_its_closing_fence() {
        let plain = "use_snake_case\n- item";
        for signature in ["", "-- \nSigned\n"] {
            let mut body = fell_core::compose::verbatim_markdown(plain);
            fell_core::compose::append_signature(&mut body, signature);
            let mut editor = super::Editor::from_body(&body);
            assert_eq!(editor.lines[editor.row], "use_snake_case");
            editor.cursor_to_end_of_text(signature.lines().count());
            assert_eq!(editor.lines[editor.row], "- item");
            assert_eq!(editor.col, "- item".len());
        }
    }

    /// The text a source line shows with these fold settings, a link's
    /// note after it with a space, as `raw_line` paints it.
    fn shown(line: &str, show_markers: bool, urls: super::Urls) -> String {
        let colors = super::palette(super::ThemeKind::Dark);
        let pieces = super::source_pieces(
            line,
            None,
            show_markers,
            urls,
            super::Mode::Normal,
            false,
            colors,
        );
        pieces.0.iter().map(piece_text).collect()
    }

    /// The words of one piece of a row; a drawn marker shows as nothing.
    fn piece_text(piece: &super::Piece) -> String {
        match piece {
            super::Piece::Span { text, .. }
            | super::Piece::Words(text)
            | super::Piece::Link(text) => text.clone(),
            super::Piece::Caret(_) | super::Piece::Drawn(_) => String::new(),
            super::Piece::Spaced(piece, spaces, _) => format!("{}{spaces}", piece_text(piece)),
        }
    }

    /// The colour each run of text is painted in.
    fn piece_colors(pieces: &super::Pieces) -> Vec<(String, u32)> {
        fn walk(piece: &super::Piece, out: &mut Vec<(String, u32)>) {
            match piece {
                super::Piece::Span { text, color, .. } => out.push((text.clone(), *color)),
                super::Piece::Spaced(piece, ..) => walk(piece, out),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for piece in &pieces.0 {
            walk(piece, &mut out);
        }
        out
    }

    #[test]
    fn strong_markdown_uses_the_same_family_as_surrounding_text() {
        use gpui::Styled;

        let colors = super::palette(super::ThemeKind::Dark);
        let mut pieces = super::inline_pieces(
            &[fell_core::compose::Inline::Strong(vec![
                fell_core::compose::Inline::Text("ahead".into()),
            ])],
            super::Links::Label,
            colors,
        );
        let [super::Piece::Drawn(strong)] = pieces.0.as_mut_slice() else {
            panic!("expected styled emphasis");
        };
        let style = &strong.style().text;
        assert_eq!(style.font_weight, Some(colors.strong()));
        assert_eq!(style.font_family, None);
    }

    #[test]
    fn both_brackets_of_a_link_take_the_marker_colour() {
        use super::{Mode, Urls};
        // Round 4: on the cursor line "[" was the marker colour and "]"
        // the URL's.
        let line = "The [March plan](https://files.example/plan) is attached.";
        for kind in [super::ThemeKind::Dark, super::ThemeKind::Light] {
            let colors = super::palette(kind);
            for tinted in [false, true] {
                let pieces = super::source_pieces(
                    line,
                    Some(0),
                    true,
                    Urls::Source,
                    Mode::Insert,
                    tinted,
                    colors,
                );
                let runs = piece_colors(&pieces);
                let color_of = |text: &str| {
                    runs.iter()
                        .find(|(run, _)| run == text)
                        .map(|(_, color)| *color)
                        .unwrap_or_else(|| panic!("no {text:?} in {runs:?}"))
                };
                assert_eq!(color_of("["), colors.marker);
                assert_eq!(color_of("]"), colors.marker);
                // The URL keeps its own, quieter colour.
                let url = if tinted { colors.fg } else { colors.muted };
                assert_eq!(color_of("(https://files.example/plan)"), url);
            }
        }
    }

    #[test]
    fn focused_link_offsets_skip_idn_notes_and_keep_utf8_source_order() {
        use super::{
            Mode, Source, ThemeKind, Urls, clickable_source_text, has_source_link, source_col,
            source_cursor_byte, wrap_focused_link,
        };

        let line = "[café](https://bücher.test/) and [2001:db8::7](https://[2001:db8::8]/révision)";
        let styles = super::line_styles(line);
        let colors = super::palette(ThemeKind::Dark);
        let font = gpui::font("Liberation Sans");
        let at = line.find("évision").unwrap();
        let col = line[..at].chars().count();
        assert!(has_source_link(line, &styles));
        let image = "![preview](attachment.png)";
        assert!(!has_source_link(image, &super::line_styles(image)));

        let inserted = clickable_source_text(
            Source {
                line,
                cursor: source_cursor_byte(line, Some(col), Mode::Insert),
                mode: Mode::Insert,
            },
            &styles,
            Urls::Source,
            false,
            &font,
            colors,
        );
        assert_eq!(inserted.notes.len(), 1);
        let note = &inserted.notes[0];
        assert_eq!(&inserted.text[note.clone()], " (xn--bcher-kva.test)");
        for (display_byte, _) in inserted.text.char_indices() {
            let source_byte =
                display_byte - (display_byte.clamp(note.start, note.end) - note.start);
            assert_eq!(
                source_col(line, &inserted.notes, &inserted.folds, display_byte),
                line[..source_byte].chars().count()
            );
        }
        let display_at = inserted.caret.unwrap();
        assert_eq!(display_at, at + note.len());
        assert_eq!(
            source_col(line, &inserted.notes, &inserted.folds, display_at),
            col
        );
        assert_eq!(
            source_col(line, &inserted.notes, &inserted.folds, inserted.text.len()),
            line.chars().count()
        );
        let end = Some(line.chars().count());
        assert_eq!(
            super::source_cursor_byte(line, end, Mode::Normal),
            Some(line.len() - 1)
        );
        assert_eq!(
            super::source_cursor_byte(line, end, Mode::Insert),
            Some(line.len())
        );

        let (wrapped, runs, newlines) = wrap_focused_link(
            &inserted.text,
            inserted.runs.clone(),
            &[note.start + 5, display_at],
        );
        assert_eq!(wrapped.replace('\n', ""), inserted.text);
        assert_eq!(runs.iter().map(|run| run.len).sum::<usize>(), wrapped.len());
        let wrapped_at = newlines[1] + 1;
        assert!(wrapped[wrapped_at..].starts_with('é'));
        assert_eq!(
            source_col(
                line,
                &inserted.notes,
                &inserted.folds,
                wrapped_at - newlines.len()
            ),
            col
        );

        let normal = clickable_source_text(
            Source {
                line,
                cursor: source_cursor_byte(line, Some(col), Mode::Normal),
                mode: Mode::Normal,
            },
            &styles,
            Urls::Source,
            false,
            &font,
            colors,
        );
        assert_eq!(normal.text, inserted.text);
        assert_eq!(normal.caret, Some(display_at));
        assert_eq!(normal.runs, inserted.runs);
        assert!(normal.text[display_at..].starts_with('é'));
    }

    #[test]
    fn a_row_breaks_only_after_a_space() {
        fn cut(text: &str) -> Vec<&str> {
            super::words(text).collect()
        }
        assert_eq!(cut("is attached, with"), ["is ", "attached, ", "with"]);
        assert_eq!(cut("  indented  twice "), ["  indented  ", "twice "]);
        assert_eq!(
            cut("(https://files.example/plan)"),
            ["(https://files.example/plan)"]
        );
        assert!(cut("").is_empty());
        // Nothing is dropped.
        let text = " a  b c ";
        assert_eq!(cut(text).concat(), text);
    }

    #[test]
    fn a_piece_the_row_wraps_starts_at_the_margin() {
        use super::{Links, Mode, Urls};
        // Round 4: at 460 px, " is attached." wrapped to a new line one
        // space in. The spaces between pieces stay on the line before.
        let colors = super::palette(super::ThemeKind::Dark);
        let lines = [
            "The [March plan](https://files.example/plan) is attached.",
            "Call **Ada** about `deploy` and *then* the [notes](https://notes.example/).",
            "- [files.example](https://elsewhere.example/) is   where it lives",
        ];
        let check = |pieces: &super::Pieces, what: &str| {
            for piece in pieces.0.iter().skip(1) {
                // A drawn piece (a link, a bullet) is not a space.
                let text = match piece {
                    super::Piece::Spaced(inner, spaces, _)
                        if matches!(**inner, super::Piece::Drawn(_)) =>
                    {
                        format!("x{spaces}")
                    }
                    piece => piece_text(piece),
                };
                assert!(
                    !text.starts_with(' '),
                    "{what}: piece {text:?} starts with a space"
                );
            }
        };
        for line in lines {
            for (cursor, markers, urls) in [
                (None, false, Urls::Fold(Links::Label)),
                (None, false, Urls::Bare),
                (Some(2), true, Urls::Source),
            ] {
                for mode in [Mode::Normal, Mode::Insert] {
                    let pieces =
                        super::source_pieces(line, cursor, markers, urls, mode, false, colors);
                    check(&pieces, line);
                    // Nothing is lost: the line reads as before.
                    if cursor.is_none() {
                        assert_eq!(
                            pieces.0.iter().map(piece_text).collect::<String>(),
                            shown(line, markers, urls)
                        );
                    }
                }
            }
            let doc = fell_core::compose::markdown_to_doc(line);
            for block in &doc.blocks {
                if let super::BlockBody::Paragraph { inlines, .. } = &block.body {
                    check(&super::inline_pieces(inlines, Links::Target, colors), line);
                }
            }
        }
        // A line's own indent stays.
        let pieces = super::source_pieces(
            "  indented",
            None,
            false,
            Urls::Bare,
            Mode::Normal,
            false,
            colors,
        );
        assert_eq!(piece_text(&pieces.0[0]), "  indented");
    }

    #[test]
    fn the_block_caret_keeps_source_words_and_shaping_runs_intact() {
        use super::{Mode, Piece, Source, Urls};
        let colors = super::palette(super::ThemeKind::Dark);
        let line = "> Wi ffi café";
        let still =
            super::source_pieces(line, None, true, Urls::Source, Mode::Normal, true, colors);
        let pieces = |pieces: &super::Pieces| pieces.0.iter().map(piece_text).collect::<Vec<_>>();
        for col in [1, 2, 3, 6, 12] {
            let moving = super::source_pieces(
                line,
                Some(col),
                true,
                Urls::Source,
                Mode::Normal,
                true,
                colors,
            );
            assert_eq!(pieces(&moving), pieces(&still));
            assert!(
                moving.0.iter().any(|piece| match piece {
                    Piece::Span { caret, .. } | Piece::Spaced(_, _, caret) => caret.is_some(),
                    _ => false,
                }),
                "missing caret at column {col}",
            );
        }

        let item = "Wi ffi café";
        let styles = super::line_styles(item);
        let text = |cursor| {
            super::clickable_source_text(
                Source {
                    line: item,
                    cursor,
                    mode: Mode::Normal,
                },
                &styles,
                Urls::Source,
                true,
                &gpui::font("sans-serif"),
                colors,
            )
        };
        let still = text(None);
        for (at, _) in item.char_indices() {
            let moving = text(Some(at));
            assert_eq!(moving.text, still.text);
            assert_eq!(moving.runs, still.runs);
            assert_eq!(moving.caret, Some(at));
        }
    }

    #[test]
    fn a_link_url_folds_away_off_the_cursor_line() {
        use super::{Links, Urls};
        // #158: the URL (and its "]") stayed on every line.
        let line = "See [the plan](https://example.com/plan) for dates.";
        assert_eq!(
            shown(line, false, Urls::Fold(Links::Label)),
            "See the plan for dates."
        );
        // The cursor line shows the source, dimmed markers and all.
        assert_eq!(shown(line, true, Urls::Source), line);
        // A line an agent changed keeps its destination in view.
        assert_eq!(
            shown(line, false, Urls::Source),
            "See the plan](https://example.com/plan) for dates."
        );
    }

    #[test]
    fn agent_words_show_where_each_link_goes() {
        use super::{Links, Urls, shown_target};
        // An agent's create_draft body has no hunks: every link in it
        // says where it goes, styled and on a raw line alike.
        let label = "pay the invoice";
        let href = "https://evil.example/login";
        assert_eq!(shown_target(label, href, Links::Label), None);
        assert_eq!(
            shown_target(label, href, Links::Host).as_deref(),
            Some("(evil.example)")
        );
        let line = "Please [pay the invoice](https://evil.example/login) today.";
        assert_eq!(
            shown(line, false, Urls::Fold(Links::Host)),
            "Please pay the invoice (evil.example) today."
        );
        // A label that already names the host says it once.
        assert_eq!(
            shown_target("evil.example", "https://www.evil.example/", Links::Host),
            None
        );
        assert_eq!(
            shown_target("write to ada", "mailto:ada@example.com", Links::Host).as_deref(),
            Some("(ada@example.com)")
        );
    }

    #[test]
    fn reader_flags_a_different_registrable_domain_or_mailbox() {
        use super::reader_link_destination;

        for (label, href, mismatch) in [
            ("Click here", "https://example.test/", false),
            (
                "https://example.test/build",
                "https://example.test/build?utm_source=mail",
                false,
            ),
            ("https://example.test", "https://example.test/", false),
            ("http://example.test", "https://example.test", false),
            ("github.test", "https://email.github.test", false),
            ("updates.example.test", "https://mirror.example.test", false),
            ("https://paypal.test", "https://paypal.test.evil.test", true),
            (
                "https://paypal.com@evil.test",
                "https://evil.test/login",
                true,
            ),
            (
                "https://:paypal.com@evil.test",
                "https://evil.test/login",
                true,
            ),
            ("https://@evil.test", "https://evil.test/login", true),
            ("https://evil.test/@paypal.com", "https://evil.test/", false),
            ("paypal.test", "https://paypal.test.evil.test", true),
            ("paypal.co.uk", "https://evil.co.uk", true),
            ("www.github.io", "https://other.github.io", true),
            ("192.0.2.1", "https://192.0.2.2", true),
            (
                "mailto:help@example.test",
                "mailto:help@example.test?subject=Build",
                false,
            ),
            ("help@example.test", "mailto:sales@example.test", true),
        ] {
            assert_eq!(
                reader_link_destination(label, href).unwrap().1,
                mismatch,
                "{label} → {href}"
            );
        }
        assert_eq!(
            reader_link_destination("Click here", "https://www.example.test/"),
            Some(("www.example.test".into(), false))
        );
    }

    #[test]
    fn a_label_that_reads_as_an_address_shows_where_it_goes() {
        use super::{Links, Urls, shown_target};
        assert_eq!(
            shown_target("the plan", "https://example.com/plan", Links::Label),
            None
        );
        assert_eq!(
            shown_target("example.com", "https://www.example.com/", Links::Label),
            None
        );
        assert_eq!(
            shown_target("bank.example", "https://other.example/login", Links::Label).as_deref(),
            Some("(other.example)")
        );
        // Any word of the label, not only a one-word label.
        assert_eq!(
            shown_target(
                "Sign in at paypal.com",
                "https://evil.example/login",
                Links::Label
            )
            .as_deref(),
            Some("(evil.example)")
        );
        assert_eq!(
            shown_target(
                "Sign in at paypal.com.",
                "https://www.paypal.com/signin",
                Links::Label
            ),
            None
        );
        // A host that only starts like the label's is somewhere else.
        assert_eq!(
            shown_target("bank.com", "https://bank.com.evil.example/", Links::Label).as_deref(),
            Some("(bank.com.evil.example)")
        );
        assert_eq!(
            shown_target("ada@example.com", "mailto:ada@example.com", Links::Label),
            None
        );
        assert_eq!(
            shown_target("ada@example.com", "mailto:eve@example.com", Links::Label).as_deref(),
            Some("(eve@example.com)")
        );
        // Words with dots that are not addresses.
        for label in ["v1.2 notes", "see e.g. the plan", "3.5 stars"] {
            assert_eq!(
                shown_target(label, "https://example.com/", Links::Label),
                None,
                "{label}"
            );
        }
        // On a raw line off the cursor, the same check runs.
        let line = "[bank.com](https://evil.example/login) and more";
        assert_eq!(
            shown(line, false, Urls::Fold(Links::Label)),
            "bank.com (evil.example) and more"
        );
        assert_eq!(
            shown(
                "[**bank.com**](https://evil.example/)",
                false,
                Urls::Fold(Links::Label)
            ),
            "**bank.com** (evil.example)"
        );
        // The HTML preview before send shows every destination.
        assert_eq!(
            shown_target("the plan", "https://example.com/plan", Links::Target).as_deref(),
            Some("(https://example.com/plan)")
        );
    }

    #[test]
    fn folded_ip_links_show_a_different_destination() {
        use super::{Links, Urls, inline_pieces, palette};
        let colors = palette(super::ThemeKind::Dark);
        for (label, href, host) in [
            ("192.0.2.7", "https://docs.example/notes", "docs.example"),
            (
                "2001:db8::7",
                "https://[2001:db8::8]/notes",
                "[2001:db8::8]",
            ),
        ] {
            let line = format!("[{label}]({href})");
            let expected = format!("{label} ({host})");
            assert_eq!(shown(&line, false, Urls::Fold(Links::Label)), expected);
            assert_eq!(shown(&line, true, Urls::Source), line);
            let doc = markdown_to_doc(&line);
            let super::BlockBody::Paragraph { inlines, .. } = &doc.blocks[0].body else {
                panic!("expected a paragraph");
            };
            let styled: String = inline_pieces(inlines, Links::Label, colors)
                .0
                .iter()
                .map(piece_text)
                .collect();
            assert_eq!(styled, expected);
        }
    }

    #[test]
    fn literal_ip_labels_use_the_same_host_normalization_as_urls() {
        use super::{Links, shown_target};
        for (label, href, host) in [
            (
                "See 192.000.002.007.:8443/notes",
                "https://192.0.2.7/",
                "192.0.2.7",
            ),
            (
                "2001:0DB8:0:0:0:0:0:7",
                "https://[2001:db8::7]/",
                "[2001:db8::7]",
            ),
            (
                "See ([2001:DB8::7]:8443/notes).",
                "https://[2001:db8::7]/",
                "[2001:db8::7]",
            ),
            (
                "::ffff:192.0.2.7",
                "https://[::ffff:c000:207]/",
                "[::ffff:c000:207]",
            ),
            (
                "[::ffff:192.0.2.7]",
                "https://[::ffff:c000:207]/",
                "[::ffff:c000:207]",
            ),
            ("192%2e0%2e2%2e7", "https://192.0.2.7/", "192.0.2.7"),
            ("192%2e0.2.7", "https://192.0.2.7/", "192.0.2.7"),
            ("192.0.519", "https://192.0.2.7/", "192.0.2.7"),
            ("3221225991", "https://192.0.2.7/", "192.0.2.7"),
            ("0xc0000207", "https://192.0.2.7/", "192.0.2.7"),
        ] {
            assert_eq!(shown_target(label, href, Links::Label), None, "{label}");
            assert_eq!(
                shown_target(label, "https://docs.example/", Links::Label).as_deref(),
                Some("(docs.example)"),
                "{label}"
            );
            assert_eq!(
                shown_target(label, href, Links::Host),
                Some(format!("({host})")),
                "{label}"
            );
        }
        for label in [
            "3.5 stars",
            "42 results",
            "1.2.3 notes",
            "v1.2.3.4 notes",
            "192.0.2.999",
            "2001:db8:7",
        ] {
            assert_eq!(
                shown_target(label, "https://docs.example/", Links::Label),
                None,
                "{label}"
            );
        }
    }

    #[test]
    fn an_idn_host_shows_in_its_ascii_form() {
        use super::{Links, Urls, shown_target};
        // Cyrillic letters that read as "paypal".
        let href = "https://\u{440}\u{430}\u{443}\u{440}\u{430}l.com/login";
        let note = |links| shown_target("the account", href, links).unwrap();
        for links in [Links::Label, Links::Host] {
            let note = note(links);
            assert!(
                note.starts_with("(xn--") && note.ends_with(".com)"),
                "{note}"
            );
        }
        assert!(note(Links::Target).starts_with("(https://xn--"));
        // A label that is the URL still shows where it really goes.
        assert!(shown_target(href, href, Links::Target).is_some());
        // As written, on the cursor line, the ASCII form sits beside it.
        let line = format!("[the account]({href})");
        let raw = shown(&line, true, Urls::Source);
        assert!(raw.starts_with(&line) && raw.contains("(xn--"), "{raw}");
    }

    #[test]
    fn a_mailto_look_alike_shows_its_ascii_domain_everywhere() {
        use super::{Links, Urls, ascii_target, shown_target};
        // "pаypal" with a Cyrillic "а": a mailto has no host to the URL
        // parser, so its domain was never put in `xn--` form.
        let address = "ada@p\u{430}ypal.com";
        let href = format!("mailto:{address}");
        let ascii = "ada@xn--pypal-4ve.com";
        // In the styled body, in every mode, even when the label is the
        // address itself.
        for label in ["write to Ada", address] {
            for links in [Links::Label, Links::Host] {
                assert_eq!(
                    shown_target(label, &href, links).as_deref(),
                    Some(format!("({ascii})").as_str()),
                    "{label} {links:?}"
                );
            }
            // The preview before send: the address, not percent-encoding.
            assert_eq!(
                shown_target(label, &href, Links::Target).as_deref(),
                Some(format!("(mailto:{ascii})").as_str()),
                "{label}"
            );
        }
        assert_eq!(ascii_target(&href), format!("mailto:{ascii}"));
        assert_eq!(
            ascii_target(&format!("{href}?subject=Hi")),
            format!("mailto:{ascii}?subject=Hi")
        );
        // On the cursor line, beside the address as written.
        let line = format!("[{address}]({href})");
        let raw = shown(&line, true, Urls::Source);
        assert!(
            raw.starts_with(&line) && raw.ends_with(&format!("({ascii})")),
            "{raw}"
        );
        // An ASCII address stays as it was.
        assert_eq!(
            shown_target("ada@example.com", "mailto:ada@example.com", Links::Label),
            None
        );
        assert_eq!(super::idn_place("mailto:ada@example.com"), None);
        // A second address is not hidden behind the first.
        assert_eq!(
            shown_target(
                "ada@bank.example",
                "mailto:ada@bank.example,eve@evil.example",
                Links::Label
            )
            .as_deref(),
            Some("(ada@bank.example,eve@evil.example)")
        );
    }

    #[test]
    fn a_trailing_dot_before_a_path_or_port_still_names_the_host() {
        use super::{Links, shown_target};
        for label in [
            "paypal.com./login",
            "paypal.com.:443",
            "https://paypal.com./login",
        ] {
            assert_eq!(
                shown_target(label, "https://evil.example/", Links::Label).as_deref(),
                Some("(evil.example)"),
                "{label}"
            );
            // Where it does go, the label says so: nothing to add.
            assert_eq!(
                shown_target(label, "https://paypal.com/login", Links::Label),
                None,
                "{label}"
            );
        }
        assert_eq!(
            shown_target("ada@paypal.com.", "mailto:eve@evil.example", Links::Label).as_deref(),
            Some("(eve@evil.example)")
        );
    }

    #[test]
    fn an_agent_changed_line_off_the_cursor_folds_both_brackets() {
        use super::{Links, Urls};
        // Round 3: "The March plan](https://…) is attached." kept its "]".
        let line = "The [March plan](https://files.example/plan) is attached.";
        assert_eq!(
            shown(line, false, Urls::Bare),
            "The March plan (https://files.example/plan) is attached."
        );
        // The whole target shows, even where the label names its host.
        assert_eq!(
            shown(
                "[files.example](https://files.example/plan)",
                false,
                Urls::Bare
            ),
            "files.example (https://files.example/plan)"
        );
        // A look-alike host shows in its ASCII form there too.
        let href = "https://p\u{430}ypal.com/";
        let bare = shown(&format!("[pay]({href})"), false, Urls::Bare);
        assert_eq!(bare, "pay (https://xn--pypal-4ve.com/)");
        // Off an agent's lines the label alone still shows.
        assert_eq!(
            shown(line, false, Urls::Fold(Links::Label)),
            "The March plan is attached."
        );
    }

    #[test]
    fn a_failed_send_gives_its_reason_once() {
        let reason = super::NO_RECIPIENT;
        assert!(super::repeats_block(&format!("Not sent: {reason}"), reason));
        // With nothing on the left, the bar says why send is blocked.
        assert!(!super::repeats_block("", reason));
        assert!(!super::repeats_block("normal", reason));
        assert!(!super::repeats_block("saved", reason));
    }

    #[test]
    fn a_hunk_is_found_where_it_is_not_where_its_text_first_appears() {
        // The same link earlier in the body is not the agent's edit.
        let link = "[pay](https://example.com/pay)";
        let mut snap = super::empty_snapshot("d");
        snap.body = format!("{link}\n\nThanks,\n{link}\n");
        snap.text = format!("---\nto: []\n---\n{}", snap.body);
        let base = snap.text.len() - snap.body.len();
        let second = snap.body.rfind(link).unwrap();
        snap.hunks = vec![fell_core::compose::HunkView {
            id: 4,
            kind: super::HunkKind::Body,
            start: base + second,
            end: base + second + link.len() + 1,
            label: String::new(),
            previous: "old".into(),
        }];
        assert_eq!(
            super::body_edit_ranges(&snap),
            vec![(second, second + link.len(), "old".to_string(), 4)]
        );
        assert_eq!(super::ordered_hunks(&snap), vec![(4, Some(4))]);
    }

    #[test]
    fn the_status_bar_says_the_mode_and_nothing_obvious() {
        for status in ["", "insert", "normal"] {
            assert!(super::idle_status(status), "{status}");
        }
        assert!(!super::idle_status("Sending…"));
    }

    #[test]
    fn canceled_leader_groups_leave_the_current_notice_and_actions_update_it() {
        let (_root, folder, hub) = compose_review_fixture("Review notes\n");
        let mut app = gpui::TestAppContext::single();
        let (view, cx) =
            app.add_window_view(|_, cx| super::ComposeView::new(hub, "draft", folder, cx));
        view.update(cx, |view, cx| {
            view.status = "kept the edit".into();
            for key in ["c", "m", "a", "?"] {
                for cancel in ["escape", "z"] {
                    view.set_leader(Some(super::LeaderGroup::Root), cx);
                    view.leader_key(key, cx);
                    assert!(view.leader.is_some());
                    view.which_visible = true;
                    view.leader_key(cancel, cx);
                    assert!(view.leader.is_none());
                    assert!(!view.which_visible);
                    assert_eq!(view.status.as_ref(), "kept the edit");
                }
            }
            view.set_leader(Some(super::LeaderGroup::Root), cx);
            view.leader_key("m", cx);
            view.leader_key("r", cx);
            assert!(view.leader.is_none());
            assert_eq!(view.status.as_ref(), "raw markdown");
        });
    }

    #[test]
    fn compose_chords_show_the_current_continuations_and_back_up_one_level() {
        use super::LeaderGroup;
        let (_root, folder, hub) = compose_review_fixture("Review notes\n");
        let mut app = gpui::TestAppContext::single();
        let (view, cx) =
            app.add_window_view(|_, cx| super::ComposeView::new(hub, "draft", folder, cx));
        view.update(cx, |view, cx| {
            view.keymap.which_key_ms = 0;
            view.motion = super::Motion::new(true);
            view.set_leader(Some(LeaderGroup::Root), cx);
            assert!(view.which_visible);
            assert!(view.which_arrival.is_some());
            view.leader_key("m", cx);
            assert_eq!(view.leader, Some(LeaderGroup::Mail));
            assert!(view.which_arrival.is_none());
            assert_eq!(
                view.leader
                    .unwrap()
                    .actions()
                    .iter()
                    .map(|entry| entry.0)
                    .collect::<Vec<_>>(),
                ["d", "s", "p", "r", "q", "t"],
            );
            view.leader_key("backspace", cx);
            assert_eq!(view.leader, Some(LeaderGroup::Root));
            assert!(view.which_visible);
            view.leader_key("a", cx);
            assert_eq!(view.leader, Some(LeaderGroup::Agent));
            view.leader_key("m", cx);
            assert_eq!(view.leader, None);
            assert!(!view.which_visible);
            view.set_leader(Some(LeaderGroup::Root), cx);
            view.leader_key("backspace", cx);
            assert_eq!(view.leader, None);
        });
    }

    #[test]
    fn a_narrow_status_drops_whole_parts_before_shortening_words() {
        let measure = |text: &str| text.chars().count() as f32;
        let status = "kept the edit · u undo · all reviewed";
        assert_eq!(
            super::fit_status(status, 25., &measure),
            "kept the edit · u undo"
        );
        assert_eq!(super::fit_status(status, 19., &measure), "kept the edit");
        assert_eq!(super::fit_status(status, 10., &measure), "kept the…");
    }

    /// A key as the window delivers it: what it types, when it types.
    fn key(
        view: &mut super::ComposeView,
        stroke: &str,
        cx: &mut gpui::Context<super::ComposeView>,
    ) {
        let (stroke, typed) = match stroke {
            "P" => ("shift-p", Some("P")),
            stroke if stroke.chars().count() == 1 => (stroke, Some(stroke)),
            stroke => (stroke, None),
        };
        let mut keystroke =
            gpui::Keystroke::parse_with_os(stroke, gpui::OperatingSystem::Linux).unwrap();
        keystroke.key_char = typed.map(str::to_string);
        view.on_key(
            &gpui::KeyDownEvent {
                keystroke,
                is_held: false,
                prefer_character_input: false,
            },
            cx,
        );
    }

    #[test]
    fn paste_keys_insert_the_clipboard_as_one_undo_step() {
        use super::Mode;
        let (_root, folder, hub) = compose_review_fixture("Hello world\n");
        let mut app = gpui::TestAppContext::single();
        let (view, cx) =
            app.add_window_view(|_, cx| super::ComposeView::new(hub, "draft", folder, cx));
        view.update(cx, |view, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("big\r\nnew".into()));
            view.field = super::Field::Body;
            view.editor.row = 0;
            view.editor.col = 5;
            view.editor.mode = Mode::Insert;
            key(view, "x", cx);
            key(view, "ctrl-v", cx);
            assert_eq!(view.editor.lines, ["Helloxbig", "new world"]);
            assert_eq!((view.editor.row, view.editor.col), (1, 3));
            assert!(view.editor.mode == Mode::Insert);
            key(view, "escape", cx);
            view.undo();
            assert_eq!(view.editor.lines, ["Hellox world"]);

            // Normal mode: `p` puts after the cursor, `P` and Ctrl-v before
            // it, with a count, and the cursor ends on the last character.
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("ab".into()));
            view.editor.col = 0;
            key(view, "p", cx);
            assert_eq!(view.editor.lines[0], "Habellox world");
            assert_eq!(view.editor.col, 2);
            key(view, "2", cx);
            key(view, "P", cx);
            assert_eq!(view.editor.lines[0], "Haababbellox world");
            assert_eq!(view.editor.col, 5);
            assert!(view.editor.mode == Mode::Normal);

            // A count with a zero in it is a count, not the `0` motion.
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("z".into()));
            view.editor.col = 0;
            key(view, "1", cx);
            key(view, "0", cx);
            key(view, "P", cx);
            assert_eq!(view.editor.lines[0], "zzzzzzzzzzHaababbellox world");
            assert_eq!(view.editor.col, 9);
            view.undo();

            // Whole lines go in as lines: `p` below, `P` above.
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("one\ntwo\n".into()));
            view.editor.col = 3;
            key(view, "p", cx);
            assert_eq!(view.editor.lines, ["Haababbellox world", "one", "two"]);
            assert_eq!((view.editor.row, view.editor.col), (1, 0));
            key(view, "P", cx);
            assert_eq!(view.editor.lines[1..3], ["one", "two"]);
            assert_eq!(view.editor.lines.len(), 5);
            view.undo();
            view.undo();

            // Visual mode: the paste replaces what `d` would delete.
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("NEW".into()));
            view.editor.row = 0;
            view.editor.col = 2;
            key(view, "v", cx);
            key(view, "l", cx);
            key(view, "l", cx);
            key(view, "p", cx);
            assert_eq!(view.editor.lines[0], "HaNEWbbellox world");
            assert!(view.editor.mode == Mode::Normal);
            view.undo();
            assert_eq!(view.editor.lines[0], "Haababbellox world");

            // Across lines too, and only `p`/`P` put whole lines: Ctrl-v
            // in normal mode goes in at the caret.
            view.editor.lines = vec!["one two".into(), "three four".into()];
            view.push_body();
            view.editor.row = 0;
            view.editor.col = 4;
            view.editor.preferred = 4;
            key(view, "v", cx);
            key(view, "j", cx);
            // The earlier visual put left the replaced text in the unnamed
            // register. Use the clipboard explicitly for this paste.
            key(view, "\"", cx);
            key(view, "+", cx);
            key(view, "p", cx);
            assert_eq!(view.editor.lines, ["one NEW four"]);
            view.undo();
            // Pasted blocks keep lines of their own: a list after typed
            // text starts on a new line, and text after it stays out.
            view.editor.lines = vec!["Notes: world".into()];
            view.push_body();
            view.editor.row = 0;
            view.editor.col = 7;
            view.editor.mode = Mode::Insert;
            // (Converted from HTML; the test clipboard has no HTML.)
            view.insert_paste(
                Some(fell_core::compose::Pasted {
                    text: "- Revenue\n- Margin".into(),
                    converted: true,
                    images_left_out: false,
                }),
                false,
                super::Put::Caret,
                1,
            );
            assert_eq!(
                view.editor.lines,
                ["Notes:", "- Revenue", "- Margin", "", "world"]
            );
            assert_eq!((view.editor.row, view.editor.col), (2, 8));
            view.undo();
            // A pasted numbered list keeps apart from a list already there,
            // so neither takes the other's numbering.
            view.editor.lines = vec!["".into(), "20. Existing".into()];
            view.push_body();
            view.editor.row = 0;
            view.editor.col = 0;
            view.insert_paste(
                Some(fell_core::compose::Pasted {
                    text: "7. A\n8. B".into(),
                    converted: true,
                    images_left_out: false,
                }),
                false,
                super::Put::Caret,
                1,
            );
            assert_eq!(view.editor.lines, ["7. A", "8. B", "", "20. Existing"]);
            view.undo();
            view.editor.lines = vec!["Notes: world".into()];
            view.push_body();
            view.editor.row = 0;
            // Plain text that only looks like Markdown stays inline.
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("#526".into()));
            view.editor.col = 7;
            key(view, "ctrl-v", cx);
            assert_eq!(view.editor.lines, ["Notes: #526world"]);
            key(view, "escape", cx);
            view.undo();
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("x\n".into()));
            view.editor.row = 0;
            view.editor.col = 0;
            key(view, "ctrl-v", cx);
            assert_eq!(view.editor.lines[..2], ["x", "Notes: world"]);
            view.undo();

            // An image on the clipboard says so; an edit cancels a paste
            // still converting.
            cx.write_to_clipboard(gpui::ClipboardItem::new_image(&gpui::Image::from_bytes(
                gpui::ImageFormat::Png,
                vec![1, 2, 3],
            )));
            key(view, "p", cx);
            assert_eq!(view.status.as_ref(), "images can't be pasted yet");
            view.paste_pending = Some(view.paste_generation);
            key(view, "x", cx);
            assert_eq!(view.status.as_ref(), "paste canceled");
            assert!(view.paste_pending.is_none());
        });
    }

    #[test]
    fn header_paste_is_one_line_and_middle_click_uses_the_primary_selection() {
        let (_root, folder, hub) = compose_review_fixture("Hello\n");
        let mut app = gpui::TestAppContext::single();
        let (view, cx) =
            app.add_window_view(|_, cx| super::ComposeView::new(hub, "draft", folder, cx));
        view.update(cx, |view, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                "Ada <ada@example.com>\n\nbob@example.com\n".into(),
            ));
            view.focus_header(super::Field::To);
            key(view, "ctrl-shift-v", cx);
            assert_eq!(view.to_line, "Ada <ada@example.com>, bob@example.com");

            cx.write_to_primary(gpui::ClipboardItem::new_string("Q3\nnumbers".into()));
            view.focus_header(super::Field::Subject);
            key(view, "R", cx);
            key(view, "e", cx);
            view.paste_primary(cx);
            assert_eq!(view.subject_line, "ReQ3 numbers");
            // Undo takes the paste back and keeps what was typed.
            view.undo();
            assert_eq!(view.subject_line, "Re");

            view.field = super::Field::Body;
            view.editor.mode = super::Mode::Insert;
            view.editor.row = 0;
            view.editor.col = 5;
            view.paste_primary(cx);
            assert_eq!(view.editor.lines[0], "HelloQ3");
            assert_eq!(view.editor.lines[1], "numbers");
        });
    }

    #[test]
    fn paste_keys_are_recognized() {
        use super::Paste;
        let paste = |stroke: &str| {
            let stroke =
                gpui::Keystroke::parse_with_os(stroke, gpui::OperatingSystem::Linux).unwrap();
            Paste::from_key(&stroke.key, &stroke.modifiers)
        };
        assert_eq!(paste("ctrl-v"), Some(Paste::Rich));
        assert_eq!(paste("ctrl-shift-v"), Some(Paste::Plain));
        assert_eq!(paste("shift-insert"), Some(Paste::Rich));
        assert_eq!(paste("v"), None);
        assert_eq!(paste("ctrl-alt-v"), None);
        assert_eq!(super::palette_action("paste"), Some("paste"));
        assert_eq!(super::palette_action("pa"), Some("paste"));
        assert_eq!(super::palette_action("paste plain"), Some("paste plain"));
        assert_eq!(super::palette_action("paste p"), Some("paste plain"));
        assert_eq!(super::palette_action("paste "), Some("paste"));
        assert_eq!(super::palette_action("p"), None);
        assert_eq!(super::palette_action("pr"), Some("preview"));
    }

    pub(super) fn compose_review_fixture(
        body: &str,
    ) -> (
        tempfile::TempDir,
        std::path::PathBuf,
        std::sync::Arc<fell_core::compose::DraftHub>,
    ) {
        use fell_core::compose::{DraftFields, DraftHub, DraftSession};

        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("draft");
        std::fs::create_dir(&folder).unwrap();
        let session = DraftSession::testing_create_local(
            folder.clone(),
            "draft",
            fell_core::AccountId("local".into()),
            DraftFields::default(),
            body,
        )
        .unwrap();
        let hub = std::sync::Arc::new(DraftHub::new());
        hub.insert(session);
        (root, folder, hub)
    }

    #[test]
    fn send_waits_for_a_frame_after_a_recipient_edit() {
        let (_root, session) =
            crate::tests::test_session("draft", fell_core::AccountId("local".into()));
        let folder = session.folder().to_path_buf();
        let hub = std::sync::Arc::new(fell_core::compose::DraftHub::new());
        hub.insert(session);
        let mut app = gpui::TestAppContext::single();
        let (view, cx) =
            app.add_window_view(|_, cx| super::ComposeView::new(hub.clone(), "draft", folder, cx));
        // The first frame authorized only the original recipient revision.
        view.update(cx, |view, cx| {
            view.preview = true;
            let painted = view.painted_frame.borrow().clone().unwrap();
            hub.with_session("draft", |session| {
                assert!(session.frame_is_current(&painted));
                session
                    .edit(session.revision(), "ada@example.com", "second@example.test")
                    .unwrap();
            });
            view.sync_from_hub();
            view.sync_from_hub();
            assert!(view.to_line.contains("second@example.test"));
            view.send(cx);
            assert!(view.sending.is_none());
            assert!(view.status.contains("on screen before send"));
            assert_eq!(*view.painted_frame.borrow(), Some(painted));
            cx.notify();
        });
        cx.run_until_parked();
        view.update(cx, |view, cx| {
            let painted = view.painted_frame.borrow();
            hub.with_session("draft", |session| {
                assert!(!session.frame_is_current(painted.as_ref().unwrap()));
            });
            view.preview = false;
            cx.notify();
        });
        cx.run_until_parked();
        view.update(cx, |view, _| {
            let prepared = view.prepare_painted_send().unwrap().unwrap();
            assert_eq!(prepared.outgoing.draft.to, ["second@example.test"]);
            hub.with_session("draft", |session| session.end_send(None));
        });
    }

    #[test]
    fn painting_a_changed_draft_invalidates_the_send_status_once() {
        let (_root, folder, hub) = compose_review_fixture("Before\n");
        let mut app = gpui::TestAppContext::single();
        let (view, cx) =
            app.add_window_view(|_, cx| super::ComposeView::new(hub.clone(), "draft", folder, cx));
        cx.run_until_parked();

        let notifications = std::rc::Rc::new(std::cell::Cell::new(0));
        let observed = notifications.clone();
        let _subscription =
            cx.update(|_, cx| cx.observe(&view, move |_, _| observed.set(observed.get() + 1)));
        view.update(cx, |_, cx| {
            hub.with_session("draft", |session| {
                session.set_body_from_user("After\n".into());
            });
            cx.notify();
        });
        cx.run_until_parked();
        // One notification requests the edited frame, then painting it
        // requests the footer refresh. The second paint must settle.
        assert_eq!(notifications.get(), 2);
    }

    #[test]
    fn the_virtualized_body_stays_visible_while_editing_the_header() {
        let (_root, folder, hub) = compose_review_fixture("Draft\n\n4. First\n5. Second\n");
        let mut app = gpui::TestAppContext::single();
        let (view, cx) = app.add_window_view(|_, cx| {
            let mut view = super::ComposeView::new(hub, "draft", folder, cx);
            view.start_editing();
            view.editor.row = 0;
            view
        });
        let marker = "compose-styled-marker-5.";
        assert!(cx.debug_bounds(marker).is_some());

        view.update(cx, |view, cx| {
            view.focus_header(super::Field::To);
            cx.notify();
        });
        cx.run_until_parked();

        assert!(cx.debug_bounds(marker).is_some());
    }

    #[test]
    fn compose_register_puts_repeat_and_allow_explicit_clipboard_text() {
        use super::registers::Register;

        let (_root, folder, hub) = compose_review_fixture("aaaa\nbbbb\ncccc\n");
        let mut app = gpui::TestAppContext::single();
        let (view, cx) = app.add_window_view(|_, cx| {
            let mut view = super::ComposeView::new(hub, "draft", folder, cx);
            view.field = super::Field::Body;
            view
        });
        view.update(cx, |view, cx| {
            for key in ["y", "y"] {
                assert!(view.register_key(key, cx));
            }
            assert_eq!(
                view.registers.unnamed,
                Some(Register::Linewise(vec!["aaaa".into()]))
            );
            view.normal_key("j", None);
            assert!(view.register_key("p", cx));
            assert!(view.register_key(".", cx));
            assert_eq!(view.editor.lines, ["aaaa", "bbbb", "aaaa", "aaaa", "cccc"]);
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("clip".into()));
            for key in ["\"", "+", "p"] {
                assert!(view.register_key(key, cx));
            }
            assert_eq!(view.editor.lines[3], "aclipaaa");
            assert_eq!(
                view.registers.unnamed,
                Some(Register::Linewise(vec!["aaaa".into()]))
            );
        });
    }

    #[test]
    fn explicit_selection_put_preserves_a_characterwise_yank_ending_in_a_break() {
        for register in ["+", "*"] {
            let (_root, folder, hub) = compose_review_fixture("abc\ndef\nghi\n");
            let mut app = gpui::TestAppContext::single();
            let (view, cx) = app.add_window_view(|_, cx| {
                let mut view = super::ComposeView::new(hub, "draft", folder, cx);
                view.field = super::Field::Body;
                view
            });
            view.update(cx, |view, cx| {
                for stroke in [
                    "0", "l", "v", "$", "\"", register, "y", "j", "\"", register, "p",
                ] {
                    key(view, stroke, cx);
                }
                assert_eq!(view.editor.lines, ["abc", "debc", "f", "ghi"]);
            });
        }
    }

    #[test]
    fn an_unsupported_register_reports_the_name_and_escape_cancels_a_prefix() {
        let (_root, folder, hub) = compose_review_fixture("aaa\nbbb\n");
        let mut app = gpui::TestAppContext::single();
        let (view, cx) = app.add_window_view(|_, cx| {
            let mut view = super::ComposeView::new(hub, "draft", folder, cx);
            view.field = super::Field::Body;
            view
        });
        view.update(cx, |view, cx| {
            for stroke in ["y", "y", "\"", "a", "d", "d"] {
                key(view, stroke, cx);
            }
            assert_eq!(view.editor.lines, ["aaa", "bbb"]);
            assert_eq!(
                view.status.as_ref(),
                "register a isn't available in compose"
            );

            for stroke in ["\"", "escape", "p"] {
                key(view, stroke, cx);
            }
            assert_eq!(view.editor.lines, ["aaa", "aaa", "bbb"]);
        });
    }

    #[test]
    fn counted_jumps_do_not_leak_into_delete_and_black_hole_keeps_the_register() {
        use super::registers::Register;

        let (_root, folder, hub) = compose_review_fixture("aaa\nbbb\nccc\nddd\neee\n");
        let mut app = gpui::TestAppContext::single();
        let (view, cx) = app.add_window_view(|_, cx| {
            let mut view = super::ComposeView::new(hub, "draft", folder, cx);
            view.field = super::Field::Body;
            view
        });
        view.update(cx, |view, cx| {
            for stroke in ["2", "g", "g", "y", "y", "3", "G", "\"", "_", "d", "d"] {
                key(view, stroke, cx);
            }
            assert_eq!(view.editor.lines, ["aaa", "bbb", "ddd", "eee"]);
            assert_eq!(
                view.registers.unnamed,
                Some(Register::Linewise(vec!["bbb".into()]))
            );

            for stroke in ["p", "2", "g", "g", "d", "d"] {
                key(view, stroke, cx);
            }
            assert_eq!(view.editor.lines, ["aaa", "ddd", "bbb", "eee"]);
        });
    }

    #[test]
    fn visual_body_rows_paint_selection_in_source_coordinates() {
        const HIGHLIGHTS: [&str; 5] = [
            "compose-selected-0",
            "compose-selected-1",
            "compose-selected-2",
            "compose-selected-3",
            "compose-selected-4",
        ];
        let cases = [
            ("plain", "Plain paragraph.\n", (0, 1), "v l", [0].as_slice()),
            (
                "padded and blank",
                "  Plain paragraph.\n\nNext paragraph.\n",
                (0, 2),
                "v 2 j",
                [0, 1, 2].as_slice(),
            ),
            (
                "joined",
                "First source line\ncontinuation.\n\nUnselected text\nand its continuation.\n",
                (0, 1),
                "v j",
                [0, 1].as_slice(),
            ),
            (
                "list",
                "- First item\n- Second item\n",
                (0, 2),
                "v j",
                [0, 1].as_slice(),
            ),
            ("list marker", "- Item\n", (0, 0), "v", [].as_slice()),
            (
                "quote",
                "> First line\n> second line\n",
                (0, 2),
                "v j",
                [0, 1].as_slice(),
            ),
            (
                "nested quote",
                "> First paragraph\n>\n> - Nested item\n",
                (0, 2),
                "v 2 j",
                [0, 1, 2].as_slice(),
            ),
            (
                "hard break",
                "First  \nSecond\n",
                (0, 1),
                "v j",
                [0, 1].as_slice(),
            ),
            (
                "code and fences",
                "```\nlet answer = 42;\n```\n",
                (0, 0),
                "v 2 j",
                [0, 1, 2].as_slice(),
            ),
            (
                "image",
                "![Map](./map.png)\n",
                (0, 2),
                "v l",
                [0].as_slice(),
            ),
            (
                "signature",
                "Body\n\n-- \nName\n",
                (2, 0),
                "v j",
                [2, 3].as_slice(),
            ),
            ("raw", "<First>\nSecond\n", (0, 1), "V j", [0, 1].as_slice()),
        ];
        for (name, body, (row, col), keys, selected) in cases {
            let (_root, folder, hub) = compose_review_fixture(body);
            let mut app = gpui::TestAppContext::single();
            let (view, cx) = app.add_window_view(|_, cx| {
                let mut view = super::ComposeView::new(hub, "draft", folder, cx);
                view.field = super::Field::Body;
                view.raw = name == "raw";
                (view.editor.row, view.editor.col) = (row, col);
                view
            });
            view.update(cx, |view, cx| {
                for stroke in keys.split_ascii_whitespace() {
                    key(view, stroke, cx);
                }
                cx.notify();
            });
            cx.run_until_parked();

            for (row, highlight) in HIGHLIGHTS[..body.lines().count()].iter().enumerate() {
                let bounds = cx.debug_bounds(highlight);
                assert_eq!(
                    bounds.is_some(),
                    selected.contains(&row),
                    "{name}, row {row}"
                );
            }
            if name == "list marker" {
                assert!(cx.debug_bounds("compose-selected-marker-0").is_some());
            }
        }
    }

    #[test]
    fn a_yank_keeps_dot_repeat_and_supplies_the_new_put_text() {
        let (_root, folder, hub) = compose_review_fixture("alpha\nbeta\ngamma\n");
        let mut app = gpui::TestAppContext::single();
        let (view, cx) = app.add_window_view(|_, cx| {
            let mut view = super::ComposeView::new(hub, "draft", folder, cx);
            view.field = super::Field::Body;
            (view.editor.row, view.editor.col) = (0, 0);
            view
        });
        view.update(cx, |view, cx| {
            for stroke in ["y", "y", "p", "j", "y", "y", "."] {
                key(view, stroke, cx);
            }
            assert_eq!(
                view.editor.lines,
                ["alpha", "alpha", "beta", "beta", "gamma"]
            );
            assert_eq!((view.editor.row, view.editor.col), (3, 0));
        });
    }

    #[test]
    fn a_visual_line_yank_uses_the_top_lines_vim_cursor_column() {
        use super::registers::Register;

        for (row, col, motion, expected_col) in [(0, 4, "j", 0), (1, 6, "k", 6)] {
            let (_root, folder, hub) = compose_review_fixture("  alpha\n    beta\ngamma\n");
            let mut app = gpui::TestAppContext::single();
            let (view, cx) = app.add_window_view(|_, cx| {
                let mut view = super::ComposeView::new(hub, "draft", folder, cx);
                view.field = super::Field::Body;
                (view.editor.row, view.editor.col) = (row, col);
                view
            });
            view.update(cx, |view, cx| {
                for stroke in ["V", motion, "y"] {
                    key(view, stroke, cx);
                }
                assert_eq!((view.editor.row, view.editor.col), (0, expected_col));
                assert_eq!(
                    view.registers.unnamed,
                    Some(Register::Linewise(vec![
                        "  alpha".into(),
                        "    beta".into()
                    ]))
                );
            });
        }
    }

    #[test]
    fn a_linewise_visual_put_preserves_empty_characterwise_remnants() {
        use super::registers::Register;

        // Vim 9.1 keeps a line for each remnant, even when it is empty.
        for (keys, expected_lines, replaced) in [
            ("y y v 4 l p", ["", "hello world", " world"], "hello"),
            ("y y 6 l v $ p", ["hello ", "hello world", ""], "world"),
            ("y y v 1 0 l p", ["", "hello world", ""], "hello world"),
            ("y y v $ p", ["", "hello world", ""], "hello world"),
        ] {
            let (_root, folder, hub) = compose_review_fixture("hello world\n");
            let mut app = gpui::TestAppContext::single();
            let (view, cx) = app.add_window_view(|_, cx| {
                let mut view = super::ComposeView::new(hub, "draft", folder, cx);
                view.field = super::Field::Body;
                view
            });
            view.update(cx, |view, cx| {
                for stroke in keys.split_ascii_whitespace() {
                    key(view, stroke, cx);
                }
                assert_eq!(view.editor.lines, expected_lines, "{keys}");
                assert_eq!((view.editor.row, view.editor.col), (1, 0), "{keys}");
                assert_eq!(
                    view.registers.unnamed,
                    Some(Register::Characterwise(replaced.into())),
                    "{keys}"
                );
            });
        }
    }

    #[test]
    fn lowercase_visual_put_replaces_the_register_and_uppercase_keeps_it() {
        use super::registers::Register;

        let (_root, folder, hub) = compose_review_fixture("abcd\nefgh\nijkl\n");
        let mut app = gpui::TestAppContext::single();
        let (view, cx) = app.add_window_view(|_, cx| {
            let mut view = super::ComposeView::new(hub, "draft", folder, cx);
            view.field = super::Field::Body;
            view
        });
        view.update(cx, |view, cx| {
            view.registers.unnamed = Some(Register::Characterwise("ZZ".into()));
            assert!(view.register_key("v", cx));
            view.visual_key("l");
            assert!(view.register_key("p", cx));
            assert_eq!(view.editor.lines[0], "ZZcd");
            assert_eq!(
                view.registers.unnamed,
                Some(Register::Characterwise("ab".into()))
            );
            view.normal_key("j", None);
            assert!(view.register_key("V", cx));
            assert!(view.register_key("P", cx));
            assert_eq!(view.editor.lines[1], "ab");
            assert_eq!(
                view.registers.unnamed,
                Some(Register::Characterwise("ab".into()))
            );
        });
    }

    #[test]
    fn compose_review_regressions_click_a_tinted_item_in_source_coordinates() {
        use gpui::{Modifiers, point, px};

        let (_root, folder, hub) = compose_review_fixture(
            "Review

- Old body
- Untouched
",
        );
        hub.with_session("draft", |draft| {
            draft
                .edit(
                    draft.revision(),
                    "Old body",
                    "[Fresh](https://example.test) body  ",
                )
                .unwrap();
        });
        let mut app = gpui::TestAppContext::single();
        let (view, cx) = app.add_window_view(|_, cx| {
            let mut view = super::ComposeView::new(hub, "draft", folder, cx);
            view.start_editing();
            view.editor.row = 0;
            view.editor.col = 0;
            view
        });

        for (selector, row, col) in [
            ("compose-list-source-2", 2, 3),
            ("compose-list-source-3", 3, 2),
        ] {
            let item = cx.debug_bounds(selector).unwrap();
            cx.simulate_click(
                point(item.left() + px(2.), item.top() + item.size.height * 0.5),
                Modifiers::default(),
            );
            view.update(cx, |view, _| {
                assert_eq!((view.editor.row, view.editor.col), (row, col));
            });
        }
    }

    #[test]
    fn compose_review_regressions_list_items_keep_literal_block_prefixes() {
        use super::{Mode, Source, ThemeKind, Urls, clickable_source_text, list_item_styles};

        let font = gpui::font("Liberation Sans");
        let colors = super::palette(ThemeKind::Dark);
        for (text, expected) in [
            ("2024. **notes**", "2024. notes"),
            (">5 replies", ">5 replies"),
            ("# of seats", "# of seats"),
            ("* literal asterisk", "* literal asterisk"),
            ("**first word**", "first word"),
        ] {
            let item = format!("{text}  ");
            let line = format!("- {item}");
            let styles = list_item_styles(&line, 2);
            for (urls, tinted) in [(Urls::Bare, true), (Urls::Fold(super::Links::Label), false)] {
                let source = Source {
                    line: &item,
                    cursor: None,
                    mode: Mode::Normal,
                };
                let rendered = clickable_source_text(source, &styles, urls, tinted, &font, colors);
                assert_eq!(rendered.text, format!("{expected}  "));
            }
        }
    }

    #[test]
    fn compose_review_regressions_reopening_auto_focus_still_follows_arrivals() {
        let (_root, folder, hub) = compose_review_fixture(
            "Original heading

Original detail
",
        );
        hub.with_session("draft", |draft| {
            draft
                .edit(draft.revision(), "Original heading", "New heading")
                .unwrap();
        });
        let mut app = gpui::TestAppContext::single();
        let previous = {
            let (view, cx) = app.add_window_view(|_, cx| {
                let mut view = super::ComposeView::new(hub.clone(), "draft", folder.clone(), cx);
                view.start_editing();
                view
            });
            view.update(cx, |view, _| view.focused_hunk.unwrap())
        };
        let (view, cx) = app.add_window_view(|_, cx| {
            let mut view = super::ComposeView::new(hub.clone(), "draft", folder, cx);
            view.start_editing();
            view
        });
        let new = hub
            .with_session("draft", |draft| {
                draft
                    .edit(draft.revision(), "Original detail", "New detail")
                    .unwrap();
                draft
                    .snapshot()
                    .hunks
                    .into_iter()
                    .find(|hunk| hunk.id != previous)
                    .unwrap()
                    .id
            })
            .unwrap();
        view.update(cx, |view, _| {
            view.sync_from_hub();
            assert_eq!(view.focused_hunk, Some(new));
            assert_eq!(view.editor.lines[view.editor.row], "New detail");
        });
    }

    #[test]
    fn reopening_a_review_restores_the_last_focused_edit() {
        use fell_core::compose::{DraftFields, DraftHub, DraftSession};

        let root = tempfile::tempdir().unwrap();
        let id = String::from("draft");
        let folder = root.path().join(&id);
        std::fs::create_dir(&folder).unwrap();
        let session = DraftSession::testing_create_local(
            folder.clone(),
            id.clone(),
            fell_core::AccountId("local".into()),
            DraftFields::default(),
            super::demo_body(),
        )
        .unwrap();
        let hub = std::sync::Arc::new(DraftHub::new());
        hub.insert(session);
        hub.with_session(&id, |draft| {
            draft
                .edit(draft.revision(), "Revenue up", "Revenue doubled")
                .unwrap();
            draft
                .edit(
                    draft.revision(),
                    "A quote from the last review",
                    "A quote from Friday",
                )
                .unwrap();
        });

        let mut app = gpui::TestAppContext::single();
        let last = {
            let (view, cx) = app.add_window_view(|_, cx| {
                let mut view = super::ComposeView::new(hub.clone(), id.clone(), folder.clone(), cx);
                view.start_editing();
                view
            });
            view.update(cx, |view, _| {
                let first = view.focused_hunk.unwrap();
                view.goto_hunk(true);
                let last = view.focused_hunk.unwrap();
                assert_ne!(first, last);
                (last, view.editor.row, view.editor.col)
            })
        };
        let (view, cx) = app.add_window_view(|_, cx| {
            let mut view = super::ComposeView::new(hub, id, folder, cx);
            view.start_editing();
            view
        });
        view.update(cx, |view, _| {
            assert_eq!(
                (view.focused_hunk.unwrap(), view.editor.row, view.editor.col),
                last
            );
        });
    }

    #[test]
    fn a_draft_preview_loses_bidi_controls_but_keeps_its_lines() {
        let doc = fell_core::compose::markdown_to_doc(
            "Pay \u{202e}eciovni\u{202c} [here\u{200b}](https://example.com)\nnow\n",
        );
        let safe = super::safe_doc(&doc);
        let fell_core::compose::BlockBody::Paragraph { inlines, .. } = &safe.blocks[0].body else {
            panic!("{safe:?}");
        };
        let text: String = inlines
            .iter()
            .map(|inline| match inline {
                fell_core::compose::Inline::Text(text) => text.clone(),
                fell_core::compose::Inline::Link { text, .. } => format!("[{text}]"),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(text, "Pay eciovni [here] now");
        // Breaks and tabs, which plain lines and code keep, stay.
        assert_eq!(super::text_safe("a\nb\u{202e}c\td"), "a\nbc\td");
    }

    #[test]
    fn a_missing_recipient_blocks_send_only_once_send_is_tried() {
        let mut snap = super::empty_snapshot("d");
        snap.send_block = Some(super::NO_RECIPIENT.into());
        assert_eq!(super::shown_send_block(&snap, false), None);
        assert_eq!(
            super::shown_send_block(&snap, true).map(String::as_str),
            Some(super::NO_RECIPIENT)
        );
        // Any other block shows at once.
        snap.send_block = Some("from is not this account".into());
        assert!(super::shown_send_block(&snap, false).is_some());
    }

    #[test]
    fn an_unavailable_account_uses_the_feedback_panel_instead_of_the_send_hint() {
        let mut snap = super::empty_snapshot("d");
        snap.send_block = Some(super::SEND_UNAVAILABLE.into());
        for wide in [false, true] {
            assert!(
                super::status_right(&snap, "insert", false, wide, &Default::default()).is_empty()
            );
        }
    }

    #[test]
    fn an_unreadable_account_preserves_from_and_signature_after_reopen() {
        use super::*;
        use fell_core::{
            Account, BackendKind, Store,
            compose::{DraftFields, DraftSession, StoredCompose},
        };
        use std::{fs, os::unix::fs::PermissionsExt};

        let Some(root) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let account = AccountId("mail".into());
        let db = root.join("mail.db");
        let store = Store::open(&db).unwrap();
        store
            .upsert_account(&Account {
                id: account.clone(),
                email: "primary@example.com".into(),
                display_name: String::new(),
                backend_kind: BackendKind::Bridge,
            })
            .unwrap();
        let fields = DraftFields {
            from: "Studio <alias@example.com>".into(),
            to: vec!["recipient@example.com".into()],
            ..DraftFields::default()
        };
        let signature = "-- \nStudio team\n";
        let folder = DraftSession::start_stored_in(
            &root.join("drafts"),
            StoredCompose {
                id: "config-edit".into(),
                account_id: account.clone(),
                fields,
                body: format!("Letter\n\n{signature}"),
                files: Vec::new(),
                identities: vec!["primary@example.com".into(), "alias@example.com".into()],
                managed_signature: Some(signature.into()),
                owner: String::new(),
                reply: Default::default(),
            },
            &db,
        )
        .unwrap();
        let mut session = DraftSession::open_folder(&folder, account.clone()).unwrap();
        let mut feedback = SendFeedbackState::default();
        let config = root.join("config/fell/accounts/mail.toml");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        let valid = "id = 'mail'\nemail = 'primary@example.com'\nname = 'Primary'\npassword = 'test'\n\
                     [[identities]]\naddress = 'primary@example.com'\nsignature = 'Primary team'\n\
                     [[identities]]\naddress = 'alias@example.com'\nname = 'Studio'\nsignature = 'Studio team'\n";
        fs::write(&config, valid).unwrap();
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
        let read = || crate::mailbox::send_account_config(&account);
        assert!(feedback.update_account_config(&mut session, 0, read()));
        assert_eq!(session.identities().len(), 2);

        fs::write(&config, "email = '").unwrap();
        assert!(feedback.update_account_config(&mut session, 0, read()));
        assert!(matches!(
            feedback.feedback(None, None),
            Some(SendFeedback::Unavailable {
                attempted: false,
                ..
            })
        ));
        assert_eq!(session.identities().len(), 2);
        let body = format!("Still writing\n\n{signature}");
        session.set_body_from_user(body.clone());
        session.flush().unwrap();

        let mut reopened = DraftSession::open_folder(&folder, account.clone()).unwrap();
        reopened.mark_seen();
        assert_eq!(reopened.snapshot().send_block, None);
        assert_eq!(reopened.identities().len(), 2);
        assert!(
            reopened
                .identities()
                .iter()
                .all(|identity| { identity.name.is_empty() && identity.signature.is_none() })
        );
        assert!(reopened.set_from_user("primary@example.com").is_err());
        assert_eq!(reopened.fields().from, "Studio <alias@example.com>");
        assert_eq!(reopened.body(), body);
        assert_eq!(reopened.managed_signature(), Some(signature));

        fs::write(&config, valid).unwrap();
        assert!(reopened.set_from_user("primary@example.com").unwrap());
        assert_eq!(reopened.fields().from, "Primary <primary@example.com>");
        assert_eq!(reopened.body(), "Still writing\n\n-- \nPrimary team\n");
        assert!(feedback.update_account_config(&mut reopened, 0, read()));
        assert!(feedback.readiness.is_none());
    }

    #[test]
    fn the_quoted_original_is_the_stored_quote() {
        let Some(root) = fell_core::test_support::in_isolated_process() else {
            return;
        };
        let (_temp, mut session) = plain_session("quote", "body\n");
        assert_eq!(super::stored_quote(&session.snapshot()), None);
        session.set_quote(Some("  \n".into()));
        assert_eq!(super::stored_quote(&session.snapshot()), None);
        session.set_quote(Some("<p>Original</p>".into()));
        assert_eq!(
            super::stored_quote(&session.snapshot()),
            Some("<p>Original</p>")
        );

        let (hub, id, _) =
            super::open_demo(root.join("demo"), super::ThemeKind::Dark).expect("demo draft");
        let demo = hub.with_session(&id, |session| session.snapshot()).unwrap();
        assert_eq!(super::stored_quote(&demo), Some(super::demo_quote()));
    }

    #[test]
    fn the_quoted_original_cannot_load_a_draft_workspace_image() {
        let (_root, folder, hub) = compose_review_fixture("Reply\n");
        let path = folder.join("chart.png");
        std::fs::write(&path, crate::png::chart_png()).unwrap();
        let path = path.canonicalize().unwrap();
        hub.with_session("draft", |session| {
            session.set_quote(Some(
                r#"<img src="chart.png" alt="Quote illustration">"#.into(),
            ));
        });
        let mut app = gpui::TestAppContext::single();
        let (view, cx) =
            app.add_window_view(|_, cx| super::ComposeView::new(hub, "draft", folder, cx));
        view.update(cx, |view, cx| {
            view.quote_open = true;
            cx.notify();
        });
        cx.run_until_parked();
        view.update(cx, |view, _| assert!(view.quote_height.get() > 0.));
        assert!(
            !super::preview_cache()
                .lock()
                .unwrap()
                .entries
                .contains_key(&path)
        );
    }

    #[test]
    fn the_quote_eases_open_and_shut_and_reverses_from_where_it_is() {
        use std::time::{Duration, Instant};
        let (_root, folder, hub) = compose_review_fixture("Reply\n");
        hub.with_session("draft", |session| {
            session.set_quote(Some("<p>Original</p>".into()));
        });
        let mut app = gpui::TestAppContext::single();
        let (view, cx) =
            app.add_window_view(|_, cx| super::ComposeView::new(hub, "draft", folder, cx));
        view.update(cx, |view, _| {
            view.motion = super::Motion::new(true);
            view.toggle_quote();
            assert!(view.quote_open);
            // Unmeasured: it holds shut until a frame has laid the quote
            // out; then it starts.
            let held = view.advance_quote_reveal(Instant::now());
            assert_eq!(view.quote_fraction(held), 0.);
            view.quote_height.set(200.);
            let start = view.advance_quote_reveal(Instant::now());
            let reveal = view.quote_reveal.expect("opening eases");
            assert!(!reveal.waiting);
            assert!(view.quote_fraction(start) < 0.05);
            let mid = start + super::motion::SLIDE / 2;
            let part = view.quote_fraction(mid);
            assert!(part > 0.3 && part < 1., "{part}");
            assert!(!reveal.running(start + super::motion::SLIDE + Duration::from_millis(1)));

            // Shut again half way: it starts from where it is drawn.
            view.quote_reveal = Some(super::QuoteReveal {
                transition: super::Transition::new(
                    start - super::motion::SLIDE / 2,
                    super::motion::SLIDE,
                ),
                ..reveal
            });
            let drawn = view.quote_fraction(Instant::now());
            view.quote_drawn.set(drawn);
            view.quote_drawn_opacity.set(drawn);
            view.toggle_quote();
            assert!(!view.quote_open);
            let closing = view.quote_reveal.expect("closing eases");
            assert!(
                (closing.from - drawn).abs() < 0.05,
                "{} vs {drawn}",
                closing.from
            );
            assert_eq!(closing.to, 0.);
            // Leaving, the content fades on the gentler exit curve.
            let at = view.quote_clock.now() + super::motion::FADE / 2;
            assert!(closing.opacity(at) > closing.fraction(at));
            // Reopening part way through the close starts both the height
            // and the opacity from what is drawn: no dip.
            view.quote_drawn.set(closing.fraction(at));
            view.quote_drawn_opacity.set(closing.opacity(at));
            view.toggle_quote();
            let reopening = view.quote_reveal.expect("reopening eases");
            let begun = view.quote_clock.now();
            assert!((reopening.opacity(begun) - closing.opacity(at)).abs() < 0.02);
            assert!((reopening.fraction(begun) - closing.fraction(at)).abs() < 0.02);
            view.toggle_quote();

            // Reduced motion: the panel is simply open or shut.
            view.motion = super::Motion::new(false);
            view.toggle_quote();
            assert!(view.quote_open && view.quote_reveal.is_none());
            assert_eq!(view.quote_fraction(Instant::now()), 1.);
        });
    }

    #[test]
    fn the_cursor_follows_its_line_when_lines_appear_above() {
        let mut editor = Editor::from_body("one\ntwo\nthree\n");
        editor.row = 1;
        editor.col = 2;
        let line = editor.lines[editor.row].clone();
        let mut moved = Editor::from_body("agent\nadded\none\ntwo\nthree\n");
        moved.row = editor.row;
        moved.col = editor.col;
        assert!(moved.follow_line(&line));
        assert_eq!(moved.lines[moved.row], "two");
        // The line is gone, or now appears twice: do not guess.
        let mut gone = Editor::from_body("one\nthree\n");
        gone.row = 1;
        assert!(!gone.follow_line("two"));
        let mut twice = Editor::from_body("two\nx\ntwo\n");
        twice.row = 1;
        assert!(!twice.follow_line("two"));
    }

    /// A stand-in for shaped widths: 8px a character.
    fn eight_px(text: &str) -> f32 {
        text.chars().count() as f32 * 8.0
    }

    fn one_body_edit(body: &str, edited: &str) -> super::Snapshot {
        let mut snap = super::empty_snapshot("d");
        snap.body = body.into();
        snap.text = format!("---\nto: []\n---\n{body}");
        let start = snap.text.find(edited).unwrap();
        snap.hunks = vec![fell_core::compose::HunkView {
            id: 1,
            kind: super::HunkKind::Body,
            start,
            end: start + edited.len(),
            label: String::new(),
            previous: String::new(),
        }];
        snap
    }

    #[test]
    fn the_edit_bar_quotes_plain_words_without_links() {
        assert_eq!(
            super::plain_words(
                "- The **[March plan](https://files.example/plan-v2)** is at https://files.example/x now"
            ),
            "The March plan is at now"
        );
        assert_eq!(
            super::plain_words("![logo](https://a.example/l.png) hi"),
            "logo hi"
        );
        assert_eq!(
            super::plain_words("<https://a.example> and www.b.example"),
            "and"
        );
        let line =
            "The [March plan](https://files.example/plan-v2) is attached, with the lodge booking.";
        let snap = one_body_edit(&format!("Hi Ada,\n\n{line}\n"), line);
        // The ellipsis sits on the last word, and no URL shows.
        assert_eq!(
            super::edit_preview_words(&snap, &snap.hunks[0], 4).as_deref(),
            Some("The March plan is…")
        );
    }

    #[test]
    fn the_edit_bar_is_one_line_and_its_keys_never_go() {
        let line =
            "The [March plan](https://files.example/plan-v2) is attached, with the lodge booking.";
        let mut snap = one_body_edit(&format!("Hi Ada,\n\n{line}\n\nThanks\n"), line);
        let keys = ["]h [h move", "Space a k keep", "Space a x reject"];
        let width = |parts: &[String]| {
            parts.iter().map(|part| eight_px(part)).sum::<f32>()
                + parts.len().saturating_sub(1) as f32 * (eight_px("·") + 16.0)
        };
        let sweep = |snap: &super::Snapshot| {
            let mut seen = Vec::new();
            for room in (100..1400).step_by(10).map(|room| room as f32) {
                let parts = super::hunk_banner_parts(snap, Some(1), room, &eight_px);
                // Whatever is shown fits the row, unless even the two
                // review keys alone do not.
                if parts.len() > 2 {
                    assert!(width(&parts) <= room, "{parts:?} in {room}");
                }
                // The keep and reject keys always show, whole and last.
                assert_eq!(&parts[parts.len() - 2..], &keys[1..], "{parts:?}");
                for part in &parts {
                    assert!(!part.contains("https://") && !part.contains("]("), "{part}");
                }
                seen.push(parts);
            }
            seen
        };
        // One edit: nothing to move between, so no move keys.
        let seen = sweep(&snap);
        assert!(
            seen.iter()
                .all(|parts| !parts.contains(&keys[0].to_string()))
        );
        assert_eq!(
            seen.last().unwrap(),
            &vec![
                "agent edit \u{201c}The March plan is attached\u{2026}\u{201d}".to_string(),
                "1 of 1".into(),
                keys[1].into(),
                keys[2].into(),
            ]
        );
        // Narrower windows shorten the words first, then drop them.
        assert!(
            seen.iter()
                .any(|parts| parts[0] == "agent edit \u{201c}The\u{2026}\u{201d}")
        );
        assert!(seen.iter().any(|parts| parts[0] == "agent edit"));
        // The count goes before the name does.
        assert!(
            seen.iter()
                .any(|parts| parts == &["agent edit", keys[1], keys[2]])
        );
        assert!(seen.iter().all(|parts| parts[0] != "1 of 1"));
        // Two edits: the move keys show, and go only after every word.
        let thanks = snap.text.find("Thanks").unwrap();
        snap.hunks.push(fell_core::compose::HunkView {
            id: 2,
            kind: super::HunkKind::Body,
            start: thanks,
            end: thanks + "Thanks".len(),
            label: String::new(),
            previous: String::new(),
        });
        let seen = sweep(&snap);
        assert!(seen.iter().any(|parts| *parts == keys));
        assert_eq!(
            seen.last().unwrap()[1..],
            ["1 of 2", keys[0], keys[1], keys[2]]
        );
        for parts in &seen {
            if !parts.contains(&keys[0].to_string()) {
                assert!(!parts[0].starts_with("agent edit"), "{parts:?}");
            }
        }
    }

    #[test]
    fn the_status_line_does_not_quote_an_edit_the_bar_shows() {
        let line = "The [March plan](https://files.example/plan-v2) is attached.";
        let snap = one_body_edit(&format!("{line}\n"), line);
        assert_eq!(super::edit_name(&snap.hunks[0]), "the edit");
    }

    #[test]
    fn a_long_status_is_cut_at_a_word() {
        let status = "the agent changed the subject · u undo";
        assert_eq!(super::fit_words(status, 1000.0, &eight_px), status);
        // Never mid-word, never ending on a dot.
        let cut = super::fit_words(
            status,
            eight_px("the agent changed the subject ·…"),
            &eight_px,
        );
        assert_eq!(cut, "the agent changed the subject…");
        let cut = super::fit_words(status, eight_px("the agent chang"), &eight_px);
        assert_eq!(cut, "the agent…");
        assert!(eight_px(&cut) <= eight_px("the agent chang"));
        // A word already cut keeps its one ellipsis.
        let quoted = "kept \u{201c}The plan is\u{2026}\u{201d} · u undo";
        let cut = super::fit_words(
            quoted,
            eight_px("kept \u{201c}The plan is\u{2026}\u{201d} ·"),
            &eight_px,
        );
        assert_eq!(cut, "kept \u{201c}The plan is\u{2026}\u{201d}");
    }

    #[test]
    fn a_struck_line_ends_at_its_last_word() {
        let text =
            "The [March plan](https://files.example/plan) is attached, with the lodge booking";
        let lines = super::break_lines(text, 48.0 * 8.0, &eight_px);
        assert_eq!(lines.join(" "), text);
        for line in &lines {
            assert_eq!(line.trim(), line);
            assert!(eight_px(line) <= 48.0 * 8.0);
        }
        // A word wider than the line breaks inside itself.
        let lines = super::break_lines(
            "see https://files.example/a-very-long-path ok",
            10.0 * 8.0,
            &eight_px,
        );
        assert!(lines.iter().all(|line| eight_px(line) <= 80.0), "{lines:?}");
        assert_eq!(
            lines.concat().replace(' ', ""),
            "seehttps://files.example/a-very-long-pathok"
        );
    }
}
