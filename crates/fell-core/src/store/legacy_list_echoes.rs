//! Revisit old fingerprint joins using the independent server copies.
//! The alias and copy rows locate the sources. Only the fetched Message-ID
//! and original headers are evidence for what each source contained.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params};

use crate::backend::MailBackend;
use crate::folders::{FolderRole, FolderRoles};
use crate::{AccountId, Message, RemoteId, Result};

use super::{Store, bodies, list_echoes};

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS legacy_list_echo_scan (
    account_id TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
    after_id TEXT NOT NULL,
    complete INTEGER NOT NULL
) WITHOUT ROWID;
";

const ALIASES_PER_PASS: usize = 32;
const COPIES_PER_PAIR: i64 = 4;
const UNDO_ROWS: i64 = 4096;

#[derive(Default, PartialEq, Eq)]
struct Cursor {
    after: String,
    complete: bool,
}

impl Cursor {
    fn read(conn: &Connection, account: &AccountId) -> Result<Self> {
        Ok(conn
            .prepare_cached(
                "SELECT after_id, complete FROM legacy_list_echo_scan WHERE account_id = ?1",
            )?
            .query_row([account.as_str()], |row| {
                Ok(Self {
                    after: row.get(0)?,
                    complete: row.get(1)?,
                })
            })
            .optional()?
            .unwrap_or_default())
    }

    fn save(&self, conn: &Connection, account: &AccountId) -> Result<()> {
        conn.prepare_cached(
            "INSERT INTO legacy_list_echo_scan (account_id, after_id, complete) VALUES (?1, ?2, ?3)
             ON CONFLICT(account_id) DO UPDATE SET
                after_id = excluded.after_id, complete = excluded.complete",
        )?
        .execute(params![account.as_str(), self.after, self.complete])?;
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
struct ServerCopy {
    remote: RemoteId,
    folder: String,
    source: Option<String>,
    seen: Option<bool>,
    flagged: Option<bool>,
    view: bool,
}

#[derive(PartialEq, Eq)]
struct Pair {
    keeper: String,
    alias: String,
    copies: Vec<ServerCopy>,
    fingerprint: String,
    unread: bool,
    starred: bool,
}

impl Store {
    /// One page and at most one verified pair per successful sync. Network
    /// reads and MIME compression happen before acquiring the write lock.
    pub(crate) fn repair_legacy_list_echoes(
        &self,
        account: &AccountId,
        backend: &dyn MailBackend,
        stop: &dyn Fn() -> bool,
    ) -> Result<bool> {
        let cursor = Cursor::read(&self.conn, account)?;
        if cursor.complete || stop() {
            return Ok(false);
        }
        let page = {
            let mut stmt = self.conn.prepare_cached(
                "SELECT message_id, header_chain_checked FROM message_aliases
                 WHERE account_id = ?1 AND message_id > ?2 ORDER BY message_id LIMIT ?3",
            )?;
            stmt.query_map(
                params![account.as_str(), cursor.after, ALIASES_PER_PASS as i64],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut next = Cursor {
            after: cursor.after.clone(),
            complete: page.len() < ALIASES_PER_PASS,
        };
        let mut verified = None;
        for (alias, checked) in page {
            next.after = alias;
            if checked {
                continue;
            }
            let Some(pair) = candidate(&self.conn, account, &next.after)? else {
                continue;
            };
            next.complete = false;
            let Some(raw) = fetch_pair(&pair, backend, stop)? else {
                // An interrupted or capped fetch has not answered for both.
                return Ok(false);
            };
            verified = verify(account, &pair, raw, backend).map(|originals| (pair, originals));
            break;
        }
        if stop() {
            return Ok(false);
        }
        let tx = self.begin_sync_write()?;
        if Cursor::read(&tx, account)? != cursor {
            return Ok(false);
        }
        let changed = if let Some((pair, originals)) = &verified {
            if candidate(&tx, account, &next.after)?.as_ref() != Some(pair) {
                // A copy or local edit changed while the fetch was open.
                return Ok(false);
            }
            if stage_pair(&tx, account, pair, originals)? && list_echoes::recheck(&tx, account)? {
                self.rethread_written(&tx, account)?;
                true
            } else {
                false
            }
        } else {
            false
        };
        next.save(&tx, account)?;
        tx.commit()?;
        Ok(changed)
    }
}

/// Only pairs with a unique identity for every current physical copy are
/// eligible. A projected folder or local edit can hide evidence of ownership.
fn candidate(conn: &Connection, account: &AccountId, alias: &str) -> Result<Option<Pair>> {
    let Some((keeper, folders, fingerprint, unread, starred)) = conn
        .prepare_cached(
            "SELECT m.message_id, m.folders, m.body_fingerprint, m.unread, m.starred
         FROM message_aliases a JOIN messages m
          ON m.account_id = a.account_id AND m.message_id = a.canonical_message_id
         WHERE a.account_id = ?1 AND a.message_id = ?2 AND a.header_chain_checked = 0
           AND m.body_fingerprint != '' AND m.labels = '' AND m.archived = 0
           AND m.snooze_until IS NULL
           AND NOT EXISTS (SELECT 1 FROM pending_list_echoes p
                           WHERE p.account_id = a.account_id AND p.keeper_id = m.message_id)
           AND NOT EXISTS (SELECT 1 FROM message_aliases other
                           WHERE other.account_id = a.account_id
                             AND other.canonical_message_id = m.message_id
                             AND other.message_id != a.message_id)",
        )?
        .query_row(params![account.as_str(), alias], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, bool>(3)?,
                row.get::<_, bool>(4)?,
            ))
        })
        .optional()?
    else {
        return Ok(None);
    };
    let mut copies = original_copies(conn, account, &keeper)?;
    if copies.len() > COPIES_PER_PAIR as usize {
        return Ok(None);
    }
    let physical: Vec<_> = copies
        .iter()
        .filter(|copy| !copy.view)
        .map(|copy| copy.folder.clone())
        .collect();
    let [first, second] = physical.as_slice() else {
        return Ok(None);
    };
    let current: HashSet<_> = super::split_field(&folders).into_iter().collect();
    if current != HashSet::from([first.clone(), second.clone()]) {
        return Ok(None);
    }
    let roles = super::listed_folder_roles(conn, account)?
        .unwrap_or_else(|| FolderRoles::from_names(&physical));
    if roles.is(FolderRole::Sent, first) == roles.is(FolderRole::Sent, second)
        || protected(conn, account, &keeper, alias)?
    {
        return Ok(None);
    }
    // The independently fetched physical sources are first, with Sent
    // before the list delivery. Virtual copies have no folder ownership.
    copies.sort_by_key(|copy| {
        (
            copy.view,
            !roles.is(FolderRole::Sent, &copy.folder),
            copy.remote.0.clone(),
        )
    });
    Ok(Some(Pair {
        keeper,
        alias: alias.to_owned(),
        copies,
        fingerprint,
        unread,
        starred,
    }))
}

fn original_copies(
    conn: &Connection,
    account: &AccountId,
    keeper: &str,
) -> Result<Vec<ServerCopy>> {
    let mut stmt = conn.prepare_cached(
        "SELECT c.mailbox, c.uidvalidity, c.uid, c.folder, c.source_message_id, c.seen, c.flagged,
                v.mailbox IS NOT NULL
         FROM message_copies c LEFT JOIN mailbox_views v
           ON v.account_id = c.account_id AND v.mailbox = c.mailbox
         WHERE c.account_id = ?1 AND c.message_id = ?2 LIMIT ?3",
    )?;
    Ok(stmt
        .query_map(
            params![account.as_str(), keeper, COPIES_PER_PAIR + 1],
            |row| {
                let (mailbox, validity, uid) = (
                    row.get::<_, String>(0)?,
                    row.get::<_, u32>(1)?,
                    row.get::<_, u32>(2)?,
                );
                Ok(ServerCopy {
                    remote: RemoteId(format!("imap:{validity}:{uid}:{mailbox}")),
                    folder: row.get(3)?,
                    source: row.get(4)?,
                    seen: row.get(5)?,
                    flagged: row.get(6)?,
                    view: row.get(7)?,
                })
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

fn protected(conn: &Connection, account: &AccountId, keeper: &str, alias: &str) -> Result<bool> {
    for sql in [
        "SELECT 1 FROM local_folder_tombstones WHERE account_id = ?1 AND message_id IN (?2, ?3)",
        "SELECT 1 FROM local_flag_intents WHERE account_id = ?1 AND message_id IN (?2, ?3)",
        "SELECT 1 FROM copy_orphans WHERE account_id = ?1 AND message_id IN (?2, ?3)",
        "SELECT 1 FROM server_outbox WHERE account_id = ?1 AND message_id IN (?2, ?3)
             AND state IN ('pending', 'held')",
        "SELECT 1 FROM agent_action_messages s JOIN agent_actions a ON a.id = s.action_id
             WHERE a.account_id = ?1 AND s.message_id IN (?2, ?3) AND a.undone = 0",
    ] {
        if conn
            .prepare_cached(sql)?
            .exists(params![account.as_str(), keeper, alias])?
        {
            return Ok(true);
        }
    }
    // A legacy undo snapshot has no per-message index. Probe a bounded
    // history and leave it intact when there is too much to verify.
    for table in ["local_action_messages", "local_action_flags"] {
        if !super::copies::table_exists(conn, table)? {
            continue;
        }
        let mut history = conn.prepare_cached(&format!(
            "SELECT count(*), coalesce(max(s.message_id IN (?2, ?3) AND a.account_id = ?1
                        AND a.undone = 0), 0)
             FROM (SELECT action_id, message_id FROM {table} LIMIT ?4) s
             JOIN local_actions a ON a.id = s.action_id",
        ))?;
        let (count, touches): (i64, bool) = history.query_row(
            params![account.as_str(), keeper, alias, UNDO_ROWS + 1],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if count > UNDO_ROWS || touches {
            return Ok(true);
        }
    }
    Ok(false)
}

struct Verified {
    message: Message,
    parts: bodies::StoredParts,
}

struct Originals {
    sent: Verified,
    list: Verified,
    copy_ids: Vec<String>,
}

type RawCopy = Option<Vec<u8>>;

fn fetch_pair(
    pair: &Pair,
    backend: &dyn MailBackend,
    stop: &dyn Fn() -> bool,
) -> Result<Option<Vec<RawCopy>>> {
    let wanted: Vec<_> = pair.copies.iter().map(|copy| copy.remote.clone()).collect();
    let mut answers: HashMap<_, _> = backend
        .fetch_bodies(&wanted)?
        .into_iter()
        .map(|answer| (answer.remote_id, answer.raw))
        .collect();
    if answers.is_empty() {
        return Ok(None);
    }
    for remote in &wanted {
        if !answers.contains_key(remote) && !stop() {
            // A source may consume the reply's whole byte budget.
            answers.extend(
                backend
                    .fetch_bodies(std::slice::from_ref(remote))?
                    .into_iter()
                    .map(|answer| (answer.remote_id, answer.raw)),
            );
        }
    }
    Ok(wanted.iter().map(|remote| answers.remove(remote)).collect())
}

fn verify(
    account: &AccountId,
    pair: &Pair,
    raw: Vec<RawCopy>,
    backend: &dyn MailBackend,
) -> Option<Originals> {
    let mut copy_ids = Vec::new();
    let mut sources = Vec::new();
    for (copy, raw) in pair.copies.iter().zip(raw) {
        let raw = raw?;
        let id = crate::imap::rfc822::draft_message_id(&raw)?;
        if (id != pair.keeper && id != pair.alias)
            || copy.source.as_ref().is_some_and(|recorded| *recorded != id)
        {
            return None;
        }
        if !copy.view {
            let mut message = crate::imap::rfc822::verified_echo_copy(
                account,
                &copy.remote,
                &id,
                &raw,
                backend.kind() == crate::BackendKind::Bridge,
                backend.trust_verified_sender_header(),
            )?;
            if message.folders.as_slice() != [copy.folder.as_str()] {
                return None;
            }
            message.unread = copy.seen.map_or(pair.unread, |seen| !seen);
            message.starred = copy.flagged.unwrap_or(pair.starred);
            let parts = bodies::StoredParts::new(&message.parts.take()?);
            sources.push(Verified { message, parts });
        }
        copy_ids.push(id);
    }
    let [sent, list]: [Verified; 2] = sources.try_into().ok()?;
    (sent.message.headers.message_id != list.message.headers.message_id
        && looks_like_pair(&sent.message, &list.message, &pair.fingerprint))
    .then_some(Originals {
        sent,
        list,
        copy_ids,
    })
}

fn looks_like_pair(sent: &Message, list: &Message, fingerprint: &str) -> bool {
    let is_list = |message: &Message| {
        super::list_is_set(&message.list_id)
            || super::subject_has_list_prefix(&message.headers.subject)
    };
    let latest = crate::latest_mail_date();
    !is_list(sent)
        && is_list(list)
        && super::same_sender(&sent.headers.from.email, &list.headers.from.email)
        && super::subject_key(&sent.headers.subject) == super::subject_key(&list.headers.subject)
        && super::message_fingerprint(sent) == fingerprint
        && super::message_fingerprint(list) == fingerprint
        && crate::plausible_future_mail_date(sent.headers.date_unix, latest)
        && crate::plausible_future_mail_date(list.headers.date_unix, latest)
        && sent.headers.date_unix.abs_diff(list.headers.date_unix)
            <= super::LIST_ECHO_WINDOW_SECS as u64
}

fn stage_pair(
    conn: &Connection,
    account: &AccountId,
    pair: &Pair,
    originals: &Originals,
) -> Result<bool> {
    let sent = &originals.sent.message;
    let list = &originals.list.message;
    let dependencies = list_echoes::matching_originals(conn, sent, list)?;
    if dependencies.as_ref().is_some_and(HashSet::is_empty) {
        return Ok(false);
    }
    list_echoes::save_pending(
        conn,
        account,
        &pair.alias,
        &pair.keeper,
        sent.headers.message_id.as_str(),
        &dependencies.unwrap_or_default(),
    )?;
    for verified in [&originals.sent, &originals.list] {
        list_echoes::save_verified_source(conn, &verified.message, &verified.parts)?;
    }
    for (server_copy, original) in pair.copies.iter().zip(&originals.copy_ids) {
        let Some(copy) = crate::imap::parse_remote_id(&server_copy.remote.0) else {
            return Err(crate::Error::Backend("invalid historical echo copy".into()));
        };
        conn.prepare_cached(
            "UPDATE message_copies SET source_message_id = ?5
             WHERE account_id = ?1 AND mailbox = ?2 AND uidvalidity = ?3 AND uid = ?4",
        )?
        .execute(params![
            account.as_str(),
            copy.mailbox,
            copy.uidvalidity,
            copy.uid,
            original
        ])?;
    }
    conn.prepare_cached(
        "INSERT OR IGNORE INTO thread_dirty_ids (account_id, message_id) VALUES (?1, ?2)",
    )?
    .execute(params![account.as_str(), pair.keeper])?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::path::Path;

    use super::*;
    use crate::account::{Account, BackendKind};
    use crate::backend::{FetchedBody, MailboxDelta, SyncCursor};
    use crate::send::{Draft, PendingSend, SentMessage, UserSendConfirmation};
    use crate::{Error, MessageId};

    struct Source {
        copies: HashMap<RemoteId, Vec<u8>>,
        requests: Cell<usize>,
        interrupt: Cell<bool>,
        capped: Cell<bool>,
    }

    impl MailBackend for Source {
        fn kind(&self) -> BackendKind {
            BackendKind::Imap
        }

        fn fetch_changes(&self, _: Option<&SyncCursor>) -> Result<MailboxDelta> {
            Ok(MailboxDelta::default())
        }

        fn fetch_bodies(&self, wanted: &[RemoteId]) -> Result<Vec<FetchedBody>> {
            self.requests.set(self.requests.get() + 1);
            if self.interrupt.replace(false) {
                return Err(Error::Backend("fixture fetch interrupted".into()));
            }
            let count = if self.capped.replace(false) {
                1
            } else {
                wanted.len()
            };
            Ok(wanted
                .iter()
                .take(count)
                .map(|remote| FetchedBody {
                    remote_id: remote.clone(),
                    raw: self.copies.get(remote).cloned(),
                })
                .collect())
        }

        fn submit_draft(&self, _: Draft) -> Result<PendingSend> {
            unreachable!()
        }

        fn confirm_send(&self, _: PendingSend, _: UserSendConfirmation) -> Result<SentMessage> {
            unreachable!()
        }
    }

    fn raw(id: &str, parent: &str, subject: &str, list: bool, copy: &str) -> Vec<u8> {
        let list = if list {
            "List-Id: <review.list.example>\r\n"
        } else {
            ""
        };
        format!(
            "From: Reviewer <reviewer@example.test>\r\nTo: team@example.test\r\n\
             Date: Tue, 14 Nov 2023 22:13:20 +0000\r\n\
             Message-ID: <{id}>\r\nIn-Reply-To: <{parent}>\r\nReferences: <{parent}>\r\n\
             Subject: {subject}\r\n{list}MIME-Version: 1.0\r\n\
             Content-Type: multipart/mixed; boundary=outer\r\n\r\n\
             --outer\r\nContent-Type: multipart/alternative; boundary=body\r\n\r\n\
             --body\r\nContent-Type: text/plain\r\n\r\nLooks right to me, merging this afternoon.\r\n\
             --body\r\nContent-Type: text/html\r\n\r\n<p>{copy} wording</p>\r\n--body--\r\n\
             --outer\r\nContent-Type: application/octet-stream\r\n\
             Content-Disposition: attachment; filename={copy}.txt\r\n\r\n\
             {copy}\r\n--outer--\r\n",
        ).into_bytes()
    }

    fn parent(account: &AccountId, id: &str, uid: u32) -> Message {
        crate::imap::to_message(
            account,
            "INBOX",
            "INBOX",
            1,
            uid,
            &[],
            format!(
                "From: a@example.test\r\nDate: Tue, 14 Nov 2023 22:12:00 +0000\r\n\
                 Subject: Patch\r\nMessage-ID: <{id}>\r\n\r\nOriginal {id}",
            )
            .as_bytes(),
        )
    }

    fn make_snapshot(path: &Path, parent_known: bool) -> (Account, Source) {
        let account = Account {
            id: AccountId("legacy".into()),
            display_name: "Reviewer".into(),
            email: "reviewer@example.test".into(),
            backend_kind: BackendKind::Imap,
        };
        let old = path.with_extension("original.sqlite");
        let store = Store::open(&old).unwrap();
        store.upsert_account(&account).unwrap();
        let sent_raw = raw("sent@x", "patch@x", "Re: Patch", false, "sent");
        let list_raw = raw("echo@x", "patch-list@x", "[list] Re: Patch", true, "list");
        let sent = crate::imap::to_message(&account.id, "Sent", "Sent", 1, 2, &[], &sent_raw);
        let echo = crate::imap::to_message(&account.id, "INBOX", "INBOX", 1, 3, &[], &list_raw);
        store
            .apply_delta(
                &account.id,
                &MailboxDelta {
                    messages: vec![
                        parent(&account.id, "patch@x", 1),
                        sent.clone(),
                        echo.clone(),
                    ],
                    ..MailboxDelta::default()
                },
            )
            .unwrap();
        assert_eq!(alias(&store, &account.id).as_deref(), Some("sent@x"));
        store
            .conn
            .execute_batch(
                "DELETE FROM pending_list_echoes;
             UPDATE message_copies SET source_message_id = NULL;",
            )
            .unwrap();
        if parent_known {
            store
                .upsert_message(&parent(&account.id, "patch-list@x", 4))
                .unwrap();
        }
        store
            .conn
            .execute_batch(
                "ALTER TABLE message_aliases DROP COLUMN header_chain_checked;
             DROP TABLE legacy_list_echo_scan;",
            )
            .unwrap();
        drop(store);
        std::fs::copy(old, path).unwrap();
        (
            account,
            Source {
                copies: [(sent.remote_id, sent_raw), (echo.remote_id, list_raw)].into(),
                requests: Cell::new(0),
                interrupt: Cell::new(false),
                capped: Cell::new(false),
            },
        )
    }

    fn alias(store: &Store, account: &AccountId) -> Option<String> {
        store
            .conn
            .query_row(
                "SELECT canonical_message_id FROM message_aliases
             WHERE account_id = ?1 AND message_id = 'echo@x'",
                [account.as_str()],
                |row| row.get(0),
            )
            .optional()
            .unwrap()
    }

    fn assert_originals(store: &Store, account: &AccountId) {
        assert_eq!(alias(store, account), None);
        for (id, parent, folder, remote, copy) in [
            ("sent@x", "patch@x", "Sent", "imap:1:2:Sent", "sent"),
            ("echo@x", "patch-list@x", "INBOX", "imap:1:3:INBOX", "list"),
        ] {
            let id = MessageId::new(id);
            let message = store.message(account, &id).unwrap().unwrap();
            assert_eq!(message.headers.in_reply_to, Some(MessageId::new(parent)));
            assert_eq!(message.folders, [folder]);
            assert_eq!(message.remote_id.0, remote);
            assert_eq!(message.attachment_names, [format!("{copy}.txt")]);
            let parts = store.message_body(account, &id).unwrap().unwrap();
            assert!(parts.html.unwrap().contains(&format!("{copy} wording")));
            let uid = crate::imap::parse_remote_id(remote).unwrap();
            assert_eq!(
                super::super::copies::row_of(&store.conn, account, &uid)
                    .unwrap()
                    .as_deref(),
                Some(id.as_str()),
            );
        }
    }

    #[test]
    fn legacy_echoes_recover_originals_from_a_disk_snapshot_after_interruption() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("snapshot.sqlite");
        let (account, source) = make_snapshot(&path, true);
        let store = Store::open(&path).unwrap();
        assert_eq!(alias(&store, &account.id).as_deref(), Some("sent@x"));
        source.interrupt.set(true);
        assert!(
            !crate::sync::sync_once(&account, &source, &store)
                .unwrap()
                .changed
        );
        assert_eq!(alias(&store, &account.id).as_deref(), Some("sent@x"));
        drop(store);

        let store = Store::open(&path).unwrap();
        source.capped.set(true);
        assert!(
            crate::sync::sync_once(&account, &source, &store)
                .unwrap()
                .changed
        );
        assert_originals(&store, &account.id);
        let requests = source.requests.get();
        assert_eq!(requests, 3);
        for _ in 0..2 {
            assert!(
                !crate::sync::sync_once(&account, &source, &store)
                    .unwrap()
                    .changed
            );
        }
        assert_eq!(source.requests.get(), requests);
    }

    #[test]
    fn legacy_echoes_keep_the_join_if_a_fetched_uid_names_a_different_message() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("snapshot.sqlite");
        let (account, mut source) = make_snapshot(&path, true);
        source.copies.insert(
            RemoteId("imap:1:3:INBOX".into()),
            raw(
                "another@x",
                "patch-list@x",
                "[list] Re: Patch",
                true,
                "list",
            ),
        );
        let store = Store::open(&path).unwrap();
        assert!(
            !crate::sync::sync_once(&account, &source, &store)
                .unwrap()
                .changed
        );
        assert_eq!(source.requests.get(), 1);
        assert_eq!(alias(&store, &account.id).as_deref(), Some("sent@x"));
    }

    #[test]
    fn legacy_echoes_keep_verified_sources_until_the_missing_parent_arrives() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("snapshot.sqlite");
        let (account, source) = make_snapshot(&path, false);
        let store = Store::open(&path).unwrap();
        assert!(
            !crate::sync::sync_once(&account, &source, &store)
                .unwrap()
                .changed
        );
        assert_eq!(alias(&store, &account.id).as_deref(), Some("sent@x"));
        assert!(list_echoes::has_source(&store.conn, &account.id, "echo@x").unwrap());
        drop(store);
        let store = Store::open(&path).unwrap();
        store
            .upsert_message(&parent(&account.id, "patch-list@x", 4))
            .unwrap();
        assert_originals(&store, &account.id);
    }

    #[test]
    fn legacy_echoes_verify_the_source_of_a_virtual_copy_before_reassigning_it() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("snapshot.sqlite");
        let (account, mut source) = make_snapshot(&path, true);
        let remote = RemoteId("imap:1:5:All Mail".into());
        source.copies.insert(
            remote.clone(),
            source.copies[&RemoteId("imap:1:3:INBOX".into())].clone(),
        );
        let store = Store::open(&path).unwrap();
        store
            .conn
            .execute_batch(
                "INSERT INTO mailbox_views (account_id, mailbox, folder, kind)
               VALUES ('legacy', 'All Mail', 'All Mail', 'all');
             INSERT INTO message_copies (account_id, mailbox, uidvalidity, uid, message_id, folder)
               VALUES ('legacy', 'All Mail', 1, 5, 'sent@x', 'All Mail');",
            )
            .unwrap();
        assert!(
            crate::sync::sync_once(&account, &source, &store)
                .unwrap()
                .changed
        );
        assert_originals(&store, &account.id);
        let copy = crate::imap::parse_remote_id(&remote.0).unwrap();
        assert_eq!(
            super::super::copies::row_of(&store.conn, &account.id, &copy)
                .unwrap()
                .as_deref(),
            Some("echo@x")
        );
    }
}
