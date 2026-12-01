use super::{
    DropReason, OutboxEntry, OutboxKind, Pass, Stop, WriteError, WriteSession, outbox, placed_for,
};
use crate::Error;
use crate::imap::{folder_name, utf7::encode_modified_utf7};
use crate::outbox::labels::{self, Applied, LabelDependency};

impl Pass<'_> {
    pub(super) fn replay_label(
        &mut self,
        session: &mut WriteSession,
        index: usize,
    ) -> Result<(), Stop> {
        let Some(entry) = labels::pending(self.store, self.account_id, self.entries[index].id)?
        else {
            self.settled[index] = true;
            return Ok(());
        };
        if entry.retry_unix > self.now {
            return Ok(());
        }
        if let Some(id) = entry.reverses {
            match labels::label_dependency(self.store, id)? {
                LabelDependency::Waiting => return Ok(()),
                LabelDependency::Applied => {}
                LabelDependency::Unconfirmed if entry.kind == OutboxKind::BridgeLabel => {
                    return self.drop_row(
                        index,
                        DropReason::NotFound,
                        "previous server label change could not be confirmed",
                    );
                }
                LabelDependency::NotApplied | LabelDependency::Unconfirmed => {
                    return self.finish_label(index, &entry, Applied::Unchanged);
                }
            }
        }
        let add = entry
            .flag_value
            .ok_or_else(|| Error::Action("label write needs a value".into()))?;
        if entry.kind == OutboxKind::Keyword {
            return self.replay_keyword(session, index, entry, add);
        }
        let Some(label) = entry.target_folder.strip_prefix("Labels/") else {
            return Err(Error::Action("invalid Bridge label mailbox".into()).into());
        };
        if !labels::bridge_label_name(label) {
            return self.drop_row(index, DropReason::Refused, "invalid Bridge label name");
        }
        if add {
            self.copy_into_label(session, index, entry)
        } else {
            self.remove_from_label(session, index, entry)
        }
    }

    fn replay_keyword(
        &mut self,
        session: &mut WriteSession,
        index: usize,
        mut entry: OutboxEntry,
        add: bool,
    ) -> Result<(), Stop> {
        if !labels::keyword_atom(&entry.target_folder) {
            return self.drop_row(index, DropReason::Refused, "invalid IMAP keyword");
        }
        if session.gmail_labels() {
            return self.drop_row(
                index,
                DropReason::Refused,
                "Gmail labels use a separate protocol",
            );
        }
        let copy = match (entry.source_mailbox.clone(), entry.uidvalidity, entry.uid) {
            (Some(raw), Some(validity), Some(uid)) => {
                (entry.source_folder.clone(), raw, validity, uid)
            }
            (None, None, None) => {
                return self.retry(
                    index,
                    DropReason::NotFound,
                    "waiting for a server copy to label",
                );
            }
            _ => {
                return self.drop_row(
                    index,
                    DropReason::NotFound,
                    "incomplete keyword copy identity",
                );
            }
        };
        let (_, raw, validity, uid) = &copy;
        if self.store_unconfirmed(raw, *validity, *uid) {
            return Ok(());
        }
        if !self.select_label_copy(session, index, raw, *validity)? {
            return Ok(());
        }
        // FETCH also recovers a STORE that took effect before a lost reply.
        match session.keyword(*uid, &entry.target_folder) {
            Ok(Some(value)) if value == add => {
                let applied = if entry.sent {
                    Applied::Keyword(&copy)
                } else {
                    Applied::Unchanged
                };
                return self.finish_label(index, &entry, applied);
            }
            Ok(Some(_)) => {}
            Ok(None) => return self.drop_row(index, DropReason::NotFound, "keyword copy is gone"),
            Err(err) => return self.label_error(index, err, false),
        }
        self.permit_label_step(&mut entry)?;
        match session.set_keyword(*uid, &entry.target_folder, add) {
            Ok(()) => self.finish_label(index, &entry, Applied::Keyword(&copy)),
            Err(err) => self.label_error(index, err, true),
        }
    }

    fn copy_into_label(
        &mut self,
        session: &mut WriteSession,
        index: usize,
        mut entry: OutboxEntry,
    ) -> Result<(), Stop> {
        // Use the case-preserving server name when it already exists.
        let target = match self.mailbox(session, None, &entry.target_folder)? {
            Some(raw) => raw,
            None if entry.sent => encode_modified_utf7(&entry.target_folder),
            None => {
                let raw = encode_modified_utf7(&entry.target_folder);
                (self.before_send)();
                if labels::pending(self.store, self.account_id, entry.id)?.is_none() {
                    return Err(Stop::Stale);
                }
                if let Err(err) = session.create_label_mailbox(&raw) {
                    self.listing = None;
                    return self.label_error(index, err, false);
                }
                if let Some(listing) = &mut self.listing {
                    listing.insert(entry.target_folder.clone(), raw.clone());
                }
                raw
            }
        };
        if entry.sent {
            return self.recover_label_copy(session, index, &entry, &target);
        }
        let copies = labels::copies(self.store.connection(), self.account_id, &entry.message_id)?;
        if copies
            .iter()
            .any(|(folder, _, _, _)| folder == &entry.target_folder)
        {
            return self.finish_label(index, &entry, Applied::Unchanged);
        }
        let Some((_, source, validity, uid)) = copies
            .iter()
            .find(|(folder, _, _, _)| !folder.starts_with("Labels/"))
        else {
            return self.retry(index, DropReason::NotFound, "no source copy for label");
        };
        let before = match session.status(&target) {
            Ok(before) => before,
            Err(err) => return self.label_error(index, err, false),
        };
        if !self.select_label_copy(session, index, source, *validity)? {
            return Ok(());
        }
        self.mark_label_sent(&mut entry, before)?;
        let placed = match session.uid_copy(*uid, &target) {
            Ok(placed) => placed,
            Err(err) => return self.label_error(index, err, true),
        };
        match placed_for(&placed, *uid) {
            Some((validity, uid)) if validity == before.0 && uid >= before.1 => {
                self.finish_label(index, &entry, Applied::Copied(&target, validity, uid))
            }
            _ => self.recover_label_copy(session, index, &entry, &target),
        }
    }

    fn recover_label_copy(
        &mut self,
        session: &mut WriteSession,
        index: usize,
        entry: &OutboxEntry,
        target: &str,
    ) -> Result<(), Stop> {
        let status = match session.status(target) {
            Ok(status) => status,
            Err(err) => return self.label_error(index, err, false),
        };
        if entry.target_bound == Some(status) && status.1 != 0 {
            return self.retry_as(
                index,
                DropReason::Refused,
                "label copy did not reach the server",
                true,
            );
        }
        // A UID discovered by sync or an exact Message-ID match cannot
        // identify the copy this command created. Leave it in place.
        self.drop_row(
            index,
            DropReason::NotFound,
            "could not confirm the server label copy",
        )
    }

    fn remove_from_label(
        &mut self,
        session: &mut WriteSession,
        index: usize,
        mut entry: OutboxEntry,
    ) -> Result<(), Stop> {
        if entry.uid.is_none() && !labels::bind_label_placement(self.store, &mut entry)? {
            if entry.reverses.is_some()
                && !labels::copies(self.store.connection(), self.account_id, &entry.message_id)?
                    .iter()
                    .any(|(folder, _, _, _)| folder == &entry.target_folder)
            {
                // The add created no copy and sync has no remaining label copy.
                return self.finish_label(index, &entry, Applied::Unchanged);
            }
            return self.drop_row(
                index,
                DropReason::NotFound,
                "label removal has no recorded copy",
            );
        }
        let Some((raw, validity, uid)) = entry
            .source_mailbox
            .clone()
            .zip(entry.uidvalidity)
            .zip(entry.uid)
            .map(|((raw, validity), uid)| (raw, validity, uid))
        else {
            return self.drop_row(
                index,
                DropReason::NotFound,
                "incomplete label copy identity",
            );
        };
        if folder_name(&raw) != entry.target_folder {
            return self.drop_row(
                index,
                DropReason::Refused,
                "label copy is outside its original mailbox",
            );
        }
        if !session.has_uid_expunge() {
            return self.drop_row(
                index,
                DropReason::Refused,
                "server cannot expunge one label copy",
            );
        }
        if !self.select_label_copy(session, index, &raw, validity)? {
            return Ok(());
        }
        // A previous pass may have marked this UID or expunged it before
        // the reply arrived. The recorded mailbox and UID remain the same.
        match session.keyword(uid, "\\Deleted") {
            Ok(Some(deleted)) => {
                if !deleted {
                    self.permit_label_step(&mut entry)?;
                    if let Err(err) = session.mark_deleted(uid) {
                        return self.label_error(index, err, false);
                    }
                }
                self.permit_label_step(&mut entry)?;
                if let Err(err) = session.expunge_uid(uid) {
                    return self.label_error(index, err, false);
                }
            }
            Ok(None) => {
                let still_exists = match session.search_uid_range(uid, uid, 1) {
                    Ok(uids) => !uids.is_empty(),
                    Err(err) => return self.label_error(index, err, false),
                };
                if still_exists {
                    return self.retry(
                        index,
                        DropReason::Refused,
                        "server omitted the label copy's flags",
                    );
                }
            }
            Err(err) => return self.label_error(index, err, false),
        }
        let copy = (entry.target_folder.clone(), raw, validity, uid);
        self.finish_label(index, &entry, Applied::Removed(&copy))
    }

    fn select_label_copy(
        &mut self,
        session: &mut WriteSession,
        index: usize,
        raw: &str,
        validity: u32,
    ) -> Result<bool, Stop> {
        match self.select(session, raw)? {
            Ok(current) if current == validity => return Ok(true),
            Ok(_) => self.drop_row(index, DropReason::FolderReset, "UIDVALIDITY changed")?,
            Err(message) => self.retry(index, DropReason::Refused, &message)?,
        }
        Ok(false)
    }

    fn mark_label_sent(&mut self, entry: &mut OutboxEntry, before: (u32, u32)) -> Result<(), Stop> {
        (self.before_send)();
        let marked = outbox::mark_sent(self.store, self.account_id, &[entry.id], before)?;
        if marked.is_empty() {
            return Err(Stop::Stale);
        }
        entry.sent = true;
        entry.target_bound = marked[0].1;
        Ok(())
    }

    fn permit_label_step(&mut self, entry: &mut OutboxEntry) -> Result<(), Stop> {
        if !entry.sent {
            return self.mark_label_sent(entry, (0, 0));
        }
        (self.before_send)();
        if labels::pending(self.store, self.account_id, entry.id)?.is_none() {
            return Err(Stop::Stale);
        }
        Ok(())
    }

    fn finish_label(
        &mut self,
        index: usize,
        entry: &OutboxEntry,
        applied: Applied<'_>,
    ) -> Result<(), Stop> {
        labels::finish(self.store, self.account_id, entry, applied)?;
        self.settled[index] = true;
        Ok(())
    }

    fn label_error(&mut self, index: usize, error: WriteError, refused: bool) -> Result<(), Stop> {
        match error {
            WriteError::Refused(message) => {
                self.retry_as(index, DropReason::Refused, &message, refused)
            }
            WriteError::Connection(err) => Err(Stop::Connection(err)),
        }
    }
}
