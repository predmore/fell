//! Server actions waiting to be sent: the durable write-back outbox.
//!
//! Archive, move, delete to Trash, and spam change the local store at once.
//! When the account has `write_back = true` in `account.toml`, the same
//! [`WriteTx`] also writes one outbox row per server copy the change moved
//! (from `message_copies`), so the window stays instant and a queued action
//! survives a restart. The
//! sync thread replays the rows on its own `SELECT` session
//! ([`crate::AccountConfig::replay_outbox`]); the read-only sync session
//! never sends a write.
//!
//! A row names its copy by mailbox, UIDVALIDITY, and UID. The UIDVALIDITY is
//! checked after `SELECT`: a mailbox the server reset is a different set of
//! messages, so the row is dropped and never applied to another message.
//! A row whose copy is not on the server yet (the thread was moved again
//! before the first move was sent) has no UID; replay finds it in
//! `message_copies` once the earlier move, or a sync pass, has recorded it.
//! Rows for one message replay in the order they were queued.
//!
//! Undo of an action removes its rows that were not sent. Rows the server
//! already applied stay, and undo queues the reverse move for each. A row
//! sent but not yet settled (its reply was lost, or the copy it placed is
//! still being looked for) stays too, and undo queues a reverse that
//! follows it: once the row is done, the reverse moves the copy it placed
//! back. If the server refuses the row, it never moved the message, and
//! both rows are retired without a notice.
//!
//! Moves go out only as `UID MOVE` (RFC 6851). A server without MOVE keeps
//! the move in Fell. A permanent delete queues known Trash UIDs, including
//! those confirmed by a move that was pending at purge. Each UID is expunged
//! individually on servers that advertise UIDPLUS.
//!
//! Turning write-back off starts a new generation, and rows not sent yet
//! are retired. Earlier writes cannot resume, even when write-back is turned
//! on again. A Trash expunge that may have marked a UID `\Deleted` becomes
//! cleanup that can only remove that flag.
//!
//! Label, read, and star edits share the queue. Read and star keep one pending value per copy
//! and flag.
//!
//! [`WriteTx`]: crate::store::WriteTx

use rusqlite::{Connection, OptionalExtension, params};

use crate::account::AccountId;
use crate::folders::{FolderRole, FolderRoles, RoleSource};
use crate::store::Store;
use crate::{Error, Result};

pub(crate) mod drafts;
pub(crate) mod endpoint;
pub(crate) mod flags;
pub(crate) mod labels;

const OUTBOX_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS write_back_accounts (
    account_id TEXT PRIMARY KEY,
    enabled INTEGER NOT NULL,
    -- Bumped each time write-back is turned off; see the module doc.
    generation INTEGER NOT NULL DEFAULT 0,
    -- 1 once the user was told the corresponding capability is missing.
    move_missing INTEGER NOT NULL DEFAULT 0,
    uidplus_missing INTEGER NOT NULL DEFAULT 0,
    draft_uid_expunge_missing INTEGER NOT NULL DEFAULT 0,
    -- NULL until a sync or write session has observed the capability.
    uidplus INTEGER,
    interrupted_through INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS server_outbox (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    state TEXT NOT NULL,
    -- The local action undo reverses; agent label actions use negative IDs.
    -- NULL for undo's own writes.
    action_id INTEGER,
    -- The stored row this server copy backs.
    message_id TEXT NOT NULL,
    -- The original copy's stable Message-ID, even after its UID disappears.
    source_message_id TEXT,
    -- A failed MOVE put this copy's source folder back in the local row.
    source_restored INTEGER NOT NULL DEFAULT 0,
    source_folder TEXT NOT NULL,
    -- Raw (modified UTF-7) mailbox name. NULL: found at replay.
    source_mailbox TEXT,
    -- Both NULL: a dependent move resolves them from its verified predecessor.
    uidvalidity INTEGER,
    uid INTEGER,
    target_folder TEXT NOT NULL,
    -- Raw name. NULL: found in the server's LIST at replay.
    target_mailbox TEXT,
    -- Where the server put the message (COPYUID), once known.
    placed_uidvalidity INTEGER,
    placed_uid INTEGER,
    attempts INTEGER NOT NULL DEFAULT 0,
    retry_unix INTEGER NOT NULL DEFAULT 0,
    error TEXT NOT NULL DEFAULT '',
    notice_reason TEXT,
    created_unix INTEGER NOT NULL,
    settled_unix INTEGER,
    -- write_back_accounts.generation when the row was queued.
    generation INTEGER NOT NULL DEFAULT 0,
    -- 1 once the write for this row may have reached the server.
    sent INTEGER NOT NULL DEFAULT 0,
    -- The target's UIDVALIDITY and UIDNEXT just before the write.
    -- 0 when unknown.
    target_uidvalidity INTEGER NOT NULL DEFAULT 0,
    target_uidnext INTEGER NOT NULL DEFAULT 0,
    -- Recovery bound used by older versions. Only the migration reads it.
    move_recovery_end INTEGER,
    -- This placement came from a server response for this exact MOVE.
    move_placement_verified INTEGER NOT NULL DEFAULT 0,
    -- Purge requested while this move into Trash was still pending.
    trash_purge_action_id INTEGER,
    -- The purge permitted a later expunge when the move placed the copy.
    trash_purge_expunge INTEGER NOT NULL DEFAULT 1,
    -- Undo's reverse of a row that was sent but not settled: that row's
    -- id. The reverse moves the copy that row places. 0 otherwise.
    reverses INTEGER NOT NULL DEFAULT 0,
    -- A later move queued before the copy from this move was placed.
    follows_move INTEGER,
    flag_value INTEGER,
    flag_modseq BLOB,
    -- Known value of the targeted flag at flag_modseq, or of \\Deleted
    -- before a Trash STORE (NULL if an older build never checked).
    flag_base INTEGER,
    -- An earlier flag write may have reached the server. Recover its result
    -- before replaying the replacement, without sending the old value again.
    flag_superseded INTEGER NOT NULL DEFAULT 0,
    -- Extra copies bound from an early keyword edit replay with that edit.
    keyword_parent INTEGER,
    append_mime BLOB,
    draft_id TEXT,
    draft_digest BLOB,
    append_checks INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_server_outbox_state ON server_outbox(account_id, state, id);
CREATE INDEX IF NOT EXISTS idx_server_outbox_action ON server_outbox(action_id);
CREATE INDEX IF NOT EXISTS idx_server_outbox_message ON server_outbox(account_id, message_id, id);
";

/// Columns added after the tables first shipped on a branch build.
const ADDED_COLUMNS: &[(&str, &str, &str)] = &[
    ("server_outbox", "notice_subject", "TEXT"),
    (
        "server_outbox",
        "notice_dismissed",
        "INTEGER NOT NULL DEFAULT 0",
    ),
    ("server_outbox", "source_message_id", "TEXT"),
    (
        "server_outbox",
        "source_restored",
        "INTEGER NOT NULL DEFAULT 0",
    ),
    ("server_outbox", "follows_move", "INTEGER"),
    ("server_outbox", "keyword_parent", "INTEGER"),
    ("server_outbox", "held_endpoint", "TEXT"),
    ("server_outbox", "held_server", "TEXT"),
    ("server_outbox", "held_from", "TEXT"),
    ("server_outbox", "held_source_epoch", "INTEGER"),
    ("server_outbox", "held_target_epoch", "INTEGER"),
    ("server_outbox", "target_role", "TEXT"),
    (
        "write_back_accounts",
        "generation",
        "INTEGER NOT NULL DEFAULT 0",
    ),
    (
        "write_back_accounts",
        "move_missing",
        "INTEGER NOT NULL DEFAULT 0",
    ),
    (
        "write_back_accounts",
        "uidplus_missing",
        "INTEGER NOT NULL DEFAULT 0",
    ),
    ("server_outbox", "notice_reason", "TEXT"),
    (
        "write_back_accounts",
        "interrupted_through",
        "INTEGER NOT NULL DEFAULT 0",
    ),
    (
        "write_back_accounts",
        "draft_uid_expunge_missing",
        "INTEGER NOT NULL DEFAULT 0",
    ),
    ("write_back_accounts", "uidplus", "INTEGER"),
    ("server_outbox", "generation", "INTEGER NOT NULL DEFAULT 0"),
    ("server_outbox", "sent", "INTEGER NOT NULL DEFAULT 0"),
    (
        "server_outbox",
        "target_uidvalidity",
        "INTEGER NOT NULL DEFAULT 0",
    ),
    (
        "server_outbox",
        "target_uidnext",
        "INTEGER NOT NULL DEFAULT 0",
    ),
    ("server_outbox", "move_recovery_end", "INTEGER"),
    (
        "server_outbox",
        "move_placement_verified",
        "INTEGER NOT NULL DEFAULT 0",
    ),
    ("server_outbox", "trash_purge_action_id", "INTEGER"),
    (
        "server_outbox",
        "trash_purge_expunge",
        "INTEGER NOT NULL DEFAULT 1",
    ),
    ("server_outbox", "reverses", "INTEGER NOT NULL DEFAULT 0"),
    ("server_outbox", "flag_value", "INTEGER"),
    ("server_outbox", "flag_modseq", "BLOB"),
    ("server_outbox", "flag_base", "INTEGER"),
    ("server_outbox", "append_mime", "BLOB"),
    ("server_outbox", "draft_id", "TEXT"),
    ("server_outbox", "draft_digest", "BLOB"),
    ("server_draft_copies", "message_id", "TEXT"),
    (
        "server_outbox",
        "append_checks",
        "INTEGER NOT NULL DEFAULT 0",
    ),
    (
        "server_outbox",
        "flag_superseded",
        "INTEGER NOT NULL DEFAULT 0",
    ),
];

/// Sent and dropped rows are kept this long, so undo can still reverse a
/// move the server applied.
const KEEP_SETTLED_SECS: i64 = 30 * 24 * 60 * 60;

/// What an outbox row asks the server to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxKind {
    /// Move one copy from `source` to `target` (archive, move, delete to
    /// Trash, spam, and not spam).
    Move,
    /// Permanently delete one recorded Trash copy.
    Expunge,
    /// Clear the Deleted flag of a canceled Trash expunge.
    UnflagTrash,
    AppendSent,
    AppendDraft,
    DeleteDraft,
    Seen,
    Flagged,
    Keyword,
    BridgeLabel,
}

impl OutboxKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Move => "move",
            Self::Expunge => "expunge",
            Self::UnflagTrash => "unflag_trash",
            Self::AppendSent => "append_sent",
            Self::AppendDraft => "append_draft",
            Self::DeleteDraft => "delete_draft",
            Self::Seen => "seen",
            Self::Flagged => "flagged",
            Self::Keyword => "keyword",
            Self::BridgeLabel => "bridge_label",
        }
    }

    fn parse(raw: &str) -> Result<Self> {
        match raw {
            "move" => Ok(Self::Move),
            "expunge" => Ok(Self::Expunge),
            "unflag_trash" => Ok(Self::UnflagTrash),
            "append_sent" => Ok(Self::AppendSent),
            "append_draft" => Ok(Self::AppendDraft),
            "delete_draft" => Ok(Self::DeleteDraft),
            "seen" => Ok(Self::Seen),
            "flagged" => Ok(Self::Flagged),
            "keyword" => Ok(Self::Keyword),
            "bridge_label" => Ok(Self::BridgeLabel),
            other => Err(Error::Action(format!("unknown outbox action {other}"))),
        }
    }

    pub(crate) fn is_append(self) -> bool {
        matches!(self, Self::AppendSent | Self::AppendDraft)
    }

    pub(crate) fn flag_name(self) -> Option<&'static str> {
        match self {
            Self::Move
            | Self::Expunge
            | Self::UnflagTrash
            | Self::AppendSent
            | Self::AppendDraft
            | Self::DeleteDraft
            | Self::Keyword
            | Self::BridgeLabel => None,
            Self::Seen => Some("\\Seen"),
            Self::Flagged => Some("\\Flagged"),
        }
    }
}

/// Where an outbox row is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxState {
    /// Not sent yet, or sent and to be retried.
    Pending,
    /// The server applied it.
    Done,
    /// Never applied: see `error`.
    Dropped,
    /// A server copy Fell left in place. Reported once, then Dropped.
    Abandoned,
    /// The IMAP endpoint changed. Keep the write and its original UID context.
    Held,
}

impl OutboxState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Done => "done",
            Self::Dropped => "dropped",
            Self::Abandoned => "abandoned",
            Self::Held => "held",
        }
    }

    fn parse(raw: &str) -> Result<Self> {
        match raw {
            "pending" => Ok(Self::Pending),
            // An earlier build's half-done copy; `ensure_schema` renames it.
            "copied" => Ok(Self::Abandoned),
            "done" => Ok(Self::Done),
            "dropped" => Ok(Self::Dropped),
            "abandoned" => Ok(Self::Abandoned),
            "held" => Ok(Self::Held),
            other => Err(Error::Action(format!("unknown outbox state {other}"))),
        }
    }
}

/// One server copy an action affects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxEntry {
    pub id: i64,
    pub kind: OutboxKind,
    pub state: OutboxState,
    pub action_id: Option<i64>,
    pub message_id: String,
    pub(crate) source_message_id: Option<String>,
    pub source_folder: String,
    pub source_mailbox: Option<String>,
    pub uidvalidity: Option<u32>,
    pub uid: Option<u32>,
    pub target_folder: String,
    pub target_mailbox: Option<String>,
    pub(crate) target_role: Option<FolderRole>,
    pub placed_uidvalidity: Option<u32>,
    pub placed_uid: Option<u32>,
    pub attempts: u32,
    pub retry_unix: i64,
    pub error: String,
    /// The write-back generation the row was queued in.
    pub generation: i64,
    /// The write for this row may have reached the server.
    pub sent: bool,
    /// The destination's UID state before sending the write.
    pub(crate) target_bound: Option<Bound>,
    pub(crate) move_placement_verified: bool,
    pub(crate) follows_move: Option<i64>,
    /// Undo's reverse of the row with this id, which was sent but not yet
    /// settled: this row moves the copy that one places.
    pub reverses: Option<i64>,
    /// Desired presence of the flag or label.
    pub flag_value: Option<bool>,
    pub(crate) flag_modseq: Option<u64>,
    pub(crate) flag_base: Option<bool>,
    pub(crate) trash_purge_action_id: Option<i64>,
}

impl OutboxEntry {
    pub(crate) fn owns_trash_mark(&self) -> bool {
        matches!(self.kind, OutboxKind::Expunge | OutboxKind::UnflagTrash)
            && self.sent
            && self.flag_base == Some(false)
    }
}

/// What one replay pass did ([`crate::AccountConfig::replay_outbox`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplayReport {
    /// Rows the server applied.
    pub sent: usize,
    /// Rows still queued: refused for now, waiting on an earlier row, or
    /// not due yet.
    pub waiting: usize,
    /// Rows given up on and what is known about their server copies.
    pub dropped: Vec<DroppedWrite>,
    /// A previous flag write reached the retry limit without confirmation.
    /// The newer edit still waits for that confirmation.
    pub flag_recovery_delayed: bool,
    /// An APPEND failed and the Sent copy is still queued.
    pub sent_append_delayed: bool,
    /// A draft's upload first failed and is still queued.
    pub draft_append_delayed: bool,
    /// A draft upload that had been delayed is now confirmed.
    pub draft_append_recovered: bool,
    /// A draft APPEND was confirmed or a conflict marker was committed.
    pub draft_copy_placed: bool,
    /// Replay applied a conflicting server value to the local store.
    pub flags_changed: bool,
    /// The connection failed part way; the rest waits for the next pass.
    pub interrupted: Option<String>,
}

/// A write that replay gave up on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DroppedWrite {
    pub kind: OutboxKind,
    pub source_folder: String,
    pub target_folder: String,
    pub reason: DropReason,
}

pub use endpoint::HeldResend;

/// A server MOVE outcome that still needs to be shown to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnconfirmedServerMove {
    pub id: i64,
    pub subject: Option<String>,
    pub source_folder: String,
    pub target_folder: String,
    pub reason: DropReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    /// The source mailbox's UIDVALIDITY changed: its UIDs name other
    /// messages now, so the move is never applied.
    FolderReset,
    /// The server kept refusing the move.
    Refused,
    /// Another client changed the same flag after the local action.
    FlagConflict,
    /// The result of a Sent APPEND could not be verified.
    UnconfirmedAppend,
    /// The destination copy of a possibly applied MOVE could not be verified.
    UnconfirmedMove,
    /// The MOVE could not be verified, but the source copy was restored in Fell.
    MoveRestored,
    /// The MOVE could not be verified and the original UID is gone.
    MoveSourceGone,
    /// Sync could not identify a unique copy to move back for undo.
    UnconfirmedReverse,
    /// The server cannot replace individual copies in Drafts.
    DraftAppendUnavailable,
    /// The previous Drafts copy could not be removed.
    DraftCleanup,
    /// Both the Fell draft and another client's revision survived a replacement.
    DraftConflict,
    /// The folder, or the message in it, never turned up on the server.
    NotFound,
    /// The server has no MOVE. Fell does not copy and expunge instead, so
    /// the change stays in Fell.
    NoMove,
    /// The server has no UIDPLUS, so permanent deletion stays in Fell.
    NoUidPlus,
    /// A permanent delete stayed local and the server copy was kept.
    ServerCopyKept,
    /// A move into Trash may have placed a copy that Fell could not verify.
    TrashCopyUnconfirmed,
    /// Fell could not clear a delete mark it may have set.
    TrashMarkNotCleared,
    /// An earlier build copied the message to the target on a server
    /// without MOVE and never expunged the source copy. Fell leaves it.
    Abandoned,
}

// Stored codes must stay stable across releases. Keeping the mapping here
// also keeps IMAP response text out of persistent user-facing notices.
impl DropReason {
    const CODES: &[(Self, &str)] = &[
        (Self::FolderReset, "folder-reset"),
        (Self::Refused, "refused"),
        (Self::FlagConflict, "flag-conflict"),
        (Self::UnconfirmedAppend, "append-unconfirmed"),
        (Self::UnconfirmedMove, "move-unconfirmed"),
        (Self::MoveRestored, "move-restored"),
        (Self::MoveSourceGone, "move-source-gone"),
        (Self::UnconfirmedReverse, "reverse-unconfirmed"),
        (Self::DraftCleanup, "draft-copy-kept"),
        (Self::DraftConflict, "draft-conflict"),
        (Self::DraftAppendUnavailable, "draft-append-unavailable"),
        (Self::NotFound, "copy-not-found"),
        (Self::NoMove, "move-unavailable"),
        (Self::NoUidPlus, "expunge-unavailable"),
        (Self::ServerCopyKept, "server-copy-kept"),
        (Self::TrashCopyUnconfirmed, "trash-copy-unconfirmed"),
        (Self::TrashMarkNotCleared, "trash-mark-not-cleared"),
        (Self::Abandoned, "abandoned"),
    ];

    pub(crate) fn code(self) -> &'static str {
        Self::CODES
            .iter()
            .find(|(reason, _)| *reason == self)
            .unwrap()
            .1
    }

    fn notice_code(self) -> Option<&'static str> {
        // report_for_status already reports these capability limits once.
        (!matches!(
            self,
            Self::NoMove | Self::NoUidPlus | Self::DraftAppendUnavailable
        ))
        .then(|| self.code())
    }

    fn from_code(code: &str) -> Self {
        Self::CODES
            .iter()
            .find(|(_, name)| *name == code)
            .map_or(Self::Refused, |(reason, _)| *reason)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WriteBackStatus {
    pub retrying: usize,
    /// Retained outcomes with their outbox IDs, newest first.
    pub notices: Vec<(i64, DroppedWrite)>,
}

const ENTRY_COLS: &str = "id, kind, state, action_id, message_id, source_folder, source_mailbox,
    uidvalidity, uid, target_folder, target_mailbox, placed_uidvalidity, placed_uid,
    attempts, retry_unix, error, generation, sent, reverses,
    flag_value, flag_modseq, flag_base, target_uidvalidity, target_uidnext, move_placement_verified,
    trash_purge_action_id, target_role, source_message_id, follows_move";

impl Store {
    /// Turn write-back on or off for the account (`write_back` in
    /// `account.toml`). Off is the default.
    ///
    /// Turning it off starts a new generation and cancels pending writes.
    /// A Trash expunge that may have marked its UID is kept for flag cleanup.
    pub fn set_write_back(&self, account_id: &AccountId, enabled: bool) -> Result<()> {
        let tx = crate::store::immediate_transaction(self.connection())?;
        ensure_schema(&tx)?;
        set_write_back_on(&tx, account_id, enabled)?;
        tx.commit()
    }

    /// Whether local moves and flags are queued for the server on this account.
    pub fn write_back(&self, account_id: &AccountId) -> Result<bool> {
        let tx = crate::store::immediate_transaction(self.connection())?;
        ensure_schema(&tx)?;
        let enabled = enabled(&tx, account_id)?;
        tx.commit()?;
        Ok(enabled)
    }

    /// Whether write-back can schedule a permanent delete in confirmed Trash.
    /// A server that has not yet advertised its capabilities is eligible.
    pub fn trash_expunge_available(&self, account: &AccountId) -> Result<bool> {
        Ok(trash_expunge_enabled(self.connection(), account)?
            && confirmed_trash(self.connection(), account)?.is_some())
    }

    /// Every outbox row on the account, oldest first.
    pub fn outbox(&self, account_id: &AccountId) -> Result<Vec<OutboxEntry>> {
        let tx = crate::store::immediate_transaction(self.connection())?;
        ensure_schema(&tx)?;
        let entries = select_entries(
            &tx,
            &format!("SELECT {ENTRY_COLS} FROM server_outbox WHERE account_id = ?1 ORDER BY id"),
            account_id,
        )?;
        tx.commit()?;
        Ok(entries)
    }

    /// Write-back failures visible to the window, without raw server text.
    pub fn write_back_status(
        &self,
        account: &AccountId,
        append_sent: bool,
    ) -> Result<WriteBackStatus> {
        let conn = self.connection();
        let retrying = conn.query_row(
            "SELECT count(*)
             FROM server_outbox AS pending
             JOIN write_back_accounts AS wb ON wb.account_id = pending.account_id
             WHERE pending.account_id = ?1 AND pending.state = 'pending'
               AND (?2 OR pending.kind != 'append_sent')
               AND (kind = 'unflag_trash' OR (wb.enabled AND pending.generation = wb.generation))
               AND (pending.error != '' OR pending.id <= wb.interrupted_through)",
            params![account.as_str(), append_sent],
            |row| row.get::<_, i64>(0).map(|count| count as usize),
        )?;
        let mut notices = conn.prepare_cached(
            "SELECT id, kind, source_folder, target_folder, notice_reason FROM server_outbox
             WHERE account_id = ?1 AND notice_reason IS NOT NULL
             ORDER BY settled_unix DESC, id DESC",
        )?;
        let mut rows = notices.query([account.as_str()])?;
        let mut notices = Vec::new();
        while let Some(row) = rows.next()? {
            let reason = DropReason::from_code(&row.get::<_, String>(4)?);
            let mut kind = OutboxKind::parse(&row.get::<_, String>(1)?)?;
            if kind == OutboxKind::UnflagTrash
                || matches!(
                    reason,
                    DropReason::TrashCopyUnconfirmed | DropReason::ServerCopyKept
                )
            {
                kind = OutboxKind::Expunge;
            }
            notices.push((
                row.get(0)?,
                DroppedWrite {
                    kind,
                    source_folder: row.get(2)?,
                    target_folder: row.get(3)?,
                    reason,
                },
            ));
        }
        Ok(WriteBackStatus { retrying, notices })
    }

    pub fn acknowledge_write_back(&self, account: &AccountId, ids: &[i64]) -> Result<()> {
        let tx = crate::store::immediate_transaction(self.connection())?;
        {
            let mut clear = tx.prepare_cached(
                "UPDATE server_outbox SET notice_reason = NULL
                 WHERE account_id = ?1 AND id = ?2 AND notice_reason IS NOT NULL",
            )?;
            for id in ids {
                clear.execute(params![account.as_str(), id])?;
            }
        }
        tx.commit()
    }

    /// Unacknowledged MOVE outcomes, oldest first.
    pub fn unconfirmed_server_moves(
        &self,
        account: &AccountId,
    ) -> Result<Vec<UnconfirmedServerMove>> {
        let mut query = self.connection().prepare_cached(
            "SELECT o.id, COALESCE(o.notice_subject, m.subject), o.source_folder, o.target_folder,
                    o.error = ?2
             FROM server_outbox o LEFT JOIN messages m USING (account_id, message_id)
             WHERE o.account_id = ?1 AND o.state = 'dropped' AND o.kind = 'move'
               AND o.error IN (?2, ?3) AND NOT o.notice_dismissed
             ORDER BY o.id",
        )?;
        let rows = query.query_map(
            params![
                account.as_str(),
                UNCONFIRMED_SERVER_UNDO,
                UNCONFIRMED_FOLLOW_ON
            ],
            |row| {
                Ok(UnconfirmedServerMove {
                    id: row.get(0)?,
                    subject: row.get(1)?,
                    source_folder: row.get(2)?,
                    target_folder: row.get(3)?,
                    reason: if row.get::<_, bool>(4)? {
                        DropReason::UnconfirmedReverse
                    } else {
                        DropReason::UnconfirmedMove
                    },
                })
            },
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn dismiss_unconfirmed_server_move(&self, account: &AccountId, id: i64) -> Result<()> {
        self.connection().execute(
            "UPDATE server_outbox SET notice_dismissed = 1
             WHERE account_id = ?1 AND id = ?2 AND state = 'dropped' AND kind = 'move'
               AND error IN (?3, ?4)",
            params![
                account.as_str(),
                id,
                UNCONFIRMED_SERVER_UNDO,
                UNCONFIRMED_FOLLOW_ON
            ],
        )?;
        Ok(())
    }

    pub fn outbox_state(&self, account_id: &AccountId, id: i64) -> Result<Option<OutboxState>> {
        self.connection()
            .prepare_cached("SELECT state FROM server_outbox WHERE account_id = ?1 AND id = ?2")?
            .query_row(params![account_id.as_str(), id], |row| {
                row.get::<_, String>(0)
            })
            .optional()?
            .as_deref()
            .map(OutboxState::parse)
            .transpose()
    }
}

pub(crate) fn record_replay_interruption(
    store: &Store,
    account: &AccountId,
    saved_generation: i64,
    through: i64,
) -> Result<()> {
    store.connection().execute(
        "UPDATE write_back_accounts SET interrupted_through = ?3
         WHERE account_id = ?1 AND generation = ?2 AND interrupted_through != ?3",
        params![account.as_str(), saved_generation, through],
    )?;
    Ok(())
}

const WRITE_BACK_TURNED_OFF: &str = "write-back turned off";

pub(crate) fn set_write_back_on(
    conn: &Connection,
    account_id: &AccountId,
    enabled: bool,
) -> Result<()> {
    let was_on = self::enabled(conn, account_id)?;
    conn.execute(
        "INSERT INTO write_back_accounts (account_id, enabled) VALUES (?1, ?2)
         ON CONFLICT(account_id) DO UPDATE SET enabled = excluded.enabled",
        params![account_id.as_str(), i64::from(enabled)],
    )?;
    if !enabled {
        if was_on {
            conn.execute(
                "UPDATE write_back_accounts SET generation = generation + 1, interrupted_through = 0
                 WHERE account_id = ?1",
                params![account_id.as_str()],
            )?;
        }
        conn.execute(
            "UPDATE server_outbox SET kind = 'unflag_trash', retry_unix = 0
             WHERE account_id = ?1 AND kind = 'expunge' AND state = 'pending' AND sent",
            params![account_id.as_str()],
        )?;
        conn.execute(
            "UPDATE server_outbox
             SET state = 'abandoned', settled_unix = ?2,
                 error = ?3
             WHERE account_id = ?1 AND state = 'pending'
               AND (kind = 'expunge' OR (kind = 'move' AND trash_purge_action_id IS NOT NULL))",
            params![account_id.as_str(), now_unix(), WRITE_BACK_TURNED_OFF],
        )?;
        conn.execute(
            "DELETE FROM server_outbox
             WHERE account_id = ?1 AND state = 'pending' AND kind != 'unflag_trash'",
            params![account_id.as_str()],
        )?;
    }
    Ok(())
}

pub(crate) fn hold_for_endpoint_change(
    conn: &Connection,
    account_id: &AccountId,
    endpoint: Option<&str>,
    server: Option<&str>,
) -> Result<()> {
    conn.execute(
        "UPDATE server_outbox SET state = 'held', held_endpoint = ?2, held_server = ?3,
             held_from = CASE WHEN kind = 'unflag_trash' OR generation = (
                 SELECT generation FROM write_back_accounts WHERE account_id = ?1
             ) THEN state END
         WHERE account_id = ?1 AND (
             state IN ('pending', 'abandoned')
             OR (state = 'dropped' AND kind = 'append_draft' AND append_checks > 0)
         )",
        params![account_id.as_str(), endpoint, server],
    )?;
    conn.execute(
        "UPDATE write_back_accounts SET generation = generation + 1, uidplus = NULL, interrupted_through = 0,
             move_missing = 0, uidplus_missing = 0, draft_uid_expunge_missing = 0
         WHERE account_id = ?1",
        [account_id.as_str()],
    )?;
    Ok(())
}

pub(crate) fn ensure_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(OUTBOX_SCHEMA)?;
    drafts::ensure_schema(conn)?;
    let mut migrate_placements = false;
    for (table, column, definition) in ADDED_COLUMNS {
        let present: Option<i64> = conn
            .query_row(
                &format!("SELECT 1 FROM pragma_table_info('{table}') WHERE name = ?1"),
                params![column],
                |row| row.get(0),
            )
            .optional()?;
        if present.is_none() {
            conn.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN {column} {definition}"
            ))?;
            migrate_placements |= column == &"move_placement_verified";
            if column == &"target_role"
                && crate::store::copies::table_exists(conn, "local_actions")?
            {
                conn.execute_batch(
                    "UPDATE server_outbox SET target_role = 'archive'
                     WHERE kind = 'move' AND action_id IN (
                        SELECT id FROM local_actions WHERE kind = 'archive'
                     );",
                )?;
            }
        }
    }
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_outbox_draft
         ON server_outbox(account_id, draft_id, id) WHERE draft_id IS NOT NULL;
         CREATE INDEX IF NOT EXISTS idx_outbox_followup
         ON server_outbox(follows_move) WHERE follows_move IS NOT NULL;",
    )?;
    conn.execute_batch(
        // A canceled purged move from round 2 still names its original UID.
        "UPDATE server_outbox SET kind = 'move'
         WHERE kind = 'expunge' AND trash_purge_action_id IS NOT NULL;",
    )?;
    if migrate_placements {
        migrate_move_placements(conn)?;
    }
    // Earlier write-back builds left half-done copies when MOVE was absent.
    conn.execute(
        "UPDATE server_outbox
         SET state = 'abandoned', error = 'half-done copy from an earlier build',
             settled_unix = ?1
         WHERE state = 'copied'",
        params![now_unix()],
    )?;
    Ok(())
}

/// Versions that stored the recovery end left it equal to the original
/// UIDNEXT when COPYUID settled a MOVE. A recovery that guessed a placement
/// first had to record a nonempty range. Older rows with no end are unknown.
fn migrate_move_placements(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "UPDATE server_outbox SET move_placement_verified = 1
         WHERE kind = 'move' AND state = 'done' AND placed_uid IS NOT NULL
           AND placed_uidvalidity > 0 AND target_uidnext > 0
           AND move_recovery_end = target_uidnext;
         UPDATE server_outbox AS undo
         SET reverses = coalesce((
             SELECT CASE WHEN count(*) = 1 THEN min(forward.id) END
             FROM server_outbox AS forward
             WHERE forward.id < undo.id AND forward.account_id = undo.account_id
               AND forward.generation = undo.generation AND forward.message_id = undo.message_id
               AND forward.kind = 'move' AND forward.move_placement_verified
               AND forward.target_mailbox = undo.source_mailbox
               AND forward.source_mailbox = undo.target_mailbox
               AND forward.placed_uidvalidity = undo.uidvalidity AND forward.placed_uid = undo.uid
         ), 0)
         WHERE undo.kind = 'move' AND undo.state IN ('pending', 'held')
           AND undo.action_id IS NULL AND undo.reverses = 0 AND undo.follows_move IS NULL
           AND undo.uid IS NOT NULL;",
    )?;
    // A previous build may have queued a purge of a guessed placement.
    // Keep any possible delete-mark cleanup on its old UID and epoch.
    conn.execute(
        "UPDATE server_outbox AS purge
         SET kind = CASE WHEN purge.sent THEN 'unflag_trash' ELSE 'expunge' END,
             -- A held cleanup must still wait for its original endpoint.
             state = CASE WHEN purge.sent THEN purge.state ELSE 'abandoned' END,
             retry_unix = 0, settled_unix = CASE WHEN purge.sent THEN NULL ELSE ?1 END,
             error = 'Trash placement unconfirmed'
         WHERE purge.kind = 'expunge' AND purge.state IN ('pending', 'held')
           AND EXISTS (
               SELECT 1 FROM server_outbox m
               WHERE m.account_id = purge.account_id AND m.kind = 'move'
                 AND m.trash_purge_action_id = purge.action_id AND NOT m.move_placement_verified
                 AND m.target_mailbox = purge.source_mailbox
                 AND m.placed_uidvalidity = purge.uidvalidity AND m.placed_uid = purge.uid
           )",
        params![now_unix()],
    )?;
    Ok(())
}

/// The account's write-back generation: rows from any other are never sent.
pub(crate) fn generation(conn: &Connection, account_id: &AccountId) -> Result<i64> {
    let generation: Option<i64> = conn
        .query_row(
            "SELECT generation FROM write_back_accounts WHERE account_id = ?1",
            params![account_id.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(generation.unwrap_or(0))
}

fn enabled(conn: &Connection, account_id: &AccountId) -> Result<bool> {
    let enabled: Option<i64> = conn
        .query_row(
            "SELECT enabled FROM write_back_accounts WHERE account_id = ?1",
            params![account_id.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(enabled.is_some_and(|value| value != 0))
}

/// Queue the Bcc-free SMTP bytes, even if the local row could not be saved.
pub(crate) fn queue_append(
    conn: &Connection,
    account: &AccountId,
    id: &crate::MessageId,
    folder: &str,
    mime: &[u8],
) -> Result<()> {
    if enabled(conn, account)? {
        conn.execute(
            "INSERT INTO server_outbox
                 (account_id, kind, state, message_id, source_folder, target_folder,
                  created_unix, generation, append_mime)
             SELECT ?1, 'append_sent', 'pending', ?2, '', ?3, ?4, ?5, ?6
             WHERE NOT EXISTS (SELECT 1 FROM server_outbox
                                WHERE account_id = ?1 AND kind = 'append_sent'
                                  AND message_id = ?2 AND generation = ?5)",
            params![
                account.as_str(),
                id.as_str(),
                folder,
                now_unix(),
                generation(conn, account)?,
                mime
            ],
        )?;
    }
    Ok(())
}

pub(crate) struct PendingAppend {
    /// A draft whose recovery budget ran out has no payload to retransmit.
    pub mime: Option<Vec<u8>>,
    /// The exact mailbox used if a command may already have reached it.
    pub sent_to: Option<String>,
    pub validity: u32,
    pub next: u32,
    pub checks: u32,
}

pub(crate) fn pending_append(store: &Store, entry: &OutboxEntry) -> Result<Option<PendingAppend>> {
    Ok(store
        .connection()
        .query_row(
            "SELECT o.append_mime, CASE WHEN o.sent THEN o.target_mailbox END,
                    o.target_uidvalidity, o.target_uidnext, o.append_checks
         FROM server_outbox o JOIN write_back_accounts a USING (account_id)
         WHERE o.id = ?1 AND o.state = 'pending' AND a.enabled
           AND o.generation = a.generation AND o.retry_unix <= ?2",
            params![entry.id, now_unix()],
            |row| {
                Ok(PendingAppend {
                    mime: row.get(0)?,
                    sent_to: row.get(1)?,
                    validity: row.get(2)?,
                    next: row.get(3)?,
                    checks: row.get(4)?,
                })
            },
        )
        .optional()?)
}

pub(crate) fn mark_append_sent(
    store: &Store,
    entry: &OutboxEntry,
    mailbox: &str,
    bound: Bound,
) -> Result<bool> {
    let tx = crate::store::immediate_transaction(store.connection())?;
    let (validity, next) = bound;
    let changed = tx.execute(
        "UPDATE server_outbox
         SET sent = 1, target_mailbox = ?2, target_uidvalidity = ?3, target_uidnext = ?4,
             append_checks = 0
         WHERE id = ?1 AND state = 'pending' AND generation IN
             (SELECT generation FROM write_back_accounts WHERE account_id = server_outbox.account_id AND enabled)
           AND NOT EXISTS (SELECT 1 FROM compose_send s WHERE s.account_id = server_outbox.account_id
                           AND s.draft_id = server_outbox.draft_id AND s.state != 'clear')
           AND (draft_id IS NULL OR EXISTS (SELECT 1 FROM compose_drafts d
                   WHERE d.account_id = server_outbox.account_id AND d.id = server_outbox.draft_id
                     AND d.discarded_action_id IS NULL))",
        params![entry.id, mailbox, validity, next],
    )?;
    tx.commit()?;
    Ok(changed != 0)
}

pub(crate) fn complete_append(store: &Store, entry: &OutboxEntry) -> Result<bool> {
    let tx = crate::store::immediate_transaction(store.connection())?;
    let changed = complete_append_in(&tx, entry)?;
    tx.commit()?;
    Ok(changed)
}

fn complete_append_in(tx: &Connection, entry: &OutboxEntry) -> Result<bool> {
    let changed = tx.execute(
        "UPDATE server_outbox
         SET state = 'done', append_mime = NULL, error = '', settled_unix = ?2
         WHERE id = ?1 AND state = 'pending'",
        params![entry.id, now_unix()],
    )?;
    Ok(changed != 0)
}

/// Queue the server side of moving `messages` from `from` to `to`, in the
/// transaction that made the local change. Does nothing unless write-back
/// is on for the account.
///
/// Each copy of a message recorded in `from` is one row. When the latest
/// move queued for the message goes into `from` and has not reached the
/// server yet, the copy it will place is not recorded there: one more row,
/// with no UID yet, follows that move. It is found once the move is sent.
pub(crate) fn queue_moves(
    conn: &Connection,
    account_id: &AccountId,
    action: &crate::LocalAction,
    messages: &[String],
    from: &str,
    to: &str,
    roles: &FolderRoles,
) -> Result<()> {
    ensure_schema(conn)?;
    if roles.is_view(from) || roles.is_view(to) || !enabled(conn, account_id)? {
        return Ok(());
    }
    let target = raw_name(conn, account_id, roles, to)?;
    let target_role = match action.kind {
        crate::ActionKind::Archive => Some(FolderRole::Archive),
        crate::ActionKind::Delete => Some(FolderRole::Trash),
        crate::ActionKind::Spam | crate::ActionKind::NotSpam => {
            Some(if roles.name(FolderRole::Inbox).eq_ignore_ascii_case(to) {
                FolderRole::Inbox
            } else {
                FolderRole::Junk
            })
        }
        _ => roles.role_of(to),
    };
    let source = raw_name(conn, account_id, roles, from)?;
    let now = now_unix();
    let generation = generation(conn, account_id)?;
    for message_id in messages {
        let mut copies = Vec::new();
        for copy in copies_in(conn, account_id, message_id, from)? {
            // An error here rolls back the local change with it.
            if !claimed(conn, account_id, &copy)? {
                copies.push(copy);
            }
        }
        let follows = match inbound(conn, account_id, generation, message_id)? {
            Some((id, folder, state, placed)) if folder.eq_ignore_ascii_case(from) => match state {
                OutboxState::Pending => Some(id),
                // Sent, but the server did not say where the copy went: a
                // sync pass records it.
                OutboxState::Done if !placed && copies.is_empty() => Some(id),
                _ => None,
            },
            _ => None,
        };
        for (mailbox, uidvalidity, uid) in copies {
            insert(
                conn,
                account_id,
                &NewRow {
                    action_id: Some(action.id),
                    message_id,
                    source_folder: from,
                    source_mailbox: Some(&mailbox),
                    copy: Some((uidvalidity, uid)),
                    target_folder: to,
                    target_mailbox: target.as_deref(),
                    target_role,
                    reverses: None,
                    follows_move: None,
                    source_message_id: None,
                },
                now,
            )?;
        }
        if let Some(previous) = follows {
            insert(
                conn,
                account_id,
                &NewRow {
                    action_id: Some(action.id),
                    message_id,
                    source_folder: from,
                    source_mailbox: source.as_deref(),
                    copy: None,
                    target_folder: to,
                    target_mailbox: target.as_deref(),
                    target_role,
                    reverses: None,
                    follows_move: Some(previous),
                    source_message_id: None,
                },
                now,
            )?;
        }
    }
    Ok(())
}

pub(crate) fn confirmed_trash(
    conn: &Connection,
    account: &AccountId,
) -> Result<Option<(String, String)>> {
    let Some(roles) = crate::store::listed_folder_roles(conn, account)? else {
        return Ok(None);
    };
    Ok(roles
        .get(FolderRole::Trash)
        .filter(|trash| {
            trash.source != RoleSource::Name
                && roles.is(FolderRole::Trash, &trash.name)
                && !roles.is_view(&trash.name)
        })
        .map(|trash| (trash.name.clone(), trash.raw.clone())))
}

fn trash_expunge_enabled(conn: &Connection, account: &AccountId) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT enabled AND COALESCE(uidplus, NOT uidplus_missing)
             FROM write_back_accounts WHERE account_id = ?1",
            params![account.as_str()],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

pub(crate) fn observe_uidplus(
    conn: &Connection,
    account: &AccountId,
    advertised: bool,
    has_uid_expunge: bool,
) -> Result<()> {
    conn.execute(
        "INSERT INTO write_back_accounts (account_id, enabled, uidplus) VALUES (?1, 0, ?2)
         ON CONFLICT(account_id) DO UPDATE SET uidplus = excluded.uidplus,
             uidplus_missing = CASE WHEN excluded.uidplus THEN 0 ELSE uidplus_missing END,
             draft_uid_expunge_missing = CASE WHEN ?3 THEN 0 ELSE draft_uid_expunge_missing END
         WHERE uidplus IS NOT excluded.uidplus OR (?3 AND draft_uid_expunge_missing)",
        params![account.as_str(), advertised, has_uid_expunge],
    )?;
    Ok(())
}

/// Queue concrete Trash copies and record follow-up work for pending moves.
/// Use the purge's new tombstones before it inherits any from earlier actions.
pub(crate) fn queue_expunges(conn: &Connection, account: &AccountId, action_id: i64) -> Result<()> {
    if !enabled(conn, account)? {
        return Ok(());
    }
    let generation = generation(conn, account)?;
    let trash = if trash_expunge_enabled(conn, account)? {
        confirmed_trash(conn, account)?
    } else {
        None
    };
    conn.execute(
        "UPDATE server_outbox AS m SET trash_purge_action_id = ?1, trash_purge_expunge = ?4
         WHERE m.account_id = ?2 AND m.kind = 'move' AND m.state = 'pending'
           AND m.generation = ?3 AND EXISTS (
               SELECT 1 FROM local_folder_tombstones t
               WHERE t.action_id = ?1 AND t.account_id = ?2 AND t.message_id = m.message_id
                 AND t.folder = m.target_folder COLLATE NOCASE
           )",
        params![action_id, account.as_str(), generation, trash.is_some()],
    )?;
    let Some((folder, mailbox)) = trash else {
        return Ok(());
    };
    conn.execute(
        "INSERT INTO server_outbox
             (account_id, kind, state, action_id, message_id, source_folder,
              source_mailbox, uidvalidity, uid, target_folder, created_unix, generation)
         SELECT DISTINCT c.account_id, 'expunge', 'pending', t.action_id, c.message_id, c.folder,
                ?4, c.uidvalidity, c.uid, '', ?6, ?7
         FROM local_folder_tombstones t JOIN message_copies c
           ON c.account_id = t.account_id AND c.message_id = t.message_id
           AND c.folder = t.folder COLLATE NOCASE
         WHERE t.action_id = ?1 AND t.account_id = ?2 AND t.folder = ?3 COLLATE NOCASE
           AND c.mailbox = ?5 AND c.uidvalidity > 0 AND c.uid > 0
         ORDER BY c.message_id, c.uidvalidity, c.uid",
        params![
            action_id,
            account.as_str(),
            folder,
            mailbox,
            crate::imap::escape_mailbox(&mailbox),
            now_unix(),
            generation,
        ],
    )?;
    Ok(())
}

/// Undo of `action_id`, in the undo transaction: rows not sent yet go, and
/// each row of this write-back generation the server applied, or may have,
/// gets its reverse move. Only messages whose snapshots remain are undone.
/// An earlier move of a purged message still runs forward, into server Trash.
/// With write-back off, undo is local.
pub(crate) fn undo_action(conn: &Connection, account_id: &AccountId, action_id: i64) -> Result<()> {
    ensure_schema(conn)?;
    let undoable = "EXISTS (
        SELECT 1 FROM local_action_messages s
        WHERE s.action_id = server_outbox.action_id AND s.message_id = server_outbox.message_id
    )";
    // A sent row stays: its MOVE may have reached the server.
    conn.execute(
        &format!(
            "DELETE FROM server_outbox
             WHERE account_id = ?1 AND action_id = ?2 AND kind = 'move' AND state = 'pending' AND sent = 0
               AND {undoable}"
        ),
        params![account_id.as_str(), action_id],
    )?;
    if !enabled(conn, account_id)? {
        return Ok(());
    }
    let generation = generation(conn, account_id)?;
    // `action_id` and `generation` are integers, so they are safe in the
    // SQL text.
    let applied = select_entries(
        conn,
        &format!(
            "SELECT {ENTRY_COLS} FROM server_outbox
             WHERE account_id = ?1 AND action_id = {action_id} AND kind = 'move'
               AND (state IN ('done', 'pending') OR (state = 'dropped' AND sent = 1
                    AND error != 'half-done copy from an earlier build'))
               AND generation = {generation}
               AND {undoable}
             ORDER BY id"
        ),
        account_id,
    )?;
    let now = now_unix();
    for entry in applied {
        queue_reverse(conn, account_id, &entry, now)?;
    }
    Ok(())
}

/// Undo uses only the server-reported placement of this exact forward row.
fn queue_reverse(
    conn: &Connection,
    account_id: &AccountId,
    entry: &OutboxEntry,
    now: i64,
) -> Result<()> {
    insert(
        conn,
        account_id,
        &NewRow {
            action_id: None,
            message_id: &entry.message_id,
            source_folder: &entry.target_folder,
            source_mailbox: entry.target_mailbox.as_deref(),
            copy: if entry.move_placement_verified {
                entry.placed_uidvalidity.zip(entry.placed_uid)
            } else {
                None
            },
            target_folder: &entry.source_folder,
            target_mailbox: entry.source_mailbox.as_deref(),
            target_role: None,
            reverses: Some(entry.id),
            follows_move: None,
            source_message_id: entry.source_message_id.as_deref(),
        },
        now,
    )
}

struct NewRow<'a> {
    action_id: Option<i64>,
    message_id: &'a str,
    source_folder: &'a str,
    source_mailbox: Option<&'a str>,
    copy: Option<(u32, u32)>,
    target_folder: &'a str,
    target_mailbox: Option<&'a str>,
    target_role: Option<FolderRole>,
    reverses: Option<i64>,
    follows_move: Option<i64>,
    source_message_id: Option<&'a str>,
}

fn insert(conn: &Connection, account_id: &AccountId, row: &NewRow<'_>, now: i64) -> Result<()> {
    let source_message_id = match row.source_mailbox.zip(row.copy) {
        Some((mailbox, (validity, uid))) => {
            move_source_id(conn, account_id, mailbox, validity, uid)?
        }
        None => None,
    };
    conn.execute(
        "INSERT INTO server_outbox
            (account_id, kind, state, action_id, message_id, source_folder, source_mailbox,
             uidvalidity, uid, target_folder, target_mailbox, created_unix, generation,
             reverses, target_role, follows_move, source_message_id)
         VALUES (?1, ?2, 'pending', ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11,
                 (SELECT COALESCE(MAX(generation), 0) FROM write_back_accounts
                  WHERE account_id = ?1),
                 ?12, ?13, ?14, coalesce(?15, (SELECT source_message_id
                    FROM server_outbox WHERE account_id = ?1 AND id = coalesce(?14, ?12))))",
        params![
            account_id.as_str(),
            OutboxKind::Move.as_str(),
            row.action_id,
            row.message_id,
            row.source_folder,
            row.source_mailbox,
            row.copy.map(|(uidvalidity, _)| uidvalidity),
            row.copy.map(|(_, uid)| uid),
            row.target_folder,
            row.target_mailbox,
            now,
            row.reverses.unwrap_or(0),
            row.target_role.map(FolderRole::key),
            row.follows_move,
            row.source_message_id.or(source_message_id.as_deref()),
        ],
    )?;
    Ok(())
}

fn move_source_id(
    conn: &Connection,
    account: &AccountId,
    mailbox: &str,
    validity: u32,
    uid: u32,
) -> Result<Option<String>> {
    Ok(conn
        .prepare_cached(
            "SELECT coalesce(source_message_id, message_id) FROM message_copies
         WHERE account_id = ?1 AND mailbox = ?2 AND uidvalidity = ?3 AND uid = ?4",
        )?
        .query_row(
            params![
                account.as_str(),
                crate::imap::escape_mailbox(mailbox),
                validity,
                uid
            ],
            |row| row.get(0),
        )
        .optional()?)
}

/// The server searches by the original Message-ID. The replay snapshot
/// may predate binding the UID or separating a provisional echo.
pub(crate) fn move_message_id(
    conn: &Connection,
    account: &AccountId,
    entry: &OutboxEntry,
) -> Result<String> {
    Ok(conn
        .prepare_cached(
            "SELECT coalesce(source_message_id, message_id) FROM server_outbox
         WHERE account_id = ?1 AND id = ?2 AND kind = 'move'",
        )?
        .query_row(params![account.as_str(), entry.id], |row| row.get(0))
        .optional()?
        .or_else(|| entry.source_message_id.clone())
        .unwrap_or_else(|| entry.message_id.clone()))
}

/// The server's raw name for a folder: its role's, else one a recorded copy
/// came from. `None` leaves it to the server's LIST at replay.
fn raw_name(
    conn: &Connection,
    account_id: &AccountId,
    roles: &FolderRoles,
    folder: &str,
) -> Result<Option<String>> {
    if let Some(found) = roles
        .iter()
        .find(|known| known.name.eq_ignore_ascii_case(folder))
    {
        return Ok(Some(found.raw.clone()));
    }
    let mailbox: Option<String> = conn
        .query_row(
            "SELECT mailbox FROM message_copies
             WHERE account_id = ?1 AND folder = ?2 COLLATE NOCASE LIMIT 1",
            params![account_id.as_str(), folder],
            |row| row.get(0),
        )
        .optional()?;
    Ok(mailbox.and_then(|escaped| crate::imap::unescape_mailbox(&escaped)))
}

/// `(raw mailbox, UIDVALIDITY, UID)` of each copy of the message in `folder`.
fn copies_in(
    conn: &Connection,
    account_id: &AccountId,
    message_id: &str,
    folder: &str,
) -> Result<Vec<(String, u32, u32)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT mailbox, uidvalidity, uid FROM message_copies
         WHERE account_id = ?1 AND message_id = ?2 AND folder = ?3 COLLATE NOCASE
         ORDER BY mailbox, uidvalidity, uid",
    )?;
    let rows = stmt.query_map(params![account_id.as_str(), message_id, folder], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, u32>(1)?,
            row.get::<_, u32>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (escaped, uidvalidity, uid) = row?;
        if let Some(mailbox) = crate::imap::unescape_mailbox(&escaped) {
            out.push((mailbox, uidvalidity, uid));
        }
    }
    Ok(out)
}

/// An unfinished row already moves this copy, so it will not be there.
fn claimed(conn: &Connection, account_id: &AccountId, copy: &(String, u32, u32)) -> Result<bool> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM server_outbox
             WHERE account_id = ?1 AND state = 'pending'
               AND kind = 'move' AND source_mailbox = ?2 AND uidvalidity = ?3 AND uid = ?4
             LIMIT 1",
            params![account_id.as_str(), copy.0, copy.1, copy.2],
            |row| row.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

/// The latest live row for the message in this generation: its target
/// folder, its state, and whether the server said where it put the copy.
fn inbound(
    conn: &Connection,
    account_id: &AccountId,
    generation: i64,
    message_id: &str,
) -> Result<Option<(i64, String, OutboxState, bool)>> {
    let found: Option<(i64, String, String, bool)> = conn
        .query_row(
            "SELECT id, target_folder, state, placed_uid IS NOT NULL FROM server_outbox
             WHERE account_id = ?1 AND message_id = ?2 AND generation = ?3 AND kind = 'move'
               AND state IN ('pending', 'done')
             ORDER BY id DESC LIMIT 1",
            params![account_id.as_str(), message_id, generation],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    found
        .map(|(id, folder, state, placed)| Ok((id, folder, OutboxState::parse(&state)?, placed)))
        .transpose()
}

pub(crate) const UNCONFIRMED_SERVER_UNDO: &str = "server undo unconfirmed";
pub(crate) const UNCONFIRMED_FOLLOW_ON: &str = "server follow-on move unconfirmed";

fn keep_notice_subject(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        "UPDATE server_outbox AS o SET notice_subject = (
             SELECT m.subject FROM messages m
             WHERE m.account_id = o.account_id AND m.message_id = o.message_id
         ) WHERE id = ?1",
        [id],
    )?;
    Ok(())
}

pub(crate) const UNIDENTIFIED_SPLIT_MOVE: &str =
    "The original copy could not be identified after the message split";

/// A folded row separated after concrete UIDs were repointed. Reassign a
/// UID-less move to the same source as the earlier move it follows.
pub(crate) fn repoint_echo_followups(
    conn: &Connection,
    account: &AccountId,
    keeper: &str,
    alias: &str,
) -> Result<()> {
    let mut followups = conn.prepare_cached(
        "SELECT id, coalesce(nullif(reverses, 0), follows_move), action_id IS NULL
         FROM server_outbox
         WHERE account_id = ?1 AND message_id = ?2 AND kind = 'move' AND uid IS NULL
           AND state IN ('pending', 'held') AND source_message_id IS NULL
         ORDER BY id",
    )?;
    // Older queued moves did not store the earlier move's id. The last
    // move before this action identifies it if that row is still live and
    // its destination is now the source. Skip the action's own concrete UIDs.
    let mut legacy_parent = conn.prepare_cached(
        "SELECT prior.id FROM server_outbox child JOIN server_outbox prior
           ON prior.id = (
             SELECT max(p.id) FROM server_outbox p
             WHERE p.account_id = child.account_id AND p.message_id IN (?2, ?3)
               AND p.kind = 'move' AND p.id < child.id
               AND p.action_id IS NOT child.action_id AND p.generation = child.generation
           )
         WHERE child.id = ?1 AND prior.state IN ('pending', 'done')
           AND prior.target_folder = child.source_folder COLLATE NOCASE",
    )?;
    let mut prior = conn.prepare_cached(
        "SELECT message_id, source_message_id FROM server_outbox WHERE account_id = ?1 AND id = ?2",
    )?;
    for row in followups
        .query_map(params![account.as_str(), keeper], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, bool>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    {
        let (id, recorded, reverse) = row;
        let previous = match recorded {
            Some(previous) => Some(previous),
            None if reverse => None,
            None => legacy_parent
                .query_row(params![id, keeper, alias], |row| row.get::<_, i64>(0))
                .optional()?,
        };
        let parent: Option<(String, Option<String>)> = match previous {
            Some(previous) => prior
                .query_row(params![account.as_str(), previous], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .optional()?,
            None => None,
        };
        let owner = parent
            .as_ref()
            .and_then(|(row, original)| match original.as_deref() {
                Some(id) if id == alias => Some((alias, id)),
                Some(id) if row == keeper || row == alias => Some((row.as_str(), id)),
                None if row == alias => Some((alias, alias)),
                _ => None,
            });
        if let Some((owner, source)) = owner {
            conn.prepare_cached(
                "UPDATE server_outbox SET message_id = ?2, source_message_id = ?3 WHERE id = ?1",
            )?
            .execute(params![id, owner, source])?;
        } else if reverse {
            // An older predecessor can still name the joined row after its
            // source UID vanished. Its recovery window can contain the
            // keeper's other copy, so retire this inverse before replay.
            conn.prepare_cached(
                "UPDATE server_outbox SET error = ?2, retry_unix = 0 WHERE id = ?1",
            )?
            .execute(params![id, UNIDENTIFIED_SPLIT_MOVE])?;
        }
    }
    Ok(())
}

/// Copies placed by filing actions since the echo joined. They should not
/// count as independent ownership in the destination before the move.
pub(crate) fn placed_filing_copies(
    conn: &Connection,
    account: &AccountId,
    message_id: &str,
    alias: &str,
    action_floor: i64,
) -> Result<std::collections::HashSet<(String, u32, u32)>> {
    if !crate::store::copies::table_exists(conn, "local_action_messages")? {
        return Ok(Default::default());
    }
    let mut stmt = conn.prepare_cached(
        "SELECT o.target_mailbox, o.placed_uidvalidity, o.placed_uid FROM server_outbox o
         WHERE o.account_id = ?1 AND o.message_id = ?2 AND o.kind = 'move'
           AND o.action_id > ?3 AND o.target_mailbox IS NOT NULL
           AND o.placed_uidvalidity IS NOT NULL AND o.placed_uid IS NOT NULL
           AND EXISTS (
               SELECT 1 FROM local_actions a JOIN local_action_messages s ON s.action_id = a.id
               WHERE a.account_id = o.account_id AND s.message_id = o.message_id
                 AND a.id = o.action_id AND a.undone = 0 AND s.removed = 0
                 AND (o.source_message_id IN (?2, ?4) OR EXISTS (
                     SELECT 1 FROM local_folder_tombstones t
                     WHERE t.account_id = a.account_id AND t.message_id = s.message_id
                       AND t.action_id = a.id
                 ))
           )",
    )?;
    let copies = stmt.query_map(
        params![account.as_str(), message_id, action_floor, alias],
        |row| {
            let mailbox: String = row.get(0)?;
            Ok((
                crate::imap::escape_mailbox(&mailbox),
                row.get(1)?,
                row.get(2)?,
            ))
        },
    )?;
    Ok(copies.collect::<rusqlite::Result<_>>()?)
}

fn select_entries(
    conn: &Connection,
    sql: &str,
    account_id: &AccountId,
) -> Result<Vec<OutboxEntry>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params![account_id.as_str()], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<i64>>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
            row.get::<_, Option<String>>(6)?,
            row.get::<_, Option<u32>>(7)?,
            row.get::<_, Option<u32>>(8)?,
            row.get::<_, String>(9)?,
            row.get::<_, Option<String>>(10)?,
            (
                row.get::<_, Option<u32>>(11)?,
                row.get::<_, Option<u32>>(12)?,
                row.get::<_, u32>(13)?,
                row.get::<_, i64>(14)?,
                row.get::<_, String>(15)?,
                row.get::<_, i64>(16)?,
                row.get::<_, bool>(17)?,
                row.get::<_, i64>(18)?,
                row.get::<_, Option<bool>>(19)?,
                row.get::<_, Option<[u8; 8]>>(20)?.map(u64::from_be_bytes),
                row.get::<_, Option<bool>>(21)?,
                (row.get::<_, u32>(22)?, row.get::<_, u32>(23)?),
                row.get::<_, bool>(24)?,
                row.get::<_, Option<i64>>(25)?,
                row.get::<_, Option<String>>(26)?,
                row.get::<_, Option<String>>(27)?,
                row.get::<_, Option<i64>>(28)?,
            ),
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (
            id,
            kind,
            state,
            action_id,
            message_id,
            source_folder,
            source_mailbox,
            uidvalidity,
            uid,
            target_folder,
            target_mailbox,
            (
                placed_uidvalidity,
                placed_uid,
                attempts,
                retry_unix,
                error,
                generation,
                sent,
                reverses,
                flag_value,
                flag_modseq,
                flag_base,
                target_bound,
                move_placement_verified,
                trash_purge_action_id,
                target_role,
                source_message_id,
                follows_move,
            ),
        ) = row?;
        out.push(OutboxEntry {
            id,
            kind: OutboxKind::parse(&kind)?,
            state: OutboxState::parse(&state)?,
            action_id,
            message_id,
            source_message_id,
            source_folder,
            source_mailbox,
            uidvalidity,
            uid,
            target_folder,
            target_mailbox,
            target_role: target_role.as_deref().and_then(FolderRole::from_key),
            placed_uidvalidity,
            placed_uid,
            attempts,
            retry_unix,
            error,
            generation,
            sent,
            target_bound: (target_bound.1 > 0).then_some(target_bound),
            move_placement_verified,
            follows_move,
            reverses: (reverses != 0).then_some(reverses),
            flag_value,
            flag_modseq,
            flag_base,
            trash_purge_action_id,
        });
    }
    Ok(out)
}

// Replay's side. Each call is its own short write transaction, so the
// window's actions never wait on the network.

/// Pending Trash cleanup, then pending writes when write-back is on.
/// Settled rows past [`KEEP_SETTLED_SECS`] are pruned on the way.
pub(crate) fn unfinished(
    store: &Store,
    account_id: &AccountId,
    write_back: bool,
    expected: Option<&crate::AccountConfig>,
) -> Result<Vec<OutboxEntry>> {
    let tx = crate::store::immediate_transaction(store.connection())?;
    if let Some(config) = expected
        && !crate::store::matches_imap_connection(&tx, config)?
    {
        return Ok(Vec::new());
    }
    ensure_schema(&tx)?;
    let allow_writes = i64::from(write_back && enabled(&tx, account_id)?);
    tx.execute(
        "DELETE FROM server_outbox AS settled
         WHERE account_id = ?1 AND state IN ('done', 'dropped') AND settled_unix < ?2
           AND notice_reason IS NULL
           AND NOT EXISTS (SELECT 1 FROM server_outbox pending
                           WHERE pending.reverses = settled.id AND pending.state IN ('pending', 'held'))
           AND NOT EXISTS (SELECT 1 FROM server_outbox pending
                           WHERE pending.follows_move = settled.id AND pending.state IN ('pending', 'held'))
           AND NOT (kind = 'append_draft' AND state = 'dropped' AND append_checks > 0 AND generation = ?3)
           AND NOT (kind = 'move' AND error IN (?4, ?5) AND NOT notice_dismissed)",
        params![account_id.as_str(), now_unix() - KEEP_SETTLED_SECS, generation(&tx, account_id)?,
            UNCONFIRMED_SERVER_UNDO, UNCONFIRMED_FOLLOW_ON],
    )?;
    let generation = generation(&tx, account_id)?;
    if allow_writes != 0 {
        labels::bind_keyword_copies(&tx, account_id, generation)?;
    }
    let entries = select_entries(
        &tx,
        &format!(
            "SELECT {ENTRY_COLS} FROM server_outbox
             WHERE account_id = ?1 AND state = 'pending'
               AND (kind = 'unflag_trash' OR ({allow_writes} AND generation = {generation}))
             ORDER BY kind != 'unflag_trash', COALESCE(keyword_parent, id), id"
        ),
        account_id,
    )?;
    tx.commit()?;
    Ok(entries)
}

/// The newest row due now. An interrupted pass can only affect rows that
/// were already queued when it started.
pub(crate) fn due_through(
    store: &Store,
    account_id: &AccountId,
    write_back: bool,
    append_sent: bool,
) -> Result<Option<i64>> {
    let tx = crate::store::immediate_transaction(store.connection())?;
    ensure_schema(&tx)?;
    let due: Option<i64> = tx
        .query_row(
            "SELECT id FROM server_outbox
             WHERE account_id = ?1 AND state = 'pending' AND retry_unix <= ?2
               AND (?3 OR kind != 'append_sent')
               AND (kind = 'unflag_trash' OR (?4 AND generation IN (
                   SELECT generation FROM write_back_accounts WHERE account_id = ?1 AND enabled
               )))
             ORDER BY id DESC LIMIT 1",
            params![account_id.as_str(), now_unix(), append_sent, write_back],
            |row| row.get(0),
        )
        .optional()?;
    tx.commit()?;
    Ok(due)
}

/// A target's `(UIDVALIDITY, UIDNEXT)` bound for replay.
pub(crate) type Bound = (u32, u32);

/// Claim unsent moves and record the exact source copies and destination
/// bound before sending. A later pass can recover even a move whose source
/// UID was initially deferred and has since disappeared from the source.
pub(crate) fn mark_moves_sent(
    store: &Store,
    account_id: &AccountId,
    moves: &[(i64, u32)],
    (source, validity): (&str, u32),
    target: &str,
    bound: Bound,
) -> Result<Vec<i64>> {
    let tx = crate::store::immediate_transaction(store.connection())?;
    ensure_schema(&tx)?;
    let mut marked = Vec::new();
    let mailbox = crate::imap::escape_mailbox(source);
    if enabled(&tx, account_id)? {
        let generation = generation(&tx, account_id)?;
        for &(id, uid) in moves {
            let changed = tx.execute(
                "UPDATE server_outbox
                 SET sent = 1, source_mailbox = ?2, uidvalidity = ?3, uid = ?4,
                     target_mailbox = ?5, target_uidvalidity = ?6, target_uidnext = ?7,
                     source_message_id = coalesce(source_message_id, (
                         SELECT coalesce(c.source_message_id, c.message_id) FROM message_copies c
                         WHERE c.account_id = ?8 AND c.mailbox = ?10 AND c.uidvalidity = ?3 AND c.uid = ?4
                     ))
                 WHERE id = ?1 AND account_id = ?8 AND state = 'pending'
                   AND generation = ?9 AND sent = 0 AND error != ?11
                   AND ((source_mailbox = ?2 AND uidvalidity = ?3 AND uid = ?4)
                     OR source_message_id IS NULL OR NOT EXISTS (
                       SELECT 1 FROM message_copies c
                       WHERE c.account_id = ?8 AND c.mailbox = ?10 AND c.uidvalidity = ?3 AND c.uid = ?4
                         AND coalesce(c.source_message_id, c.message_id) != server_outbox.source_message_id
                   ))
                   AND (uid IS NOT NULL OR NOT EXISTS (
                       SELECT 1 FROM message_copies c
                       WHERE c.account_id = ?8 AND c.mailbox = ?10
                         AND c.uidvalidity = ?3 AND c.uid = ?4
                         AND c.message_id != server_outbox.message_id
                         AND c.source_message_id IS NOT server_outbox.message_id
                   ))",
                params![
                    id,
                    source,
                    validity,
                    uid,
                    target,
                    bound.0,
                    bound.1,
                    account_id.as_str(),
                    generation,
                    mailbox,
                    UNIDENTIFIED_SPLIT_MOVE,
                ],
            )?;
            if changed != 0 {
                marked.push(id);
            }
        }
    }
    tx.commit()?;
    Ok(marked)
}

/// Keep the contiguous allocations proven by a partial MOVE's COPYUID.
/// Replay still needs to check the live destination and the source UID.
pub(crate) fn record_partial_move_bound(
    store: &Store,
    account_id: &AccountId,
    remaining: impl IntoIterator<Item = i64>,
    target: &str,
    (validity, before): Bound,
    after: u32,
) -> Result<()> {
    let tx = crate::store::immediate_transaction(store.connection())?;
    {
        let mut update = tx.prepare_cached(
            "UPDATE server_outbox SET target_uidnext = ?6
             WHERE id = ?1 AND account_id = ?2 AND kind = 'move' AND state = 'pending' AND sent
               AND target_mailbox = ?3 AND target_uidvalidity = ?4 AND target_uidnext = ?5
               AND generation IN (SELECT generation FROM write_back_accounts
                                  WHERE account_id = ?2 AND enabled)
               AND error != ?7",
        )?;
        for id in remaining {
            update.execute(params![
                id,
                account_id.as_str(),
                target,
                validity,
                before,
                after,
                UNIDENTIFIED_SPLIT_MOVE,
            ])?;
        }
    }
    tx.commit()
}

/// Record that a label write for these rows is about to go out. `target` is the
/// target's `(UIDVALIDITY, UIDNEXT)` just now; a row not sent before keeps
/// it, so a later look for its copy there trusts only UIDs from it up.
///
/// Only rows still pending in the current generation, with write-back on,
/// are marked: one that undo removed, or that turning write-back off
/// retired, since the pass loaded it is not sent. Returns each marked id
/// with the bound it keeps (`None` when unknown, from an earlier build).
pub(crate) fn mark_sent(
    store: &Store,
    account_id: &AccountId,
    ids: &[i64],
    target: Bound,
) -> Result<Vec<(i64, Option<Bound>)>> {
    let tx = crate::store::immediate_transaction(store.connection())?;
    ensure_schema(&tx)?;
    let mut marked = Vec::new();
    if enabled(&tx, account_id)? {
        let generation = generation(&tx, account_id)?;
        for id in ids {
            // SET reads the old `sent`, so only a first send records the bound.
            let changed = tx.execute(
                "UPDATE server_outbox
                 SET sent = 1,
                     target_uidvalidity = CASE WHEN sent = 0 THEN ?2 ELSE target_uidvalidity END,
                     target_uidnext = CASE WHEN sent = 0 THEN ?3 ELSE target_uidnext END
                 WHERE id = ?1 AND account_id = ?4 AND state = 'pending' AND generation = ?5",
                params![id, target.0, target.1, account_id.as_str(), generation],
            )?;
            if changed == 0 {
                continue;
            }
            let bound: Bound = tx.query_row(
                "SELECT target_uidvalidity, target_uidnext FROM server_outbox WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            marked.push((*id, (bound.1 > 0).then_some(bound)));
        }
    }
    tx.commit()?;
    Ok(marked)
}

/// Check the generation again before each mutating command of a Trash purge.
pub(crate) fn mark_expunge_sent(
    store: &Store,
    account: &AccountId,
    entry: &OutboxEntry,
    flag_base: bool,
) -> Result<bool> {
    let tx = crate::store::immediate_transaction(store.connection())?;
    let changed = tx.execute(
        "UPDATE server_outbox SET sent = 1, flag_base = ?4
         WHERE id = ?1 AND account_id = ?2 AND kind = 'expunge' AND state = 'pending'
           AND generation = ?3 AND EXISTS (
               SELECT 1 FROM write_back_accounts w WHERE w.account_id = ?2
                 AND w.enabled AND w.generation = ?3
           )",
        params![entry.id, account.as_str(), entry.generation, flag_base],
    )?;
    tx.commit()?;
    Ok(changed != 0)
}

/// A cleanup can race with disabling write-back. Keep its retry budget
/// when the same row becomes cleanup-only in the new generation.
pub(crate) fn retry_trash(
    store: &Store,
    id: i64,
    retry_unix: i64,
    error: &str,
    last: bool,
    cleanup_pending: bool,
    reason: DropReason,
) -> Result<Option<OutboxState>> {
    let state: Option<String> = store.connection().query_row(
        "UPDATE server_outbox
         SET attempts = attempts + 1, retry_unix = ?2, error = ?3,
             state = CASE WHEN kind = 'unflag_trash' AND NOT ?6 THEN 'abandoned'
                          WHEN ?4 THEN 'dropped' ELSE state END,
             settled_unix = CASE WHEN ?4 OR (kind = 'unflag_trash' AND NOT ?6) THEN ?5 ELSE NULL END,
             sent = CASE WHEN ?6 THEN sent ELSE 0 END,
             notice_reason = CASE WHEN ?4 THEN ?7 ELSE notice_reason END
         WHERE id = ?1 AND kind IN ('expunge', 'unflag_trash') AND state = 'pending'
         RETURNING state",
        params![id, retry_unix, error, last, now_unix(), cleanup_pending, reason.notice_code()],
        |row| row.get(0),
    ).optional()?;
    state.as_deref().map(OutboxState::parse).transpose()
}

pub(crate) fn finish_trash_cleanup(
    store: &Store,
    id: i64,
    kept: bool,
    notice: Option<DropReason>,
) -> Result<bool> {
    // A cancellation during cleanup turns the remaining notice into an
    // abandoned-row notice, even when replay started with an active expunge.
    Ok(store
        .connection()
        .query_row(
            "UPDATE server_outbox SET
             state = CASE WHEN ?2 AND kind = 'unflag_trash' THEN 'abandoned' ELSE 'dropped' END,
             settled_unix = ?3, sent = 0, error = 'Trash expunge canceled',
             notice_reason = ?4
         WHERE id = ?1 AND kind IN ('expunge', 'unflag_trash') AND state = 'pending'
         RETURNING kind = 'expunge'",
            params![
                id,
                kept,
                now_unix(),
                notice.and_then(DropReason::notice_code)
            ],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

/// An expunge authorized before a toggle may still complete on the wire.
pub(crate) fn finish_expunge(
    store: &Store,
    account: &AccountId,
    entry: &OutboxEntry,
) -> Result<bool> {
    let tx = crate::store::immediate_transaction(store.connection())?;
    let changed = tx.execute(
        "UPDATE server_outbox SET state = 'done', error = '', settled_unix = ?2
         WHERE id = ?1 AND state = 'pending' AND kind IN ('expunge', 'unflag_trash')",
        params![entry.id, now_unix()],
    )?;
    if changed != 0 {
        tx.execute(
            "DELETE FROM message_copies
             WHERE account_id = ?1 AND mailbox = ?2 AND uidvalidity = ?3 AND uid = ?4",
            params![
                account.as_str(),
                entry
                    .source_mailbox
                    .as_deref()
                    .map(crate::imap::escape_mailbox),
                entry.uidvalidity,
                entry.uid,
            ],
        )?;
    }
    tx.commit()?;
    Ok(changed != 0)
}

/// `report` as the status line should have it. These notices are said only once:
///
/// - missing write capabilities: recorded as told when they appear;
/// - server copies left in place ([`take_abandoned`]): taken only by a
///   report with nothing else to say, so they can wait for the next pass.
pub(crate) fn report_for_status(
    store: &Store,
    account_id: &AccountId,
    mut report: ReplayReport,
) -> Result<ReplayReport> {
    for capability in [
        Capability::Move,
        Capability::UidPlus,
        Capability::DraftUidExpunge,
    ] {
        let reason = capability.drop_reason();
        if report
            .dropped
            .iter()
            .any(|dropped| dropped.reason == reason)
            && note_capability_missing(store, account_id, capability, true)?
        {
            report.dropped.retain(|dropped| dropped.reason != reason);
        }
    }
    if report.dropped.is_empty() && !report.flag_recovery_delayed && !report.sent_append_delayed {
        report.dropped = take_abandoned(store, account_id)?;
    }
    Ok(report)
}

#[derive(Clone, Copy)]
pub(crate) enum Capability {
    Move,
    UidPlus,
    DraftUidExpunge,
}

impl Capability {
    fn drop_reason(self) -> DropReason {
        match self {
            Self::Move => DropReason::NoMove,
            Self::UidPlus => DropReason::NoUidPlus,
            Self::DraftUidExpunge => DropReason::DraftAppendUnavailable,
        }
    }
}

/// Whether a missing capability was already reported for this account.
/// Observing the capability again resets the notice.
pub(crate) fn note_capability_missing(
    store: &Store,
    account_id: &AccountId,
    capability: Capability,
    missing: bool,
) -> Result<bool> {
    let tx = crate::store::immediate_transaction(store.connection())?;
    ensure_schema(&tx)?;
    let column = match capability {
        Capability::Move => "move_missing",
        Capability::UidPlus => "uidplus_missing",
        Capability::DraftUidExpunge => "draft_uid_expunge_missing",
    };
    let changed = tx.execute(
        &format!(
            "UPDATE write_back_accounts SET {column} = ?2
             WHERE account_id = ?1 AND {column} != ?2"
        ),
        params![account_id.as_str(), i64::from(missing)],
    )?;
    tx.commit()?;
    Ok(missing && changed == 0)
}

/// Server copies left in place, each reported once. Opens no connection,
/// so it runs with write-back off too.
pub(crate) fn take_abandoned(store: &Store, account_id: &AccountId) -> Result<Vec<DroppedWrite>> {
    let tx = crate::store::immediate_transaction(store.connection())?;
    ensure_schema(&tx)?;
    let abandoned = select_entries(
        &tx,
        &format!(
            "SELECT {ENTRY_COLS} FROM server_outbox
             WHERE account_id = ?1 AND state = 'abandoned' ORDER BY id"
        ),
        account_id,
    )?;
    let mut notices = Vec::with_capacity(abandoned.len());
    for entry in abandoned {
        let reason = if entry.trash_purge_action_id.is_some() && entry.sent {
            DropReason::TrashCopyUnconfirmed
        } else if matches!(entry.kind, OutboxKind::Expunge | OutboxKind::UnflagTrash)
            || entry.trash_purge_action_id.is_some()
        {
            DropReason::ServerCopyKept
        } else {
            DropReason::Abandoned
        };
        // Keep the existing one-time confirmation when the user stops an
        // unsent purge. Dispatched writes may still leave an unknown copy.
        let notice = if entry.sent || entry.error != WRITE_BACK_TURNED_OFF {
            reason.notice_code()
        } else {
            None
        };
        tx.execute(
            "UPDATE server_outbox SET state = 'dropped', sent = 0, notice_reason = ?2
                 WHERE id = ?1",
            params![entry.id, notice],
        )?;
        notices.push(DroppedWrite {
            kind: if reason != DropReason::Abandoned {
                OutboxKind::Expunge
            } else {
                entry.kind
            },
            source_folder: entry.source_folder,
            target_folder: entry.target_folder,
            reason,
        });
    }
    tx.commit()?;
    Ok(notices)
}

/// What replay learned about one row.
pub(crate) enum Outcome<'a> {
    /// The server reported the new copy in COPYUID.
    Done { placed: (u32, u32), uidplus: bool },
    /// Try again at `retry_unix`. `counts` is false for a dropped connection,
    /// which says nothing about the row. `refused` means a tagged refusal
    /// or recovery established that the next try can safely send again.
    Retry {
        error: &'a str,
        retry_unix: i64,
        counts: bool,
        refused: bool,
        append_check: bool,
    },
    Dropped {
        error: &'a str,
        notice: Option<DropReason>,
        draft_cleanup: bool,
        draft_lookup: Option<(u32, u32)>,
    },
}

/// What [`settle`] did with a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Settled {
    /// Recorded as asked.
    Recorded,
    /// A superseded flag STORE may already have landed. Its replacement
    /// waits for a complete observation of that attempt.
    Recovering,
    /// A row that no longer needs another attempt or a notice, such as an
    /// undone label, a superseded flag or a refused move that undo reversed.
    Retired,
    /// The row is from an earlier write-back generation (write-back was
    /// turned off while it was on the wire) and is left as it is. The pass
    /// must send nothing more.
    Stale,
}

/// Record `outcome` for `entry`, whose copy was resolved to
/// `(source_mailbox, uidvalidity, uid)` and target to `target_mailbox`.
///
/// A sent move also moves the copy in `message_copies`, so a later action
/// finds the message where the server now has it. If the row was removed
/// while it was being sent, the server acted anyway, so the reverse is
/// queued here.
pub(crate) fn settle(
    store: &Store,
    account_id: &AccountId,
    entry: &OutboxEntry,
    resolved: Option<(&str, u32, u32)>,
    target_mailbox: Option<&str>,
    outcome: Outcome<'_>,
) -> Result<Settled> {
    let tx = crate::store::immediate_transaction(store.connection())?;
    ensure_schema(&tx)?;
    let now = now_unix();
    let live: Option<(i64, bool, bool, bool, String, Option<String>)> = tx
        .query_row(
            "SELECT generation, flag_superseded, sent, state = 'pending', message_id, source_message_id FROM server_outbox
             WHERE id = ?1 AND (kind = 'move' OR state = 'pending')",
            params![entry.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
        )
        .optional()?;
    let current = enabled(&tx, account_id)?
        .then(|| generation(&tx, account_id))
        .transpose()?;
    if Some(
        live.as_ref()
            .map_or(entry.generation, |(generation, ..)| *generation),
    ) != current
    {
        tx.commit()?;
        return Ok(Settled::Stale);
    }
    if matches!(live, Some((_, _, _, false, ..)))
        || (live.is_none() && entry.kind != OutboxKind::Move)
    {
        tx.commit()?;
        return Ok(Settled::Retired);
    }
    let recovering = entry.kind.flag_name().is_some()
        && matches!(live, Some((_, true, true, ..)))
        && matches!(outcome, Outcome::Retry { refused: false, .. });
    if entry.kind.flag_name().is_some() && matches!(live, Some((_, true, ..))) && !recovering {
        tx.execute(
            "UPDATE server_outbox SET state = 'dropped', error = 'superseded', settled_unix = ?2
             WHERE id = ?1 AND state = 'pending'",
            params![entry.id, now],
        )?;
        tx.commit()?;
        return Ok(Settled::Retired);
    }
    let (placed, uidplus) = match outcome {
        Outcome::Done { placed, uidplus } => (placed, uidplus),
        Outcome::Retry {
            error,
            retry_unix,
            counts,
            refused,
            append_check,
        } => {
            // Undone while it was on the wire, and now refused: the server
            // never moved it, so there is nothing to move back.
            if refused && live.is_some() && retire_reversed(&tx, account_id, entry.id, now)? {
                tx.commit()?;
                return Ok(Settled::Retired);
            }
            tx.execute(
                "UPDATE server_outbox
                 SET attempts = attempts + ?2, retry_unix = ?3, error = ?4,
                     sent = CASE WHEN ?5 THEN 0 ELSE sent END,
                     append_checks = append_checks + ?6
                 WHERE id = ?1 AND error != ?7",
                params![
                    entry.id,
                    i64::from(counts),
                    retry_unix,
                    error,
                    refused,
                    append_check,
                    UNIDENTIFIED_SPLIT_MOVE,
                ],
            )?;
            tx.commit()?;
            return Ok(if recovering {
                Settled::Recovering
            } else {
                Settled::Recorded
            });
        }
        Outcome::Dropped {
            error,
            notice,
            draft_cleanup,
            draft_lookup,
        } => {
            let settled = match draft_lookup {
                Some(lookup) => {
                    drafts::recover_for_waiting_save(&tx, account_id, entry, lookup, error)?
                }
                None => None,
            };
            if settled == Some(Settled::Recovering) {
                tx.commit()?;
                return Ok(Settled::Recovering);
            }
            if draft_cleanup {
                drafts::abandon_cleanup(store, &tx, account_id, entry, error)?;
            }
            tx.execute(
                "UPDATE server_outbox
                 SET state = 'dropped', append_mime = NULL, error = ?2, settled_unix = ?3,
                     append_checks = CASE WHEN ?4 THEN 0 ELSE append_checks END,
                     notice_reason = ?5
                 WHERE id = ?1",
                params![
                    entry.id,
                    error,
                    now,
                    draft_cleanup,
                    (settled != Some(Settled::Retired))
                        .then_some(notice)
                        .flatten()
                        .and_then(DropReason::notice_code)
                ],
            )?;
            if matches!(error, UNCONFIRMED_SERVER_UNDO | UNCONFIRMED_FOLLOW_ON) {
                keep_notice_subject(&tx, entry.id)?;
            }
            tx.commit()?;
            return Ok(settled.unwrap_or(Settled::Recorded));
        }
    };
    let (source_mailbox, uidvalidity, uid) =
        resolved.ok_or_else(|| Error::Action("a sent move needs its copy".into()))?;
    // The row is gone, but the server has acted on it. Undo keeps a sent
    // row (and queues its reverse), so this is only a guard: put the row
    // back, no longer tied to the action, then reverse it.
    let undone_meanwhile = live.is_none() && entry.state == OutboxState::Pending;
    if undone_meanwhile {
        tx.execute(
            "INSERT INTO server_outbox
                (id, account_id, kind, state, action_id, message_id, source_folder,
                 target_folder, created_unix, generation, sent)
             VALUES (?1, ?2, ?3, 'pending', NULL, ?4, ?5, ?6, ?7, ?8, 1)",
            params![
                entry.id,
                account_id.as_str(),
                entry.kind.as_str(),
                entry.message_id,
                entry.source_folder,
                entry.target_folder,
                now,
                entry.generation,
            ],
        )?;
    }
    let mut sent = entry.clone();
    // Sync can split a tentative list join while this move is on the wire.
    // Settle it against the copy's current row, as recorded by the split.
    if let Some((_, _, _, _, message_id, source_message_id)) = live {
        sent.message_id = message_id;
        sent.source_message_id = source_message_id.or(sent.source_message_id);
    }
    if sent.source_message_id.is_none() {
        sent.source_message_id = move_source_id(&tx, account_id, source_mailbox, uidvalidity, uid)?;
    }
    sent.state = OutboxState::Done;
    sent.source_mailbox = Some(source_mailbox.to_string());
    sent.uidvalidity = Some(uidvalidity);
    sent.uid = Some(uid);
    sent.target_mailbox = target_mailbox.map(str::to_string);
    sent.placed_uidvalidity = Some(placed.0);
    sent.placed_uid = Some(placed.1);
    sent.move_placement_verified = true;
    tx.execute(
        "UPDATE server_outbox
         SET state = ?2, source_mailbox = ?3, uidvalidity = ?4, uid = ?5, target_mailbox = ?6,
             placed_uidvalidity = ?7, placed_uid = ?8, error = '', settled_unix = ?9,
             source_message_id = ?10, source_restored = 0, move_placement_verified = 1
         WHERE id = ?1",
        params![
            entry.id,
            OutboxState::Done.as_str(),
            sent.source_mailbox,
            sent.uidvalidity,
            sent.uid,
            sent.target_mailbox,
            sent.placed_uidvalidity,
            sent.placed_uid,
            now,
            sent.source_message_id,
        ],
    )?;
    move_copy(&tx, account_id, &sent)?;
    queue_placed_expunge(&tx, account_id, &sent, uidplus, now)?;
    if undone_meanwhile {
        queue_reverse(&tx, account_id, &sent, now)?;
    }
    tx.commit()?;
    Ok(Settled::Recorded)
}

fn queue_placed_expunge(
    conn: &Connection,
    account: &AccountId,
    moved: &OutboxEntry,
    uidplus: bool,
    now: i64,
) -> Result<()> {
    let (purge, authorized): (Option<i64>, bool) = conn.query_row(
        "SELECT trash_purge_action_id, trash_purge_expunge FROM server_outbox WHERE id = ?1",
        params![moved.id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let (Some(purge), Some(mailbox), Some(validity), Some(uid)) = (
        purge,
        moved.target_mailbox.as_deref(),
        moved.placed_uidvalidity,
        moved.placed_uid,
    ) else {
        return Ok(());
    };
    let eligible = authorized
        && uidplus
        && validity != 0
        && uid != 0
        && confirmed_trash(conn, account)?.is_some_and(|(folder, raw)| {
            mailbox == raw && moved.target_folder.eq_ignore_ascii_case(&folder)
        });
    conn.execute(
        "INSERT INTO server_outbox
             (account_id, kind, state, action_id, message_id, source_folder,
              source_mailbox, uidvalidity, uid, target_folder, created_unix, settled_unix, generation)
         SELECT ?1, 'expunge', CASE WHEN ?2 THEN 'pending' ELSE 'abandoned' END,
                ?3, ?4, ?5, ?6, ?7, ?8, '', ?9, CASE WHEN ?2 THEN NULL ELSE ?9 END, ?10
         WHERE NOT EXISTS (
             SELECT 1 FROM server_outbox
             WHERE account_id = ?1 AND kind = 'expunge' AND action_id = ?3
               AND source_mailbox = ?6 AND uidvalidity = ?7 AND uid = ?8
         )",
        params![account.as_str(), eligible, purge, moved.message_id, moved.target_folder,
                mailbox, validity, uid, now, moved.generation],
    )?;
    Ok(())
}

/// If undo queued a reverse of row `id`, drop both: `id` never reached the
/// server. An explicit Bridge label removal without a recorded copy can
/// still have an unseen copy on the server. Keep its unconfirmed notice. Returns whether a row was retired.
fn retire_reversed(conn: &Connection, account_id: &AccountId, id: i64, now: i64) -> Result<bool> {
    let reverses = conn.execute(
        "UPDATE server_outbox AS reverse
         SET state = 'dropped', error = 'undone; the server did not move it', settled_unix = ?3,
             notice_reason = CASE WHEN reverse.kind = 'bridge_label'
                  AND reverse.action_id IS NOT NULL AND reverse.flag_value = 0 AND reverse.uid IS NULL
                  AND NOT EXISTS (
                      SELECT 1 FROM server_outbox bound
                      WHERE bound.account_id = reverse.account_id AND bound.generation = reverse.generation
                        AND bound.action_id = reverse.action_id AND bound.message_id = reverse.message_id
                        AND bound.kind = 'bridge_label' AND bound.target_folder = reverse.target_folder
                        AND bound.flag_value = 0 AND bound.uid IS NOT NULL
                  ) THEN ?4 ELSE reverse.notice_reason END
         WHERE account_id = ?1 AND reverses = ?2 AND state = 'pending'",
        params![account_id.as_str(), id, now, DropReason::NotFound.code()],
    )?;
    if reverses == 0 {
        return Ok(false);
    }
    conn.execute(
        "UPDATE server_outbox
         SET state = 'dropped', sent = 0, error = 'undone; the server did not move it', settled_unix = ?2
         WHERE id = ?1",
        params![id, now],
    )?;
    Ok(true)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MoveSource {
    Present,
    Gone,
    Unknown,
}

const UNCONFIRMED_SOURCE_GONE: &str = "Destination UID unconfirmed. The source copy is gone";

/// Record a tagged OK on a server with MOVE but without UIDPLUS. Sync
/// observes where the copy went. Dependent writes still need an explicit
/// placement. The return value identifies a pending purge left local.
pub(crate) fn accept_move_without_placement(
    store: &Store,
    entry: &OutboxEntry,
) -> Result<Option<bool>> {
    Ok(store
        .connection()
        .query_row(
            "UPDATE server_outbox
             SET state = 'done', error = '', settled_unix = ?2
             WHERE id = ?1 AND state = 'pending' AND sent = 1
               AND generation IN (SELECT generation FROM write_back_accounts
                                   WHERE account_id = server_outbox.account_id AND enabled)
             RETURNING trash_purge_action_id IS NOT NULL",
            params![entry.id, now_unix()],
            |row| row.get(0),
        )
        .optional()?)
}

/// Settle the uncertain write and its local filing in one transaction.
pub(crate) fn give_up_move(
    store: &Store,
    account: &AccountId,
    entry: &OutboxEntry,
    observed: MoveSource,
    source: Option<(&str, (u32, u32))>,
    proved_absent: bool,
) -> Result<Option<DropReason>> {
    let tx = crate::store::immediate_transaction(store.connection())?;
    let now = now_unix();
    let error = match observed {
        MoveSource::Present => "Destination UID unconfirmed. The source copy is still present",
        MoveSource::Gone => UNCONFIRMED_SOURCE_GONE,
        MoveSource::Unknown => "Destination and source UIDs unconfirmed",
    };
    let changed = tx.execute(
        "UPDATE server_outbox
         SET state = 'dropped', error = ?2, settled_unix = ?3,
             sent = NOT ?4
         WHERE id = ?1 AND state = 'pending' AND sent = 1
           AND generation IN (SELECT generation FROM write_back_accounts
                              WHERE account_id = server_outbox.account_id AND enabled)",
        params![entry.id, error, now, proved_absent],
    )?;
    let retired = changed != 0 && proved_absent && retire_reversed(&tx, account, entry.id, now)?;
    let reason = if changed == 0 || retired {
        None
    } else if observed == MoveSource::Present {
        if let Some((mailbox, (validity, uid))) = source
            && crate::store::copies::restore_move_source(
                &tx, account, entry, mailbox, validity, uid,
            )?
        {
            Some(DropReason::MoveRestored)
        } else {
            Some(DropReason::UnconfirmedMove)
        }
    } else if tx.query_row(
        "SELECT trash_purge_action_id IS NOT NULL FROM server_outbox WHERE id = ?1",
        params![entry.id],
        |row| row.get::<_, bool>(0),
    )? {
        // The purge may have been committed while MOVE was in flight.
        Some(DropReason::TrashCopyUnconfirmed)
    } else if observed == MoveSource::Gone {
        Some(DropReason::MoveSourceGone)
    } else {
        Some(DropReason::UnconfirmedMove)
    };
    if let Some(reason) = reason {
        tx.execute(
            "UPDATE server_outbox SET notice_reason = ?2 WHERE id = ?1",
            params![entry.id, reason.code()],
        )?;
    }
    tx.commit()?;
    Ok(reason)
}

/// What the server reported about a move on which another write depends.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum MoveDependency {
    Waiting,
    Placed {
        mailbox: String,
        validity: u32,
        uid: u32,
    },
    Unconfirmed,
    NeverApplied,
}

pub(crate) fn move_dependency(
    store: &Store,
    account: &AccountId,
    id: i64,
) -> Result<MoveDependency> {
    let row = store
        .connection()
        .query_row(
            "SELECT state, sent, move_placement_verified, target_mailbox,
                placed_uidvalidity, placed_uid FROM server_outbox
         WHERE account_id = ?1 AND id = ?2 AND kind = 'move'",
            params![account.as_str(), id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, bool>(1)?,
                    row.get::<_, bool>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<u32>>(4)?,
                    row.get::<_, Option<u32>>(5)?,
                ))
            },
        )
        .optional()?;
    Ok(match row {
        Some((state, _, _, _, _, _)) if state == "pending" => MoveDependency::Waiting,
        Some((state, _, true, Some(mailbox), Some(validity), Some(uid))) if state == "done" => {
            MoveDependency::Placed {
                mailbox,
                validity,
                uid,
            }
        }
        Some((state, false, _, _, _, _)) if state == "dropped" => MoveDependency::NeverApplied,
        _ => MoveDependency::Unconfirmed,
    })
}

/// The server moved `sent`'s copy: record it where it went. The source copy
/// goes only together with a known new one, so the message never loses
/// every copy it has on record. Its folder is queued the way sync queues a
/// copy it sees go, so the next pass takes the folder off a row that still
/// lists it (a pass may have added it while an undo was on its way).
fn move_copy(conn: &Connection, account_id: &AccountId, sent: &OutboxEntry) -> Result<()> {
    let (
        Some(source),
        Some(uidvalidity),
        Some(uid),
        Some(target),
        Some(placed_uidvalidity),
        Some(placed_uid),
    ) = (
        &sent.source_mailbox,
        sent.uidvalidity,
        sent.uid,
        &sent.target_mailbox,
        sent.placed_uidvalidity,
        sent.placed_uid,
    )
    else {
        return Ok(());
    };
    let copy = params![
        account_id.as_str(),
        crate::imap::escape_mailbox(source),
        uidvalidity,
        uid
    ];
    let (seen, flagged, keywords, source_id): (Option<bool>, Option<bool>, String, Option<String>) =
        conn.query_row(
            "SELECT seen, flagged, keywords, source_message_id FROM message_copies
             WHERE account_id = ?1 AND mailbox = ?2 AND uidvalidity = ?3 AND uid = ?4",
            copy,
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?
        .unwrap_or_default();
    conn.execute(
        "INSERT OR IGNORE INTO copy_orphans (account_id, message_id, folder)
         SELECT account_id, message_id, folder FROM message_copies
         WHERE account_id = ?1 AND mailbox = ?2 AND uidvalidity = ?3 AND uid = ?4",
        copy,
    )?;
    conn.execute(
        "DELETE FROM message_copies
         WHERE account_id = ?1 AND mailbox = ?2 AND uidvalidity = ?3 AND uid = ?4",
        copy,
    )?;
    let row_exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM messages WHERE account_id = ?1 AND message_id = ?2",
            params![account_id.as_str(), sent.message_id],
            |row| row.get(0),
        )
        .optional()?;
    // A queued chain can still carry a purged message to server Trash. Keep
    // the placed UID for the next move even when the local row is gone.
    if row_exists.is_none()
        && !crate::actions::folder_was_purged(
            conn,
            account_id,
            &sent.message_id,
            &sent.target_folder,
        )?
    {
        return Ok(());
    }
    // MOVE keeps the flags. The destination's MODSEQ comes from its mailbox.
    conn.execute(
        "INSERT INTO message_copies (account_id, mailbox, uidvalidity, uid, message_id, folder, seen, flagged, keywords, source_message_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(account_id, mailbox, uidvalidity, uid) DO NOTHING",
        params![
            account_id.as_str(),
            crate::imap::escape_mailbox(target),
            placed_uidvalidity,
            placed_uid,
            sent.message_id,
            crate::imap::folder_name(target),
            seen,
            flagged,
            keywords,
            sent.source_message_id.as_deref().or(source_id.as_deref()),
        ],
    )?;
    conn.execute(
        "UPDATE server_outbox
         SET source_mailbox = ?6, uidvalidity = ?7, uid = ?8, source_folder = ?9
         WHERE account_id = ?1 AND message_id = ?2 AND source_mailbox = ?3
           AND uidvalidity = ?4 AND uid = ?5 AND kind = 'keyword' AND state IN ('pending', 'done')",
        params![
            account_id.as_str(),
            sent.message_id,
            source,
            uidvalidity,
            uid,
            target,
            placed_uidvalidity,
            placed_uid,
            sent.target_folder
        ],
    )?;
    flags::follow_move(conn, account_id, sent)?;
    Ok(())
}

pub(crate) fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}
