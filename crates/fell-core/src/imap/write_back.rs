//! Replay of the write-back outbox ([`crate::outbox`]) on its own session.
//!
//! One pass loads the rows not yet applied and, only if there are any,
//! logs in on a [`WriteSession`] (never the read-only sync session). For
//! each source mailbox it sends `SELECT` and checks UIDVALIDITY. It sends
//! `UID MOVE` for moves and `UID STORE` for read and star changes.
//!
//! Before a row's first `UID MOVE`, replay records the target's UIDVALIDITY
//! and UIDNEXT (`STATUS`), then marks the row sent. When the reply is lost
//! or a tagged NO has no `COPYUID`, the server may have moved the message
//! without saying where. Replay rearms a MOVE only when it can account
//! for every destination allocation since dispatch and the original UID
//! remains in the source. A tagged OK from a server without UIDPLUS
//! settles the move without giving later writes a destination UID.
//! At the retry limit a confirmed source copy is restored in Fell.
//!
//! Refusals and inconclusive checks back off up to [`MAX_ATTEMPTS`].
//! A dropped connection ends the pass. An oversized line during recovery
//! counts as an inconclusive check. Moves keep their queue order
//! because a move can change a later write's UID. A refused STORE can
//! retry on its own. A STORE with an unknown outcome holds its copy until
//! replay can check what reached the server.
//!
//! An undo or dependent move uses the placement reported by the server
//! for its predecessor. Sync reconciles an uncertain move without using
//! the observed destination as authority for another write.

use std::collections::{HashMap, HashSet};
use std::ops::RangeInclusive;

use crate::Error;
use crate::account::AccountId;
use crate::folders::{FolderRole, FolderRoles};
use crate::outbox::{
    self, Capability, DropReason, DroppedWrite, MoveDependency, MoveSource, OutboxEntry,
    OutboxKind, Outcome, ReplayReport, Settled, drafts,
    flags::{self, FetchReason, Observation, Progress},
};
use crate::store::{Store, copies::CopyFlags};

use super::rfc822::{copy_message_id, draft_message_id, is_synthetic_message_id};
use super::session::{FlagReply, Placed, WriteError, WriteSession, quote_imap};
use super::{ImapConfig, listed_mailboxes};

mod labels;
mod trash;

/// Refusals (or "not on the server yet") before a row is dropped.
pub(crate) const MAX_ATTEMPTS: u32 = 5;
/// Wait before the next try, by attempts so far. The last one repeats.
const BACKOFF_SECS: [i64; 5] = [10, 30, 120, 600, 1800];
/// Inconclusive checks are independent of explicit APPEND refusals.
pub(super) const MAX_APPEND_CHECKS: u32 = 5;
pub(crate) const RECOVERY_UID_LIMIT: usize = 500;
const RECOVERY_HEADER_BATCH: usize = 100;
const UNCONFIRMED_MOVE: &str = "Could not confirm the move";

/// The closed range of UIDs allocated between two UIDNEXT observations.
fn recovery_uid_range(first: u32, next: u32) -> Option<RangeInclusive<u32>> {
    (first != 0 && next > first && next - first <= RECOVERY_UID_LIMIT as u32)
        .then(|| first..=next - 1)
}

/// Send every outbox row that is due. Returns what was sent and dropped.
/// A connection that fails part way is in [`ReplayReport::interrupted`];
/// what was settled before it stays settled.
#[cfg(test)]
pub(super) fn replay_with(
    config: &ImapConfig,
    account_id: &AccountId,
    store: &Store,
    write_back: bool,
    append_sent: bool,
    before_send: &dyn Fn(),
) -> crate::Result<ReplayReport> {
    replay_bound(
        config,
        account_id,
        store,
        write_back,
        append_sent,
        before_send,
        None,
    )
}

pub(super) fn replay_bound(
    config: &ImapConfig,
    account_id: &AccountId,
    store: &Store,
    write_back: bool,
    append_sent: bool,
    before_send: &dyn Fn(),
    expected: Option<&crate::AccountConfig>,
) -> crate::Result<ReplayReport> {
    // A second pass must not check for absence while a MOVE is on the wire.
    let guard = store.try_lock_mailbox_operation(".write-back")?;
    if guard.is_none() && store.db_path().is_some() {
        return Ok(ReplayReport::default());
    }
    let verified = if let Some(config_file) = expected
        && outbox::endpoint::can_resume(store, config_file)?
    {
        let mut connection = ReplayConnection::open(config)?;
        let server = store.observe_imap_server(config_file)?;
        resume_held(&mut connection.session, store, config_file, &server)?;
        Some(connection)
    } else {
        None
    };
    let mut entries = outbox::unfinished(store, account_id, write_back, expected)?;
    if !append_sent {
        entries.retain(|entry| entry.kind != OutboxKind::AppendSent);
    }
    let mut report = ReplayReport::default();
    if entries.is_empty() {
        return Ok(report);
    }
    let now = outbox::now_unix();
    if entries.iter().all(|entry| entry.retry_unix > now) {
        report.waiting = entries.len();
        return Ok(report);
    }
    let mut pass = Pass {
        store,
        account_id,
        now,
        entries: &entries,
        settled: vec![false; entries.len()],
        held_moves: HashMap::new(),
        unconfirmed_stores: HashMap::new(),
        listing: None,
        append_roles: FolderRoles::default(),
        overrides: &config.folder_overrides,
        selected: None,
        uncleared_trash: entries
            .iter()
            .filter(|entry| entry.owns_trash_mark())
            .map(|entry| entry.id)
            .collect(),
        before_send,
        report: &mut report,
    };
    let result = match verified.map_or_else(|| ReplayConnection::open(config), Ok) {
        Ok(mut connection) => {
            if let Some(config) = expected
                && !store.imap_server_matches(config)?
            {
                // Bind the authenticated endpoint, then reload the queue
                // before sending any writes.
                store.observe_imap_server(config)?;
                return Ok(ReplayReport::default());
            }
            // Replay can disconnect or leave a Trash delete mark behind.
            // Enter it with LOGOUT disabled until the outcome is known.
            connection.logout = false;
            let result = pass.run(config, &mut connection.session);
            connection.logout = !matches!(
                &result,
                Err(Stop::Connection(_) | Stop::Store(_) | Stop::AppendCheckDisconnected(_))
            ) && pass.safe_to_logout();
            result
        }
        Err(err)
            if entries
                .iter()
                .any(|entry| entry.kind.is_append() && entry.retry_unix <= now) =>
        {
            let note = err.to_string();
            for (index, entry) in entries.iter().enumerate() {
                if entry.kind.is_append() && entry.retry_unix <= now {
                    let guard = store.try_lock_mailbox_operation(".append-sent")?;
                    if (guard.is_none() && store.db_path().is_some())
                        || outbox::pending_append(store, entry)?.is_none()
                    {
                        continue;
                    }
                    match pass.retry_append(index, &note, AppendRetry::Deferred) {
                        Ok(()) => {}
                        Err(Stop::Store(error)) => return Err(error),
                        Err(_) => break,
                    }
                }
            }
            Err(Stop::Connection(err))
        }
        Err(err) => return Err(err),
    };
    let settled = pass.settled.iter().filter(|done| **done).count();
    match result {
        Ok(()) => {}
        Err(Stop::Store(err)) => return Err(err),
        Err(
            Stop::AppendRetry(message)
            | Stop::AppendRefused(message)
            | Stop::DraftCleanupRefused(message)
            | Stop::DraftAppendUnavailable(message)
            | Stop::DraftCleanupBlocked(message)
            | Stop::AppendCheck(message)
            | Stop::AppendFolderReset(message),
        ) => {
            return Err(Error::Backend(message));
        }
        Err(
            Stop::Connection(err)
            | Stop::AppendCheckDisconnected(err)
            | Stop::DraftCleanupDisconnected(err)
            | Stop::TrashDisconnected(err),
        ) => {
            report.interrupted = Some(err.to_string());
        }
        // Write-back was turned off by another process mid-pass.
        Err(Stop::Stale) => {}
    }
    report.waiting = entries.len() - settled;
    Ok(report)
}

struct ReplayConnection {
    session: WriteSession,
    logout: bool,
}

impl ReplayConnection {
    fn open(config: &ImapConfig) -> crate::Result<Self> {
        Ok(Self {
            session: WriteSession::open(config)?,
            logout: true,
        })
    }
}

impl Drop for ReplayConnection {
    fn drop(&mut self) {
        if self.logout {
            self.session.logout();
        }
    }
}

fn resume_held(
    session: &mut WriteSession,
    store: &Store,
    config: &crate::AccountConfig,
    server: &str,
) -> crate::Result<()> {
    let mut observed = HashMap::new();
    for row in outbox::endpoint::resumable(store, config, server)? {
        let (source_epoch, target_epoch) = outbox::endpoint::resume_epochs(store, &row)?;
        let source = row.source_mailbox.as_deref().zip(source_epoch);
        let target = row.target_mailbox.as_deref().zip(target_epoch);
        if source.is_none() && (row.uid.is_some() || target.is_none()) {
            continue;
        }
        let mut matches = true;
        let mut checked = true;
        for (mailbox, expected) in source.into_iter().chain(target) {
            let validity = match observed.entry(mailbox.to_owned()) {
                std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let actual = match session.select(mailbox) {
                        Ok(validity) => Some(validity),
                        Err(WriteError::Refused(_)) => None,
                        Err(WriteError::Connection(error)) => return Err(error),
                    };
                    *entry.insert(actual)
                }
            };
            checked &= validity.is_some();
            matches &= validity == Some(expected);
        }
        if checked {
            outbox::endpoint::resume_verified(store, config, server, &row, matches)?;
        }
    }
    Ok(())
}

pub(crate) fn requeue_held_writes(
    config: &crate::AccountConfig,
    store: &Store,
) -> crate::Result<crate::HeldResend> {
    if !config.write_back {
        return Ok(crate::HeldResend::default());
    }
    let guard = store.try_lock_mailbox_operation(".write-back")?;
    if guard.is_none() && store.db_path().is_some() {
        return Err(Error::Backend(
            "Mail changes are already syncing. Try again shortly.".into(),
        ));
    }
    let account = AccountId(config.id.clone());
    let rows = outbox::endpoint::held(store, &account)?;
    if rows.is_empty() {
        return Ok(crate::HeldResend::default());
    }
    let imap = config.imap_config()?;
    let mut session = WriteSession::open(&imap)?;
    store.observe_imap_server(config)?;
    let listed = session.list()?;
    let roles = FolderRoles::detect(&listed_mailboxes(&listed), &imap.folder_overrides);
    let exact = |folder: &str| {
        listed
            .iter()
            .find(|item| item.decoded == folder)
            .map(|item| item.raw.as_str())
    };
    let by_role = |role| match role {
        FolderRole::Archive => exact(roles.archive_name()),
        _ => roles.get(role).and_then(|folder| exact(&folder.name)),
    };
    let mailbox = |folder: &str, original_role: Option<FolderRole>| {
        exact(folder)
            .or_else(|| {
                roles
                    .iter()
                    .find(|role| role.name.eq_ignore_ascii_case(folder))
                    .and_then(|role| exact(&role.name))
            })
            .or_else(|| {
                listed
                    .iter()
                    .find(|item| item.decoded.eq_ignore_ascii_case(folder))
                    .map(|item| item.raw.as_str())
            })
            .or_else(|| original_role.and_then(by_role))
            .or_else(|| {
                FolderRole::ALL
                    .into_iter()
                    .find(|role| role.default_name().eq_ignore_ascii_case(folder))
                    .and_then(by_role)
            })
    };
    let mut result = crate::HeldResend::default();
    for row in rows {
        if row.error == outbox::UNIDENTIFIED_SPLIT_MOVE
            || (row.reverses.is_some() && row.kind != OutboxKind::Move)
            || !matches!(
                row.kind,
                OutboxKind::Move | OutboxKind::Seen | OutboxKind::Flagged | OutboxKind::Keyword
            )
        {
            continue;
        }
        if row.kind == OutboxKind::Move && (row.follows_move.is_some() || row.reverses.is_some()) {
            let target = mailbox(&row.target_folder, row.target_role);
            use outbox::endpoint::DependentMove;
            match outbox::endpoint::requeue_dependent_move(store, config, &row, target)? {
                DependentMove::Queued => result.queued.push(row.id),
                DependentMove::Unconfirmed => {
                    result.unconfirmed += 1;
                    if row.reverses.is_some() {
                        crate::diagnostic!(WARN, "IMAP MOVE undo unconfirmed");
                    } else {
                        crate::diagnostic!(WARN, "IMAP MOVE follow-on unconfirmed");
                    }
                }
                DependentMove::Unchanged => {}
            }
            continue;
        }
        let original = if row.kind == OutboxKind::Move {
            outbox::move_message_id(store.connection(), &account, &row)?
        } else {
            row.message_id.clone()
        };
        if is_synthetic_message_id(&original) {
            continue;
        }
        let Some(source) = mailbox(&row.source_folder, None) else {
            continue;
        };
        let target = (row.kind == OutboxKind::Move)
            .then(|| mailbox(&row.target_folder, row.target_role))
            .flatten();
        if row.kind == OutboxKind::Move && (target.is_none() || target == Some(source)) {
            continue;
        }
        match locate_for_resend(&mut session, source, &original) {
            Ok(Some((validity, uid))) => {
                if outbox::endpoint::requeue(
                    store,
                    config,
                    &row,
                    (source, validity, uid),
                    target,
                    &original,
                )? {
                    result.queued.push(row.id);
                }
            }
            Ok(None) | Err(WriteError::Refused(_)) => {}
            Err(WriteError::Connection(error)) => return Err(error),
        }
    }
    session.logout();
    Ok(result)
}

fn locate_for_resend(
    session: &mut WriteSession,
    mailbox: &str,
    id: &str,
) -> Result<Option<(u32, u32)>, WriteError> {
    let validity = session.select(mailbox)?;
    let candidates = session.search_message_id(id, RECOVERY_UID_LIMIT, None)?;
    let mut found = None;
    for batch in candidates.chunks(RECOVERY_HEADER_BATCH) {
        for (uid, header) in session.uid_fetch_message_ids(batch)? {
            if batch.binary_search(&uid).is_ok()
                && copy_message_id(mailbox, validity, uid, &header, false).as_str() == id
                && found.replace(uid).is_some()
            {
                return Ok(None);
            }
        }
    }
    Ok(found.map(|uid| (validity, uid)))
}

enum Stop {
    Connection(Error),
    Store(Error),
    AppendRetry(String),
    AppendRefused(String),
    DraftCleanupRefused(String),
    DraftAppendUnavailable(String),
    DraftCleanupBlocked(String),
    DraftCleanupDisconnected(Error),
    /// Retry unrelated rows on a fresh session.
    TrashDisconnected(Error),
    AppendCheck(String),
    AppendFolderReset(String),
    AppendCheckDisconnected(Error),
    /// The row is no longer in this write-back generation: send nothing more.
    Stale,
}

fn append_check_error(error: WriteError) -> Stop {
    match error {
        WriteError::Refused(message) => Stop::AppendCheck(message),
        WriteError::Connection(error @ Error::ImapLineLimit { .. }) => {
            Stop::AppendCheckDisconnected(error)
        }
        WriteError::Connection(error) => Stop::Connection(error),
    }
}

fn draft_cleanup_error(error: WriteError) -> Stop {
    match error {
        WriteError::Refused(message) => Stop::DraftCleanupRefused(message),
        WriteError::Connection(error) => Stop::DraftCleanupDisconnected(error),
    }
}

enum AppendRetry {
    Deferred,
    Refused,
    CleanupRefused,
    Inconclusive { checks: u32 },
}

enum MoveHold {
    /// An earlier MOVE can change which copy a later write should use.
    EarlierMove,
    /// A MOVE needs the copy with an unconfirmed STORE. Other copies can write.
    StoreRecovery,
}

impl From<Error> for Stop {
    fn from(err: Error) -> Self {
        Self::Store(err)
    }
}

struct Pass<'a> {
    store: &'a Store,
    account_id: &'a AccountId,
    now: i64,
    entries: &'a [OutboxEntry],
    /// Rows that reached Done or Dropped in this pass.
    settled: Vec<bool>,
    held_moves: HashMap<String, MoveHold>,
    /// Mailbox, UIDVALIDITY, and UID of each STORE still being confirmed.
    unconfirmed_stores: HashMap<String, HashSet<(u32, u32)>>,
    /// Folder name → raw mailbox name, from LIST when first needed.
    listing: Option<HashMap<String, String>>,
    append_roles: FolderRoles,
    overrides: &'a [(FolderRole, String)],
    /// The mailbox selected now and its UIDVALIDITY.
    selected: Option<(String, u32)>,
    /// Rows whose UID Fell may have marked, including cleanup in backoff.
    uncleared_trash: HashSet<i64>,
    before_send: &'a dyn Fn(),
    report: &'a mut ReplayReport,
}

impl Pass<'_> {
    fn run(&mut self, config: &ImapConfig, session: &mut WriteSession) -> Result<(), Stop> {
        // Whether the user hears of it is up to the status line's report
        // (`outbox::report_for_status`): that notice is said once.
        let mut visited = vec![false; self.entries.len()];
        let has_move = session.has_move();
        outbox::observe_uidplus(
            self.store.connection(),
            self.account_id,
            session.has_uidplus(),
            session.has_uid_expunge(),
        )?;
        if has_move {
            outbox::note_capability_missing(self.store, self.account_id, Capability::Move, false)?;
        } else {
            for (index, entry) in self.entries.iter().enumerate() {
                if entry.kind == OutboxKind::Move && !entry.sent && entry.retry_unix <= self.now {
                    self.drop_row(index, DropReason::NoMove, "server has no MOVE")?;
                    visited[index] = true;
                }
            }
            self.held_moves.clear();
        }
        let mut disconnected = None;
        for index in 0..self.entries.len() {
            let entry = &self.entries[index];
            if visited[index] || (!has_move && entry.kind == OutboxKind::Move && !entry.sent) {
                continue;
            }
            visited[index] = true;
            if disconnected.is_some() && entry.retry_unix <= self.now {
                *session = WriteSession::open(config).map_err(Stop::Connection)?;
                self.selected = None;
                disconnected = None;
            }
            let held_move = self.held_moves.get(&entry.message_id);
            match entry.kind {
                OutboxKind::Move if held_move.is_some() => {}
                OutboxKind::Move if entry.retry_unix > self.now => {
                    self.held_moves
                        .insert(entry.message_id.clone(), MoveHold::EarlierMove);
                }
                OutboxKind::Move => self.replay_move(session, index, &mut visited)?,
                OutboxKind::AppendSent | OutboxKind::AppendDraft | OutboxKind::DeleteDraft => {
                    if entry.retry_unix <= self.now {
                        self.replay_append(session, index)?;
                    }
                }
                OutboxKind::UnflagTrash => {
                    if entry.retry_unix <= self.now {
                        match self.replay_trash_cleanup(session, index, entry, None) {
                            Err(Stop::TrashDisconnected(error)) => disconnected = Some(error),
                            result => result?,
                        }
                    }
                }
                _ if matches!(held_move, Some(MoveHold::EarlierMove)) => {}
                OutboxKind::Expunge => {
                    if entry.retry_unix <= self.now {
                        match self.replay_expunge(session, index) {
                            Err(Stop::TrashDisconnected(error)) => disconnected = Some(error),
                            result => result?,
                        }
                    }
                    if !self.settled[index] {
                        self.held_moves
                            .insert(entry.message_id.clone(), MoveHold::EarlierMove);
                    }
                }
                OutboxKind::Seen | OutboxKind::Flagged => self.replay_flag(session, index)?,
                OutboxKind::Keyword | OutboxKind::BridgeLabel => {
                    self.replay_label(session, index)?;
                    if !self.settled[index] {
                        self.held_moves
                            .insert(entry.message_id.clone(), MoveHold::EarlierMove);
                    }
                }
            }
        }
        disconnected.map_or(Ok(()), |error| Err(Stop::Connection(error)))
    }

    fn safe_to_logout(&self) -> bool {
        !self.entries.iter().any(|entry| {
            self.uncleared_trash.contains(&entry.id)
                && self.selected.as_ref().is_none_or(|(mailbox, _)| {
                    entry.source_mailbox.as_deref() == Some(mailbox.as_str())
                })
        })
    }

    fn replay_append(&mut self, session: &mut WriteSession, index: usize) -> Result<(), Stop> {
        // Serialize recovery and transfer across app processes. Recheck the
        // row once we have the lock: another pass may already have sent it.
        let guard = self.store.try_lock_mailbox_operation(".append-sent")?;
        if guard.is_none() && self.store.db_path().is_some() {
            return Ok(());
        }
        let entry = &self.entries[index];
        let mut draft = if entry.kind == OutboxKind::AppendSent {
            None
        } else {
            let Some(draft) = drafts::pending(self.store, entry)? else {
                return Ok(());
            };
            Some(draft)
        };
        // Bridge can resolve a Drafts APPEND to a matching message that is
        // being sent over SMTP. Keep uploads and Send mutually exclusive.
        let _draft_guard = if let Some(pending_draft) = &draft
            && entry.kind == OutboxKind::AppendDraft
            && pending_draft.can_append
        {
            let guard = self.store.try_lock_draft_upload(&pending_draft.draft_id)?;
            if guard.is_none() && self.store.db_path().is_some() {
                return Ok(());
            }
            let Some(locked_draft) = drafts::pending(self.store, entry)? else {
                return Ok(());
            };
            draft = Some(locked_draft);
            guard
        } else {
            None
        };
        let pending = if entry.kind.is_append() {
            let Some(pending) = outbox::pending_append(self.store, entry)? else {
                return Ok(());
            };
            Some(pending)
        } else {
            None
        };
        let checks = pending.as_ref().map_or(0, |pending| pending.checks);
        let result = self.write_compose_copy(session, entry, pending.as_ref(), draft.as_ref());
        match result {
            Ok(changed) => {
                if changed {
                    self.report.sent += 1;
                    self.report.draft_append_recovered |= entry.kind == OutboxKind::AppendDraft
                        && (!entry.error.is_empty()
                            || draft
                                .as_ref()
                                .is_some_and(|draft| draft.supersedes_uncertain));
                    self.settled[index] = true;
                }
                Ok(())
            }
            Err(Stop::Connection(err)) => {
                self.retry_append(index, &err.to_string(), AppendRetry::Deferred)?;
                Err(Stop::Connection(err))
            }
            Err(Stop::AppendRetry(message)) => {
                self.retry_append(index, &message, AppendRetry::Deferred)
            }
            Err(Stop::AppendRefused(message)) => {
                self.retry_append(index, &message, AppendRetry::Refused)
            }
            Err(Stop::DraftCleanupDisconnected(error)) => {
                self.retry_append(index, &error.to_string(), AppendRetry::CleanupRefused)?;
                Err(Stop::Connection(error))
            }
            Err(Stop::DraftCleanupRefused(message)) => {
                self.retry_append(index, &message, AppendRetry::CleanupRefused)
            }
            Err(Stop::DraftAppendUnavailable(message)) => {
                self.drop_row(index, DropReason::DraftAppendUnavailable, &message)
            }
            Err(Stop::DraftCleanupBlocked(message)) => self.drop_draft_cleanup(index, &message),
            Err(Stop::AppendCheck(message)) => {
                self.retry_append(index, &message, AppendRetry::Inconclusive { checks })
            }
            Err(Stop::AppendFolderReset(message)) => {
                self.drop_row(index, DropReason::FolderReset, &message)
            }
            Err(Stop::AppendCheckDisconnected(err)) => {
                self.retry_append(
                    index,
                    &err.to_string(),
                    AppendRetry::Inconclusive { checks },
                )?;
                Err(Stop::Connection(err))
            }
            Err(stop) => Err(stop),
        }
    }

    fn write_compose_copy(
        &mut self,
        session: &mut WriteSession,
        entry: &OutboxEntry,
        pending: Option<&outbox::PendingAppend>,
        draft: Option<&drafts::Pending>,
    ) -> Result<bool, Stop> {
        let Some(draft) = draft else {
            self.append(session, entry, pending.expect("Sent APPEND payload"), true)?;
            return Ok(outbox::complete_append(self.store, entry)?);
        };
        let mut conflict = false;
        if entry.kind == OutboxKind::DeleteDraft {
            if let Some(copy) = &draft.current {
                self.select_draft_cleanup(session, copy)?;
                self.delete_draft_copy(session, entry, copy)?;
            }
        } else {
            let placed = if let Some(placed) = &draft.placed {
                Some(placed.clone())
            } else {
                let placed = self.append(
                    session,
                    entry,
                    pending.expect("Drafts APPEND payload"),
                    draft.can_append,
                )?;
                if let Some(copy) = &placed {
                    if !drafts::placed(self.store, entry, copy)? {
                        return Err(Stop::Stale);
                    }
                    self.report.draft_copy_placed = true;
                }
                placed
            };
            if let Some(copy) = &draft.current
                && let Some(placed) = placed.as_ref().filter(|placed| *placed != copy)
            {
                self.select_draft_cleanup(session, copy)?;
                let old_deleted = match session.keyword(copy.uid, "\\Deleted") {
                    Ok(deleted) => deleted,
                    Err(WriteError::Refused(_)) => None,
                    Err(error) => return Err(draft_cleanup_error(error)),
                };
                // An empty or unusable FETCH is insufficient proof of absence.
                let old_exists = old_deleted.is_some()
                    || !session
                        .search_uid_range(copy.uid, copy.uid, 1)
                        .map_err(draft_cleanup_error)?
                        .is_empty();
                if !old_exists || old_deleted == Some(true) {
                    conflict = match Self::has_draft_conflict(
                        session,
                        copy,
                        placed,
                        draft.current_message_id.as_deref(),
                    ) {
                        Ok(found) => found,
                        // The lookup only informs the marker. A refused
                        // lookup does not hold up a confirmed upload.
                        Err(WriteError::Refused(_)) => false,
                        Err(error) => return Err(draft_cleanup_error(error)),
                    };
                }
                if old_exists {
                    self.delete_draft_copy(session, entry, copy)?;
                }
            }
        }
        let changed = drafts::finish(self.store, entry, conflict)?;
        if changed {
            self.report.draft_copy_placed |= conflict;
            crate::diagnostic!(DEBUG, "Server draft write completed");
        }
        Ok(changed)
    }

    fn select_draft_cleanup(
        &mut self,
        session: &mut WriteSession,
        copy: &drafts::Copy,
    ) -> Result<(), Stop> {
        self.selected = None;
        let validity = session.select(&copy.mailbox).map_err(draft_cleanup_error)?;
        self.selected = Some((copy.mailbox.clone(), validity));
        if validity != copy.validity {
            return Err(Stop::DraftCleanupBlocked(
                "Drafts mailbox reset before cleanup".into(),
            ));
        }
        Ok(())
    }

    /// The previous UID is gone or marked deleted. Recognize another revision
    /// by the exact earlier Message-ID on a newer, live UID in the same epoch.
    fn has_draft_conflict(
        session: &mut WriteSession,
        old: &drafts::Copy,
        placed: &drafts::Copy,
        message_id: Option<&str>,
    ) -> Result<bool, WriteError> {
        let Some(id) = message_id.filter(|id| !id.is_empty() && !is_synthetic_message_id(id))
        else {
            return Ok(false);
        };
        if placed.mailbox != old.mailbox || placed.validity != old.validity || placed.uid <= old.uid
        {
            return Ok(false);
        }
        let mut candidates = session.search_message_id(id, RECOVERY_UID_LIMIT, None)?;
        candidates.retain(|uid| *uid > old.uid && *uid != placed.uid);
        for batch in candidates.chunks(RECOVERY_HEADER_BATCH) {
            for (uid, headers) in session.uid_fetch_message_ids(batch)? {
                if batch.binary_search(&uid).is_ok()
                    && draft_message_id(&headers).as_deref() == Some(id)
                    && session.keyword(uid, "\\Deleted")? == Some(false)
                {
                    return Ok(session.keyword(placed.uid, "\\Deleted")? == Some(false));
                }
            }
        }
        Ok(false)
    }

    fn delete_draft_copy(
        &self,
        session: &mut WriteSession,
        entry: &OutboxEntry,
        copy: &drafts::Copy,
    ) -> Result<(), Stop> {
        if !session.has_uid_expunge() {
            return Err(Stop::DraftCleanupBlocked(
                drafts::DRAFT_DELETE_UNAVAILABLE.into(),
            ));
        }
        let uid = copy.uid;
        let cleanup = |session: &mut WriteSession| {
            if drafts::pending(self.store, entry)?.is_none() {
                return Err(Stop::Stale);
            }
            if entry.kind == OutboxKind::DeleteDraft && !drafts::begin_delete(self.store, entry)? {
                return Err(Stop::Stale);
            }
            session.mark_deleted(uid).map_err(draft_cleanup_error)?;
            if drafts::pending(self.store, entry)?.is_none() {
                return Err(Stop::Stale);
            }
            session.expunge_uid(uid).map_err(draft_cleanup_error)
        };
        match cleanup(session) {
            Ok(()) if entry.kind == OutboxKind::DeleteDraft => {
                // A tagged OK is not proof that this UID left Drafts.
                if session
                    .search_uid_range(uid, uid, 1)
                    .map_err(draft_cleanup_error)?
                    .is_empty()
                {
                    Ok(())
                } else {
                    Err(Stop::DraftCleanupRefused(
                        "Drafts still lists the UID after expunge".into(),
                    ))
                }
            }
            // A server may refuse STORE or EXPUNGE after someone already
            // removed the UID. Only an explicit empty listing settles it.
            Err(Stop::DraftCleanupRefused(_))
                if session
                    .search_uid_range(uid, uid, 1)
                    .is_ok_and(|uids| uids.is_empty()) =>
            {
                Ok(())
            }
            result => result,
        }
    }

    fn append(
        &mut self,
        session: &mut WriteSession,
        entry: &OutboxEntry,
        pending: &outbox::PendingAppend,
        may_append: bool,
    ) -> Result<Option<drafts::Copy>, Stop> {
        let draft = entry.kind == OutboxKind::AppendDraft;
        let mime = pending.mime.as_deref().filter(|_| may_append);
        let role = if draft {
            FolderRole::Drafts
        } else {
            FolderRole::Sent
        };
        let (mailbox, bound) = if let Some(mailbox) = &pending.sent_to {
            // Refresh the selected UID state before checking for the copy.
            self.selected = None;
            let (validity, next) = session
                .select_with_next(mailbox)
                .map_err(append_check_error)?;
            self.selected = Some((mailbox.clone(), validity));
            let next = next.unwrap_or_default();
            if let Some(uid) = Self::check_append(session, entry, pending, mailbox, validity, next)?
            {
                return Ok(Some(drafts::Copy {
                    mailbox: mailbox.clone(),
                    validity,
                    uid,
                }));
            }
            (mailbox.clone(), (validity, next))
        } else {
            self.load_listing(session)?;
            if mime.is_none() {
                return Ok(None);
            }
            let mailbox = self
                .append_roles
                .get(role)
                .map(|folder| folder.raw.clone())
                .ok_or_else(|| Stop::AppendRetry(format!("no {} mailbox", role.default_name())))?;
            let bound = if self
                .selected
                .as_ref()
                .is_some_and(|(name, _)| name == &mailbox)
            {
                self.selected = None;
                match session.select_with_next(&mailbox) {
                    Ok((validity, next)) => {
                        self.selected = Some((mailbox.clone(), validity));
                        (validity, next.unwrap_or_default())
                    }
                    Err(WriteError::Refused(message)) => return Err(Stop::AppendRetry(message)),
                    Err(WriteError::Connection(err)) => return Err(Stop::Connection(err)),
                }
            } else {
                match session.status(&mailbox) {
                    Ok(bound) => bound,
                    Err(WriteError::Refused(message)) => return Err(Stop::AppendRetry(message)),
                    Err(WriteError::Connection(err)) => return Err(Stop::Connection(err)),
                }
            };
            (mailbox, bound)
        };
        let Some(mime) = mime else {
            return Ok(None);
        };
        if draft && !session.has_uid_expunge() {
            return Err(Stop::DraftAppendUnavailable(
                drafts::DRAFT_APPEND_UNAVAILABLE.into(),
            ));
        }
        // Never send without a bound that recovery can use if the reply is lost.
        if bound.1 == 0 {
            return Err(Stop::AppendRetry(
                "Sent UIDNEXT could not be verified".into(),
            ));
        }
        let quoted_mailbox = quote_imap(&mailbox).map_err(Stop::AppendRetry)?;
        (self.before_send)();
        if !outbox::mark_append_sent(self.store, entry, &mailbox, bound)? {
            return Err(Stop::Stale);
        }
        match session.append(&quoted_mailbox, mime, draft) {
            Ok(_) if !draft => Ok(None),
            Ok(Some((validity, uid))) if validity != bound.0 || uid >= bound.1 => {
                Ok(Some(drafts::Copy {
                    mailbox,
                    validity,
                    uid,
                }))
            }
            Ok(_) => {
                // Without APPENDUID use the same bounded lookup as a lost
                // reply. Do not send again from this acknowledged write.
                let Some(marked) = outbox::pending_append(self.store, entry)? else {
                    return Err(Stop::Stale);
                };
                self.selected = None;
                let (validity, next) = session
                    .select_with_next(&mailbox)
                    .map_err(append_check_error)?;
                self.selected = Some((mailbox.clone(), validity));
                let uid = Self::check_append(
                    session,
                    entry,
                    &marked,
                    &mailbox,
                    validity,
                    next.unwrap_or_default(),
                )?
                .ok_or_else(|| {
                    Stop::AppendCheck("Drafts APPENDUID could not be verified".into())
                })?;
                Ok(Some(drafts::Copy {
                    mailbox,
                    validity,
                    uid,
                }))
            }
            Err(WriteError::Refused(message)) => Err(Stop::AppendRefused(message)),
            Err(WriteError::Connection(error)) => Err(Stop::Connection(error)),
        }
    }

    /// The matching UID, or None when it is safe to APPEND again.
    fn check_append(
        session: &mut WriteSession,
        entry: &OutboxEntry,
        pending: &outbox::PendingAppend,
        mailbox: &str,
        validity: u32,
        next: u32,
    ) -> Result<Option<u32>, Stop> {
        let sent = entry.kind == OutboxKind::AppendSent;
        let sent_reset = sent && (pending.validity == 0 || validity != pending.validity);
        let candidates = session
            .search_message_id(&entry.message_id, RECOVERY_UID_LIMIT, None)
            .map_err(append_check_error)?;
        if !candidates.is_empty() {
            let (found, complete) = Self::check_append_headers(
                session,
                entry.message_id.as_str(),
                mailbox,
                validity,
                &candidates,
            )?;
            if found.is_some() && (!sent_reset || complete) {
                return Ok(found);
            }
            if !sent_reset {
                return Err(Stop::AppendCheck(
                    "APPEND Message-ID check found no exact match".into(),
                ));
            }
        }
        // An exact header can confirm the existing copy in the new epoch.
        // The old allocation bound cannot authorize a new APPEND there.
        if sent_reset {
            return Err(Stop::AppendFolderReset(
                "Sent mailbox reset while filing was unconfirmed".into(),
            ));
        }
        if pending.validity != 0 && validity != pending.validity {
            return Ok(None);
        }
        if pending.next == 0 || next < pending.next {
            return Err(Stop::AppendCheck(
                "APPEND UIDNEXT could not be verified".into(),
            ));
        }
        if next == pending.next {
            // A successful APPEND allocates a UID even if it is expunged later.
            return Ok(None);
        }
        let Some(range) = recovery_uid_range(pending.next, next) else {
            return Err(Stop::AppendCheck(
                "APPEND UID range is too large to verify".into(),
            ));
        };
        // UIDNEXT may also advance for unrelated arrivals. List the existing
        // UIDs in the closed range so gaps are distinguished from missing
        // FETCH responses, and check every header before sending again.
        let uids = session
            .search_uid_range(*range.start(), *range.end(), RECOVERY_UID_LIMIT)
            .map_err(append_check_error)?;
        let (found, complete) = Self::check_append_headers(
            session,
            entry.message_id.as_str(),
            mailbox,
            validity,
            &uids,
        )?;
        if found.is_some() || (complete && !sent) {
            return Ok(found);
        }
        let message = if complete {
            // UIDNEXT remembers every allocation, even one that was later
            // expunged. An empty range cannot prove the write never happened.
            "Sent copy could not be confirmed after UIDNEXT advanced"
        } else {
            "APPEND UID range had missing headers"
        };
        Err(Stop::AppendCheck(message.into()))
    }

    fn check_append_headers(
        session: &mut WriteSession,
        message_id: &str,
        mailbox: &str,
        validity: u32,
        uids: &[u32],
    ) -> Result<(Option<u32>, bool), Stop> {
        let mut complete = true;
        let mut found = None;
        // search_uid_range returns UIDs in ascending order from search_uids.
        for batch in uids.chunks(RECOVERY_HEADER_BATCH) {
            let headers = session
                .uid_fetch_message_ids(batch)
                .map_err(append_check_error)?;
            let returned: HashSet<_> = headers.iter().map(|(uid, _)| *uid).collect();
            for (uid, bytes) in headers {
                if batch.binary_search(&uid).is_ok()
                    && copy_message_id(mailbox, validity, uid, &bytes, false).as_str() == message_id
                    && found.replace(uid).is_some_and(|prev| prev != uid)
                {
                    return Ok((None, false));
                }
            }
            complete &= batch.iter().all(|uid| returned.contains(uid));
        }
        Ok((found, complete))
    }

    fn retry_append(
        &mut self,
        index: usize,
        message: &str,
        retry: AppendRetry,
    ) -> Result<(), Stop> {
        let entry = &self.entries[index];
        let message = if entry.kind == OutboxKind::AppendSent {
            message
        } else {
            match retry {
                AppendRetry::Deferred => {
                    crate::diagnostic!(WARN, "Server draft upload was interrupted");
                }
                AppendRetry::Refused => {
                    crate::diagnostic!(WARN, "The server refused the draft upload");
                }
                AppendRetry::CleanupRefused => {
                    crate::diagnostic!(WARN, "Could not remove the previous server draft copy");
                }
                AppendRetry::Inconclusive { .. } => {
                    crate::diagnostic!(WARN, "Could not verify the previous server draft upload");
                }
            }
            "Drafts write could not be confirmed"
        };
        let attempts = match retry {
            AppendRetry::Deferred | AppendRetry::Refused | AppendRetry::CleanupRefused => {
                entry.attempts
            }
            AppendRetry::Inconclusive { checks } => checks,
        };
        match retry {
            AppendRetry::Refused if attempts + 1 >= MAX_ATTEMPTS => {
                return self.drop_row(index, DropReason::Refused, message);
            }
            AppendRetry::CleanupRefused if attempts + 1 >= MAX_ATTEMPTS => {
                return self.drop_draft_cleanup(index, message);
            }
            AppendRetry::Inconclusive { checks }
                if attempts + 1 >= MAX_APPEND_CHECKS && entry.kind == OutboxKind::AppendDraft =>
            {
                match outbox::settle(
                    self.store,
                    self.account_id,
                    entry,
                    None,
                    None,
                    Outcome::Dropped {
                        error: message,
                        notice: Some(DropReason::UnconfirmedAppend),
                        draft_cleanup: false,
                        draft_lookup: Some((checks, MAX_APPEND_CHECKS)),
                    },
                )? {
                    Settled::Stale => return Err(Stop::Stale),
                    Settled::Recorded => {
                        self.note_drop(index, DropReason::UnconfirmedAppend);
                        self.settled[index] = true;
                    }
                    Settled::Retired => self.settled[index] = true,
                    _ => {}
                }
                return Ok(());
            }
            AppendRetry::Inconclusive { .. } if attempts + 1 >= MAX_APPEND_CHECKS => {
                return self.drop_row(index, DropReason::UnconfirmedAppend, message);
            }
            _ => {}
        }
        let wait = BACKOFF_SECS[(attempts as usize).min(BACKOFF_SECS.len() - 1)];
        let refused = matches!(retry, AppendRetry::Refused);
        match outbox::settle(
            self.store,
            self.account_id,
            entry,
            None,
            None,
            Outcome::Retry {
                error: message,
                retry_unix: self.now + wait,
                // Cleanup follows a confirmed APPEND. Keep its sent
                // marker so queueing a later revision cannot cancel it.
                counts: refused || matches!(retry, AppendRetry::CleanupRefused),
                refused,
                append_check: matches!(retry, AppendRetry::Inconclusive { .. }),
            },
        )? {
            Settled::Recorded => {
                self.report.sent_append_delayed |=
                    entry.kind == OutboxKind::AppendSent && entry.error.is_empty();
                self.report.draft_append_delayed |= entry.kind == OutboxKind::AppendDraft
                    && !matches!(retry, AppendRetry::CleanupRefused)
                    && entry.error.is_empty()
                    && entry.placed_uid.is_none();
            }
            Settled::Stale => return Err(Stop::Stale),
            Settled::Retired | Settled::Recovering => {}
        }
        Ok(())
    }

    fn drop_draft_cleanup(&mut self, index: usize, message: &str) -> Result<(), Stop> {
        let entry = &self.entries[index];
        let result = outbox::settle(
            self.store,
            self.account_id,
            entry,
            None,
            None,
            Outcome::Dropped {
                error: message,
                notice: Some(DropReason::DraftCleanup),
                draft_cleanup: true,
                draft_lookup: None,
            },
        )?;
        match result {
            Settled::Stale => return Err(Stop::Stale),
            Settled::Recorded => self.note_drop(index, DropReason::DraftCleanup),
            _ => {}
        }
        self.settled[index] = true;
        Ok(())
    }

    fn replay_flag(&mut self, session: &mut WriteSession, index: usize) -> Result<(), Stop> {
        // Retry a safely rebased STORE once in this pass. A server that
        // keeps changing the copy uses the ordinary retry schedule.
        for _ in 0..2 {
            let Some(entry) = self.pending_flag(index)? else {
                return Ok(());
            };
            if !self.try_flag(session, index, entry)? {
                return Ok(());
            }
        }
        self.retry(
            index,
            DropReason::Refused,
            "flag revision kept changing during STORE",
        )
    }

    fn pending_flag(&mut self, index: usize) -> Result<Option<OutboxEntry>, Stop> {
        let entry = flags::pending(self.store, self.account_id, self.entries[index].id)?;
        if entry.is_none() {
            self.settled[index] = true;
        }
        Ok(entry)
    }

    fn store_unconfirmed(&self, mailbox: &str, validity: u32, uid: u32) -> bool {
        self.unconfirmed_stores
            .get(mailbox)
            .is_some_and(|copies| copies.contains(&(validity, uid)))
    }

    fn hold_unconfirmed_store(&mut self, entry: &OutboxEntry) {
        if entry.sent
            && let (Some(mailbox), Some(validity), Some(uid)) =
                (&entry.source_mailbox, entry.uidvalidity, entry.uid)
        {
            self.unconfirmed_stores
                .entry(mailbox.clone())
                .or_default()
                .insert((validity, uid));
        }
    }

    /// Send one conditional STORE attempt. Only a safe rebase asks for a
    /// second attempt; all other observations settle or use normal backoff.
    fn try_flag(
        &mut self,
        session: &mut WriteSession,
        index: usize,
        mut entry: OutboxEntry,
    ) -> Result<bool, Stop> {
        let (Some(mailbox), Some(validity), Some(uid), Some(value)) = (
            &entry.source_mailbox,
            entry.uidvalidity,
            entry.uid,
            entry.flag_value,
        ) else {
            return Err(Error::Action("invalid flag write in outbox".into()).into());
        };
        if self.store_unconfirmed(mailbox, validity, uid) {
            return Ok(false);
        }
        if entry.retry_unix > self.now {
            self.hold_unconfirmed_store(&entry);
            return Ok(false);
        }
        match self.select(session, mailbox)? {
            Ok(current) if current != validity => {
                self.drop_row(index, DropReason::FolderReset, "UIDVALIDITY changed")?;
                return Ok(false);
            }
            Err(message) => {
                self.retry(index, DropReason::Refused, &message)?;
                return Ok(false);
            }
            Ok(_) => {}
        }
        if entry.sent || (session.conditional() && entry.flag_modseq.is_none()) {
            let Some(current) = self.read_flags(session, index, uid)? else {
                return Ok(false);
            };
            if !self.observe_flag(
                index,
                &entry,
                Observation::Fetched(current, FetchReason::BeforeStore),
            )? {
                return Ok(false);
            }
            let Some(rebased) = self.pending_flag(index)? else {
                return Ok(false);
            };
            entry = rebased;
        }

        if !session.conditional() {
            entry.flag_modseq = None;
            entry.flag_base = None;
        }
        (self.before_send)();
        match flags::mark_sent(self.store, self.account_id, &entry)? {
            Settled::Stale => return Err(Stop::Stale),
            Settled::Retired => {
                self.settled[index] = true;
                return Ok(false);
            }
            Settled::Recorded | Settled::Recovering => {}
        }
        let reason = match session.uid_store_flag(uid, entry.kind, value, entry.flag_modseq) {
            Ok(FlagReply::Stored(None)) if session.conditional() => FetchReason::AfterStore,
            Ok(FlagReply::Stored(modseq)) => {
                return self.observe_flag(index, &entry, Observation::Stored(modseq));
            }
            Ok(FlagReply::Modified) => FetchReason::Modified,
            Err(WriteError::Refused(message)) => {
                self.retry_as(index, DropReason::Refused, &message, true)?;
                return Ok(false);
            }
            Err(WriteError::Connection(err)) => return Err(Stop::Connection(err)),
        };
        let Some(current) = self.read_flags(session, index, uid)? else {
            return Ok(false);
        };
        self.observe_flag(index, &entry, Observation::Fetched(current, reason))
    }

    fn read_flags(
        &mut self,
        session: &mut WriteSession,
        index: usize,
        uid: u32,
    ) -> Result<Option<CopyFlags>, Stop> {
        match session.uid_copy_flags(uid) {
            Ok(Some(current)) if current.modseq.is_none() && session.conditional() => {
                self.retry(
                    index,
                    DropReason::Refused,
                    "server did not report the copy's MODSEQ",
                )?;
            }
            Ok(Some(current)) => return Ok(Some(current)),
            Ok(None) => {
                self.drop_row(index, DropReason::NotFound, "message is not on the server")?;
            }
            Err(WriteError::Refused(message)) => {
                self.retry(index, DropReason::Refused, &message)?;
            }
            Err(WriteError::Connection(err)) => return Err(Stop::Connection(err)),
        }
        Ok(None)
    }

    /// True when the observation authorizes a STORE at the rebased MODSEQ.
    fn observe_flag(
        &mut self,
        index: usize,
        entry: &OutboxEntry,
        observation: Observation,
    ) -> Result<bool, Stop> {
        match flags::observe(self.store, self.account_id, entry, observation)? {
            Progress::Stale => return Err(Stop::Stale),
            Progress::Ready => return Ok(true),
            Progress::Unconfirmed => {
                self.retry(
                    index,
                    DropReason::Refused,
                    "FETCH did not report current flags and revision",
                )?;
                return Ok(false);
            }
            Progress::Retired => {}
            Progress::Applied => self.report.sent += 1,
            Progress::Conflict { changed } => self.report.flags_changed |= changed,
        }
        self.settled[index] = true;
        Ok(false)
    }

    /// Send the move at `index`, with every later row that moves another
    /// message's copy between the same two mailboxes.
    fn replay_move(
        &mut self,
        session: &mut WriteSession,
        index: usize,
        visited: &mut [bool],
    ) -> Result<(), Stop> {
        let entries = self.entries;
        let entry = &entries[index];
        if entry.error == outbox::UNIDENTIFIED_SPLIT_MOVE {
            return self.drop_row(index, DropReason::UnconfirmedReverse, &entry.error);
        }
        let recorded_copy = entry.uidvalidity.zip(entry.uid);
        let parent = entry.reverses.or(entry.follows_move);
        let (source, queued_copy) = if let Some(parent) = parent {
            match outbox::move_dependency(self.store, self.account_id, parent)? {
                MoveDependency::Waiting => {
                    self.held_moves
                        .insert(entry.message_id.clone(), MoveHold::EarlierMove);
                    return Ok(());
                }
                MoveDependency::Placed {
                    mailbox,
                    validity,
                    uid,
                } if recorded_copy.is_none_or(|copy| copy == (validity, uid))
                    && entry
                        .source_mailbox
                        .as_ref()
                        .is_none_or(|raw| raw == &mailbox) =>
                {
                    (Some(mailbox), Some((validity, uid)))
                }
                MoveDependency::NeverApplied if entry.reverses.is_some() => {
                    self.drop_quietly(index, "the forward move did not reach the server")?;
                    return Ok(());
                }
                _ => return self.drop_unverified_move(index),
            }
        } else {
            if entry.action_id.is_none() || recorded_copy.is_none() {
                return self.drop_unverified_move(index);
            }
            let source = self.mailbox(
                session,
                entry.source_mailbox.as_deref(),
                &entry.source_folder,
            )?;
            (source, recorded_copy)
        };
        let target = self.mailbox(
            session,
            entry.target_mailbox.as_deref(),
            &entry.target_folder,
        )?;
        if entry.sent {
            return self.recover_move(
                session,
                index,
                source.as_deref().zip(queued_copy),
                target.as_deref().zip(entry.target_bound),
                None,
            );
        }
        let Some(((source, (queued_validity, uid)), target)) = source.zip(queued_copy).zip(target)
        else {
            return self.retry(index, DropReason::NotFound, "folder is not on the server");
        };
        let roles = self.store.folder_roles(self.account_id)?;
        for (folder, raw) in [
            (&entry.source_folder, &source),
            (&entry.target_folder, &target),
        ] {
            if roles.is_view(folder)
                || crate::store::views::has_view(
                    self.store.connection(),
                    self.account_id,
                    &super::escape_mailbox(raw),
                )?
            {
                return self.drop_row(
                    index,
                    DropReason::Refused,
                    "virtual mailbox cannot be moved",
                );
            }
        }
        let uidvalidity = match self.select(session, &source)? {
            Ok(uidvalidity) => uidvalidity,
            Err(message) => return self.retry(index, DropReason::Refused, &message),
        };
        if queued_validity != uidvalidity {
            return self.drop_row(index, DropReason::FolderReset, "UIDVALIDITY changed");
        }
        if self.store_unconfirmed(&source, uidvalidity, uid) {
            // Moving this copy would replace the UID and revision needed
            // to confirm the earlier STORE.
            self.held_moves
                .insert(entry.message_id.clone(), MoveHold::StoreRecovery);
            return Ok(());
        }

        // Later rows that can go in the same command.
        let mut batch = vec![(index, uid)];
        let mut waiting: HashSet<&str> = HashSet::new();
        for later in index + 1..self.entries.len() {
            if visited[later] {
                continue;
            }
            let other = &entries[later];
            let fits = !self.held_moves.contains_key(&other.message_id)
                && !other.sent
                && other.action_id.is_some()
                && other.reverses.is_none()
                && other.follows_move.is_none()
                && !waiting.contains(other.message_id.as_str())
                && !batch
                    .iter()
                    .any(|(taken, _)| entries[*taken].message_id == other.message_id)
                && other.retry_unix <= self.now
                && other.kind == entry.kind
                && other.source_mailbox.as_deref() == Some(source.as_str())
                && other.uidvalidity == Some(uidvalidity)
                && other
                    .uid
                    .is_some_and(|uid| !self.store_unconfirmed(&source, uidvalidity, uid))
                && self.known_target(other).as_deref() == Some(target.as_str());
            if fits {
                visited[later] = true;
                batch.push((later, other.uid.unwrap_or_default()));
            } else {
                waiting.insert(other.message_id.as_str());
            }
        }
        // An unchanged UIDNEXT in this epoch can establish that an
        // uncertain command didn't place a copy in the target.
        let before = match session.status(&target) {
            Ok(before) => before,
            Err(WriteError::Refused(message)) => return self.retry_all(&batch, &message, false),
            Err(WriteError::Connection(err)) => return Err(Stop::Connection(err)),
        };
        (self.before_send)();
        let moves: Vec<_> = batch
            .iter()
            .map(|(row, uid)| (entries[*row].id, *uid))
            .collect();
        // Undo, or turning write-back off, may have retired rows since the
        // pass loaded them: only the rows still pending now are sent.
        let marked = outbox::mark_moves_sent(
            self.store,
            self.account_id,
            &moves,
            (&source, uidvalidity),
            &target,
            before,
        )?;
        batch.retain(|(row, _)| {
            let entry = &entries[*row];
            let claimed = marked.contains(&entry.id);
            if !claimed {
                self.held_moves
                    .insert(entry.message_id.clone(), MoveHold::EarlierMove);
            }
            claimed
        });
        if batch.is_empty() {
            return Ok(());
        }
        self.send_move(session, &batch, (&source, uidvalidity), &target, before)
    }

    fn drop_unverified_move(&mut self, index: usize) -> Result<(), Stop> {
        let reason = if self.entries[index].action_id.is_none() {
            DropReason::UnconfirmedReverse
        } else {
            DropReason::UnconfirmedMove
        };
        self.drop_row(
            index,
            reason,
            "the previous MOVE did not report a verified placement",
        )
    }

    /// Keep COPYUID placements even if the command moves only part of
    /// the set and ends with NO. Verify that the rest can safely retry.
    fn send_move(
        &mut self,
        session: &mut WriteSession,
        batch: &[(usize, u32)],
        (source, uidvalidity): (&str, u32),
        target: &str,
        bound: outbox::Bound,
    ) -> Result<(), Stop> {
        let uids: Vec<u32> = batch.iter().map(|(_, uid)| *uid).collect();
        let (placed, refusal) = match session.uid_move(&uids, target) {
            Ok(reply) => reply,
            Err(WriteError::Refused(message)) => return self.retry_all(batch, &message, true),
            Err(WriteError::Connection(err)) => return Err(Stop::Connection(err)),
        };
        let mut remaining = Vec::new();
        let mut allocated = Vec::new();
        for &(row, uid) in batch {
            if let Some(placed) = placed_for(&placed, uid) {
                if placed.0 == bound.0 {
                    allocated.push(placed.1);
                }
                self.finish_move(
                    row,
                    (source, uidvalidity, uid),
                    target,
                    placed,
                    session.has_uidplus(),
                )?;
            } else {
                remaining.push((row, uid));
            }
        }
        if refusal.is_none() && !session.has_uid_expunge() {
            for (row, _) in remaining {
                if let Some(purge_kept) =
                    outbox::accept_move_without_placement(self.store, &self.entries[row])?
                {
                    self.report.sent += 1;
                    if purge_kept {
                        self.note_drop(row, DropReason::ServerCopyKept);
                    }
                }
                self.settled[row] = true;
            }
            return Ok(());
        }
        // A tagged NO can leave copies in both mailboxes without COPYUID
        // (RFC 6851 §§3.3, 4.3). Source presence alone cannot authorize retry.
        // A partial response can account for every newly allocated UID.
        // Allow the other UIDs to retry only when that span is complete
        // and their original copies are still present.
        allocated.sort_unstable();
        let proven_next = allocated
            .iter()
            .try_fold(bound.1, |next, uid| {
                if next == *uid {
                    next.checked_add(1)
                } else {
                    None
                }
            })
            .unwrap_or(bound.1);
        if proven_next > bound.1 && !remaining.is_empty() {
            outbox::record_partial_move_bound(
                self.store,
                self.account_id,
                remaining.iter().map(|(row, _)| self.entries[*row].id),
                target,
                bound,
                proven_next,
            )?;
        }
        for (row, uid) in remaining {
            self.recover_move(
                session,
                row,
                Some((source, (uidvalidity, uid))),
                Some((target, (bound.0, proven_next))),
                refusal.as_deref(),
            )?;
        }
        Ok(())
    }

    fn recover_move(
        &mut self,
        session: &mut WriteSession,
        row: usize,
        source: Option<(&str, (u32, u32))>,
        target: Option<(&str, outbox::Bound)>,
        refusal: Option<&str>,
    ) -> Result<(), Stop> {
        let last = self.entries[row].attempts + 1 >= MAX_ATTEMPTS;
        let mut observed = MoveSource::Unknown;
        let check = (|| {
            // On the last check, keep a source observation even if reading
            // the destination later exhausts the line limit.
            if last {
                self.selected = None;
                observed = self.move_source(session, source)?;
            }
            let unchanged = if let Some((target, (validity, next))) = target {
                self.selected = None;
                match session.select_with_next(target) {
                    Ok((selected_validity, selected_next)) => {
                        self.selected = Some((target.to_string(), selected_validity));
                        selected_validity == validity && next != 0 && selected_next == Some(next)
                    }
                    Err(WriteError::Refused(_)) => false,
                    Err(WriteError::Connection(error)) => return Err(Stop::Connection(error)),
                }
            } else {
                false
            };
            if !last && unchanged {
                observed = self.move_source(session, source)?;
            }
            Ok(unchanged)
        })();
        let unchanged = match check {
            Ok(unchanged) => unchanged,
            Err(stop @ Stop::Connection(Error::ImapLineLimit { .. })) => {
                if last {
                    self.give_up_move(row, observed, source, false)?;
                } else {
                    self.retry(row, DropReason::UnconfirmedMove, UNCONFIRMED_MOVE)?;
                }
                return Err(stop);
            }
            Err(stop) => return Err(stop),
        };
        let proved_absent = unchanged && observed == MoveSource::Present;
        if last {
            return self.give_up_move(row, observed, source, proved_absent);
        }
        if proved_absent {
            return self.retry_as(
                row,
                DropReason::Refused,
                refusal.unwrap_or("MOVE did not reach the target"),
                true,
            );
        }
        self.retry(row, DropReason::UnconfirmedMove, UNCONFIRMED_MOVE)
    }

    fn move_source(
        &mut self,
        session: &mut WriteSession,
        source: Option<(&str, (u32, u32))>,
    ) -> Result<MoveSource, Stop> {
        let Some((mailbox, (validity, uid))) = source else {
            return Ok(MoveSource::Unknown);
        };
        if self.select(session, mailbox)? != Ok(validity) {
            return Ok(MoveSource::Unknown);
        }
        match session.uid_copy_flags(uid) {
            Ok(Some(_)) => Ok(MoveSource::Present),
            Ok(None) => Ok(MoveSource::Gone),
            Err(WriteError::Refused(_)) => Ok(MoveSource::Unknown),
            Err(WriteError::Connection(error)) => Err(Stop::Connection(error)),
        }
    }

    fn give_up_move(
        &mut self,
        index: usize,
        observed: MoveSource,
        source: Option<(&str, (u32, u32))>,
        proved_absent: bool,
    ) -> Result<(), Stop> {
        let entry = &self.entries[index];
        if let Some(reason) = outbox::give_up_move(
            self.store,
            self.account_id,
            entry,
            observed,
            source,
            proved_absent,
        )? {
            self.note_drop(index, reason);
        }
        self.settled[index] = true;
        self.held_moves
            .insert(entry.message_id.clone(), MoveHold::EarlierMove);
        Ok(())
    }

    fn finish_move(
        &mut self,
        row: usize,
        source: (&str, u32, u32),
        target: &str,
        placed: (u32, u32),
        uidplus: bool,
    ) -> Result<(), Stop> {
        match outbox::settle(
            self.store,
            self.account_id,
            &self.entries[row],
            Some(source),
            Some(target),
            Outcome::Done { placed, uidplus },
        )? {
            Settled::Recorded => self.report.sent += 1,
            Settled::Stale => return Err(Stop::Stale),
            Settled::Recovering | Settled::Retired => {}
        }
        self.settled[row] = true;
        Ok(())
    }

    /// `refused`: the server answered the MOVE itself with NO or BAD.
    fn retry_all(
        &mut self,
        batch: &[(usize, u32)],
        message: &str,
        refused: bool,
    ) -> Result<(), Stop> {
        for (row, _) in batch {
            self.retry_as(*row, DropReason::Refused, message, refused)?;
        }
        Ok(())
    }

    /// The raw name: as queued, else from the server's LIST.
    fn mailbox(
        &mut self,
        session: &mut WriteSession,
        queued: Option<&str>,
        folder: &str,
    ) -> Result<Option<String>, Stop> {
        if let Some(raw) = queued {
            return Ok(Some(raw.to_string()));
        }
        self.load_listing(session)?;
        Ok(self.listed(folder))
    }

    fn load_listing(&mut self, session: &mut WriteSession) -> Result<(), Stop> {
        if self.listing.is_none() {
            let listed = session.list().map_err(Stop::Connection)?;
            self.append_roles = FolderRoles::detect(&listed_mailboxes(&listed), self.overrides);
            self.listing = Some(
                listed
                    .into_iter()
                    .map(|mailbox| (mailbox.decoded, mailbox.raw))
                    .collect(),
            );
        }
        Ok(())
    }

    fn listed(&self, folder: &str) -> Option<String> {
        let listing = self.listing.as_ref()?;
        listing.get(folder).cloned().or_else(|| {
            listing
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(folder))
                .map(|(_, raw)| raw.clone())
        })
    }

    fn known_target(&self, entry: &OutboxEntry) -> Option<String> {
        entry
            .target_mailbox
            .clone()
            .or_else(|| self.listed(&entry.target_folder))
    }

    /// `Ok(Err(message))` when the server refused the mailbox.
    fn select(
        &mut self,
        session: &mut WriteSession,
        mailbox: &str,
    ) -> Result<Result<u32, String>, Stop> {
        if let Some((selected, uidvalidity)) = &self.selected
            && selected == mailbox
        {
            return Ok(Ok(*uidvalidity));
        }
        self.selected = None;
        match session.select(mailbox) {
            Ok(uidvalidity) => {
                self.selected = Some((mailbox.to_string(), uidvalidity));
                Ok(Ok(uidvalidity))
            }
            Err(WriteError::Refused(message)) => Ok(Err(message)),
            Err(WriteError::Connection(err)) => Err(Stop::Connection(err)),
        }
    }

    /// Try the row again later, or drop it once it has used its attempts.
    fn retry(&mut self, index: usize, reason: DropReason, message: &str) -> Result<(), Stop> {
        self.retry_as(index, reason, message, false)
    }

    fn retry_as(
        &mut self,
        index: usize,
        reason: DropReason,
        message: &str,
        refused: bool,
    ) -> Result<(), Stop> {
        let entries = self.entries;
        let entry = &entries[index];
        let last = entry.attempts + 1 >= MAX_ATTEMPTS;
        // A MOVE refusal can need to retire a queued undo. A flag retry can
        // still be recovering an earlier STORE for a newer edit.
        if last && !refused && entry.kind == OutboxKind::Move {
            return self.drop_row(index, reason, message);
        }
        let wait = BACKOFF_SECS[(entry.attempts as usize).min(BACKOFF_SECS.len() - 1)];
        let settled = outbox::settle(
            self.store,
            self.account_id,
            entry,
            None,
            None,
            Outcome::Retry {
                error: message,
                retry_unix: self.now + wait,
                counts: true,
                refused,
                append_check: false,
            },
        )?;
        match settled {
            Settled::Stale => return Err(Stop::Stale),
            // A retired write needs no notice. For a refused move, undo's
            // queued reverse is retired as well.
            Settled::Retired => {
                for (at, other) in entries.iter().enumerate() {
                    if at == index || other.reverses == Some(entry.id) {
                        self.settled[at] = true;
                    }
                }
                if entry.kind != OutboxKind::Move {
                    return Ok(());
                }
            }
            Settled::Recorded if last => return self.drop_row(index, reason, message),
            Settled::Recovering if entry.attempts + 1 == MAX_ATTEMPTS => {
                self.report.flag_recovery_delayed = true;
            }
            Settled::Recorded | Settled::Recovering => {}
        }
        if entry.kind == OutboxKind::Move {
            self.held_moves
                .insert(entry.message_id.clone(), MoveHold::EarlierMove);
        } else if matches!(entry.kind, OutboxKind::Seen | OutboxKind::Flagged)
            && !refused
            && let Some(current) = self.pending_flag(index)?
        {
            self.hold_unconfirmed_store(&current);
        }
        Ok(())
    }

    fn drop_row(&mut self, index: usize, reason: DropReason, message: &str) -> Result<(), Stop> {
        if reason == DropReason::UnconfirmedMove && self.entries[index].follows_move.is_some() {
            if self.drop_quietly(index, outbox::UNCONFIRMED_FOLLOW_ON)? != Settled::Retired {
                crate::diagnostic!(WARN, "IMAP MOVE follow-on unconfirmed");
            }
            return Ok(());
        }
        let unconfirmed_undo = reason == DropReason::UnconfirmedReverse;
        let message = if unconfirmed_undo {
            outbox::UNCONFIRMED_SERVER_UNDO
        } else {
            message
        };
        if self.settle_drop(index, message, (!unconfirmed_undo).then_some(reason))?
            == Settled::Retired
        {
            return Ok(());
        }
        if unconfirmed_undo {
            crate::diagnostic!(WARN, "IMAP MOVE undo unconfirmed");
        }
        self.note_drop(index, reason);
        Ok(())
    }

    fn note_drop(&mut self, index: usize, reason: DropReason) {
        let entry = &self.entries[index];
        self.report.dropped.push(DroppedWrite {
            kind: if entry.kind == OutboxKind::UnflagTrash
                || matches!(
                    reason,
                    DropReason::TrashCopyUnconfirmed | DropReason::ServerCopyKept
                ) {
                OutboxKind::Expunge
            } else {
                entry.kind
            },
            source_folder: entry.source_folder.clone(),
            target_folder: entry.target_folder.clone(),
            reason,
        });
    }

    /// Drop the row without a notice: the user has nothing to learn from it.
    fn drop_quietly(&mut self, index: usize, message: &str) -> Result<Settled, Stop> {
        self.settle_drop(index, message, None)
    }

    fn settle_drop(
        &mut self,
        index: usize,
        message: &str,
        notice: Option<DropReason>,
    ) -> Result<Settled, Stop> {
        let entries = self.entries;
        let entry = &entries[index];
        let settled = outbox::settle(
            self.store,
            self.account_id,
            entry,
            None,
            None,
            Outcome::Dropped {
                error: message,
                notice,
                draft_cleanup: false,
                draft_lookup: None,
            },
        )?;
        if settled == Settled::Stale {
            return Err(Stop::Stale);
        }
        self.settled[index] = true;
        if entry.kind == OutboxKind::Move {
            self.held_moves
                .insert(entry.message_id.clone(), MoveHold::EarlierMove);
        }
        Ok(settled)
    }
}

fn placed_for(placed: &Placed, uid: u32) -> Option<(u32, u32)> {
    let uidvalidity = placed.uidvalidity?;
    placed
        .uids
        .iter()
        .find(|(from, _)| *from == uid)
        .map(|(_, to)| (uidvalidity, *to))
}
