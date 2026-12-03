//! Resolve the exact proposal shown to a reader through the local action log.

use rusqlite::{Connection, OptionalExtension, params};

use super::TriageSuggestion;
use crate::actions::{ActionKind, ensure_action_schema, insert_local_action};
use crate::notes::Suggestion;
use crate::store::{label_names, local_action_transaction};
use crate::{AccountId, Error, LocalAction, Result, Store, ThreadId};

pub(crate) const REPLY_OPENED: &str = "Triage reply opened";

impl Store {
    /// Apply one action from the current proposal and resolve it atomically.
    pub fn accept_triage_suggestion(
        &self,
        account: &AccountId,
        thread: &ThreadId,
        folder: &str,
        id: i64,
        position: usize,
    ) -> Result<LocalAction> {
        let tx = local_action_transaction(self.connection())?;
        let proposal = self.exact_pending_triage_suggestion(account, thread, id)?;
        let action = proposal
            .actions
            .into_iter()
            .nth(position)
            .ok_or_else(proposal_changed)?;
        if let Suggestion::Label(label) = &action
            && !label_names(&tx, account)?.contains(label)
        {
            return Err(Error::Action("The suggested label is unavailable".into()));
        }
        let applied = match action {
            Suggestion::Snooze(until) => {
                if until <= crate::agent::now_unix() {
                    return Err(Error::Action("The suggested snooze has expired".into()));
                }
                crate::store::triage::set_thread_snoozes_in(
                    &tx,
                    account,
                    std::slice::from_ref(thread),
                    Some(until),
                )?
                .1
            }
            Suggestion::Reply => {
                return Err(Error::Action("Reply requires a compose draft".into()));
            }
            action => self.apply_mail_suggestion_in(&tx, account, thread, folder, action, false)?,
        };
        let action = match applied {
            Some(action) => action,
            None => {
                ensure_action_schema(&tx)?;
                insert_local_action(
                    &tx,
                    account,
                    ActionKind::AcceptSuggestion,
                    "Triage suggestion accepted",
                )?
            }
        };
        resolve(&tx, id, action.id, "accepted")?;
        tx.commit()?;
        Ok(action)
    }

    pub fn dismiss_triage_suggestion(
        &self,
        account: &AccountId,
        thread: &ThreadId,
        id: i64,
    ) -> Result<LocalAction> {
        let tx = local_action_transaction(self.connection())?;
        self.exact_pending_triage_suggestion(account, thread, id)?;
        ensure_action_schema(&tx)?;
        let action = insert_local_action(
            &tx,
            account,
            ActionKind::DismissNote,
            "Triage suggestion dismissed",
        )?;
        resolve(&tx, id, action.id, "dismissed")?;
        tx.commit()?;
        Ok(action)
    }

    pub(crate) fn accept_triage_reply_in(
        &self,
        conn: &Connection,
        account: &AccountId,
        thread: &ThreadId,
        id: i64,
        position: usize,
    ) -> Result<i64> {
        let proposal = self.exact_pending_triage_suggestion(account, thread, id)?;
        if proposal.actions.get(position) != Some(&Suggestion::Reply) {
            return Err(proposal_changed());
        }
        ensure_action_schema(conn)?;
        let action =
            insert_local_action(conn, account, ActionKind::AcceptSuggestion, REPLY_OPENED)?;
        resolve(conn, id, action.id, "accepted")?;
        Ok(action.id)
    }

    fn exact_pending_triage_suggestion(
        &self,
        account: &AccountId,
        thread: &ThreadId,
        id: i64,
    ) -> Result<TriageSuggestion> {
        self.pending_triage_suggestion(account, thread)?
            .filter(|proposal| proposal.id == id)
            .ok_or_else(proposal_changed)
    }
}

fn proposal_changed() -> Error {
    Error::Action("The triage suggestion changed".into())
}

fn resolve(conn: &Connection, id: i64, action: i64, status: &str) -> Result<()> {
    let changed = conn.execute(
        "UPDATE triage_suggestions SET status = ?1 WHERE id = ?2 AND status = 'pending'",
        params![status, id],
    )?;
    if changed != 1 {
        return Err(proposal_changed());
    }
    conn.execute(
        "INSERT INTO triage_suggestion_resolutions (action_id, suggestion_id) VALUES (?1, ?2)",
        params![action, id],
    )?;
    Ok(())
}

pub(crate) fn undo_resolution(
    conn: &Connection,
    account: &AccountId,
    action: i64,
    restore: bool,
) -> Result<bool> {
    let suggestion: Option<i64> = conn.query_row(
        "DELETE FROM triage_suggestion_resolutions WHERE action_id = ?1 RETURNING suggestion_id",
        [action],
        |row| row.get(0),
    ).optional()?;
    let Some(suggestion) = suggestion.filter(|_| restore) else {
        return Ok(false);
    };
    let changed = conn.execute(
        "UPDATE triage_suggestions SET status = 'pending'
         WHERE id = ?1 AND account_id = ?2 AND status IN ('accepted', 'dismissed')
           AND id IN (SELECT id FROM current_triage_suggestions WHERE id = ?1)",
        params![suggestion, account.as_str()],
    )?;
    Ok(changed != 0)
}

/// Mirror an account-wide undo of the snooze in the ordinary undo log.
pub(crate) fn undo_snooze_resolution(
    conn: &Connection,
    account: &AccountId,
    snooze: i64,
    restore: bool,
) -> Result<()> {
    // The ordinary undo tables are installed on the first local action.
    let has_resolutions: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM triage_suggestion_resolutions)",
        [],
        |row| row.get(0),
    )?;
    if !has_resolutions {
        return Ok(());
    }
    let local: Option<i64> = conn
        .query_row(
            "SELECT s.action_id FROM local_snooze_actions s
         JOIN triage_suggestion_resolutions r ON r.action_id = s.action_id
         JOIN local_actions a ON a.id = s.action_id
         WHERE s.agent_action_id = ?1 AND a.account_id = ?2 AND a.undone = 0",
            params![snooze, account.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(local) = local {
        conn.execute("UPDATE local_actions SET undone = 1 WHERE id = ?1", [local])?;
        undo_resolution(conn, account, local, restore)?;
    }
    Ok(())
}
