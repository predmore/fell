//! Draft writes off the lock that the editor paints from.
//!
//! A live draft is shared by the compose window, the agent socket, and the
//! file watcher through one mutex. Writing `draft.md` (with fsync) and the
//! mailbox row under that mutex made the window wait for disk
//! on every save and on every agent edit. A [`DraftWriter`] owns one thread
//! per live draft: [`super::DraftSession::flush`] serializes the draft under
//! the lock and hands the text here, and this thread does the I/O in order.
//! When several saves queue up, only the newest is written.

use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use super::persist::{self, StoredCompose, StoredReview};
use super::server::SaveReceipt;
use super::workspace::{self, FileStamp};

/// Everything one save writes. Built under the session lock, run without it.
pub(crate) struct SaveJob {
    pub revision: u64,
    pub folder: PathBuf,
    pub text: String,
    pub mailbox: Option<MailboxSave>,
    pub server: Option<super::server::Wake>,
}

/// The mailbox row for the draft. `store_path` is `None` when the session
/// was not bound to a mailbox, so the path is looked up from the draft id.
pub(crate) struct MailboxSave {
    pub store_path: Option<PathBuf>,
    pub draft: StoredCompose,
    /// Hunks and the text they point into, saved in the same transaction.
    pub review: StoredReview,
}

/// The attachment stamp last copied into the mailbox, kept between saves.
#[derive(Default)]
pub(crate) struct SaveCache {
    attachment_stamp: Vec<(String, FileStamp)>,
}

/// Why a save did not fully land.
#[derive(Debug)]
pub(crate) enum SaveError {
    /// `draft.md` was not replaced.
    File(String),
    /// `draft.md` was written, but the mailbox row was not.
    Mailbox(String),
}

impl SaveJob {
    /// Write the draft file, then the mailbox row.
    pub(crate) fn run(
        self,
        cache: &mut SaveCache,
        disk: Option<&DraftDisk>,
    ) -> Result<SaveReceipt, SaveError> {
        // Noted first, so this text reads as Fell's own on the next open
        // even if the mailbox row below never lands. Without the note that
        // open goes back to the row, as before.
        let _ = workspace::note_own_save(&self.folder, &self.text);
        if let Some(disk) = disk {
            disk.publish(self.text).map_err(SaveError::File)?;
        } else {
            workspace::write_draft_file(&self.folder, &self.text).map_err(SaveError::File)?;
        }
        // Older builds kept hunks here, where agents can write. Nothing
        // reads it now; the mailbox holds them.
        let _ = std::fs::remove_file(workspace::control_dir(&self.folder).join("hunks.json"));
        if let Some(mailbox) = self.mailbox {
            return persist_mailbox_with_server(&self.folder, mailbox, cache, self.server.as_ref())
                .map_err(SaveError::Mailbox);
        }
        Ok(SaveReceipt::Local)
    }
}

/// Open the mailbox for this one save. Holding a connection open would keep
/// sync's WAL checkpoint from resetting the log and would pin a replaced
/// mailbox file. A draft with no mailbox to find saves to its folder only.
pub(crate) fn persist_mailbox(
    folder: &Path,
    mailbox: MailboxSave,
    cache: &mut SaveCache,
) -> Result<(), String> {
    persist_mailbox_with_server(folder, mailbox, cache, None).map(|_| ())
}

fn persist_mailbox_with_server(
    folder: &Path,
    mailbox: MailboxSave,
    cache: &mut SaveCache,
    server: Option<&super::server::Wake>,
) -> Result<SaveReceipt, String> {
    let path = mailbox
        .store_path
        .or_else(|| persist::remembered_store_path(&mailbox.draft.id));
    let Some(path) = path.filter(|path| path.is_file()) else {
        return Ok(SaveReceipt::Local);
    };
    let store = crate::Store::open_existing(&path).map_err(|err| err.to_string())?;
    let draft = mailbox.draft;
    let review = Some(&mailbox.review);
    let stamp = super::session::attachment_stamp(folder, &draft.fields, &draft.body);
    if stamp == cache.attachment_stamp {
        store
            .save_compose_parts(&draft, None, review)
            .map_err(|err| err.to_string())?;
    } else {
        let files = workspace::resolve_closure(folder, &draft.fields, &draft.body).files;
        store
            .save_compose_parts(&draft, Some(&files), review)
            .map_err(|err| err.to_string())?;
        cache.attachment_stamp = stamp;
    }
    if let Some(wake) = server {
        let receipt = super::server::queue(&store, folder, &draft, wake);
        let failure = (receipt == SaveReceipt::ServerFailed)
            .then(|| super::digest::sha256(mailbox.review.text.as_bytes()));
        // A queued server save clears any earlier failure in its transaction.
        if !matches!(receipt, SaveReceipt::Server(_))
            && let Err(err) =
                crate::outbox::drafts::record_local_failure(store.connection(), &draft.id, failure)
        {
            crate::diagnostic!(
                WARN,
                "Could not record the local server draft save outcome",
                error = &err as &dyn std::error::Error
            );
        }
        return Ok(receipt);
    }
    Ok(
        if store
            .write_back(&draft.account_id)
            .map_err(|err| err.to_string())?
        {
            SaveReceipt::Pending
        } else {
            SaveReceipt::Local
        },
    )
}

struct Progress {
    /// Saves handed to the thread so far.
    submitted: u64,
    /// The newest save the thread has finished with, written or not.
    completed: u64,
    /// The newest save whose `draft.md` rename succeeded. The file shows
    /// that save or a newer one.
    written: u64,
    /// The newest save whose draft and attachments reached the mailbox.
    mailbox_written: u64,
    receipt: Option<(u64, SaveReceipt)>,
    /// The newest failed write, until the session reports it.
    error: Option<String>,
    /// The newest save whose mailbox row was not written, until the session
    /// reports it.
    mailbox_error: Option<String>,
}

struct Shared {
    progress: Mutex<Progress>,
    done: Condvar,
}

/// The writer thread for one live draft. Dropping it waits for the queued
/// save, so a closed draft or a second copy of it never writes late.
pub(crate) struct DraftWriter {
    jobs: Option<Sender<(u64, SaveJob)>>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    disk: DraftDisk,
}

impl DraftWriter {
    pub(crate) fn spawn(folder: std::path::PathBuf, published: String) -> Self {
        let (jobs, rx) = mpsc::channel();
        let disk = DraftDisk {
            folder,
            published: Arc::new(Mutex::new(published.into())),
        };
        let shared = Arc::new(Shared {
            progress: Mutex::new(Progress {
                submitted: 0,
                completed: 0,
                written: 0,
                mailbox_written: 0,
                receipt: None,
                error: None,
                mailbox_error: None,
            }),
            done: Condvar::new(),
        });
        let thread_shared = Arc::clone(&shared);
        let thread_disk = disk.clone();
        // A failed spawn drops `rx`, so saves report an error instead of hanging.
        let thread = std::thread::Builder::new()
            .name("fell-draft-writer".into())
            .spawn(move || write_loop(rx, thread_shared, thread_disk))
            .ok();
        Self {
            jobs: Some(jobs),
            shared,
            thread,
            disk,
        }
    }

    /// Queue a save.
    pub(crate) fn submit(&self, job: SaveJob) {
        let mut progress = self.shared.progress.lock().expect("draft writer");
        progress.submitted += 1;
        let number = progress.submitted;
        let sent = self
            .jobs
            .as_ref()
            .is_some_and(|jobs| jobs.send((number, job)).is_ok());
        if !sent {
            progress.completed = number;
            progress.error = Some("the draft writer stopped".into());
            self.shared.done.notify_all();
        }
    }

    pub(crate) fn disk(&self) -> &DraftDisk {
        &self.disk
    }

    pub(crate) fn receipt(&self, revision: u64) -> Option<SaveReceipt> {
        self.shared
            .progress
            .lock()
            .expect("draft writer")
            .receipt
            .filter(|(saved, _)| *saved == revision)
            .map(|(_, receipt)| receipt)
    }

    pub(crate) fn take_error(&self) -> Option<String> {
        self.shared
            .progress
            .lock()
            .expect("draft writer")
            .error
            .take()
    }

    pub(crate) fn take_mailbox_error(&self) -> Option<String> {
        self.shared
            .progress
            .lock()
            .expect("draft writer")
            .mailbox_error
            .take()
    }

    /// A handle that can wait for the queue to drain without the session lock.
    pub(crate) fn waiter(&self) -> SaveWaiter {
        let progress = self.shared.progress.lock().expect("draft writer");
        SaveWaiter {
            shared: Arc::clone(&self.shared),
            until: progress.submitted,
        }
    }
}

impl Drop for DraftWriter {
    fn drop(&mut self) {
        // Closing the channel ends the loop after the queued save.
        self.jobs.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Waits until every save queued before it was made is finished.
pub struct SaveWaiter {
    shared: Arc<Shared>,
    until: u64,
}

impl SaveWaiter {
    /// `Err` when the newest of those saves did not reach `draft.md`.
    pub fn wait(self) -> Result<(), String> {
        self.wait_for(false)
    }

    pub(crate) fn wait_for_mailbox(self) -> Result<(), String> {
        self.wait_for(true)
    }

    pub(crate) fn wait_for_receipt(self, revision: u64) -> Option<SaveReceipt> {
        let shared = Arc::clone(&self.shared);
        self.wait_for_mailbox().ok()?;
        shared
            .progress
            .lock()
            .expect("draft writer")
            .receipt
            .filter(|(saved, _)| *saved == revision)
            .map(|(_, receipt)| receipt)
    }

    fn wait_for(self, mailbox: bool) -> Result<(), String> {
        let mut progress = self.shared.progress.lock().expect("draft writer");
        while progress.completed < self.until {
            progress = self.shared.done.wait(progress).expect("draft writer");
        }
        if progress.written >= self.until {
            return if !mailbox || progress.mailbox_written >= self.until {
                Ok(())
            } else {
                Err(progress
                    .mailbox_error
                    .clone()
                    .unwrap_or_else(|| "the draft was not saved in the mailbox".into()))
            };
        }
        Err(progress
            .error
            .clone()
            .unwrap_or_else(|| "the draft was not saved".into()))
    }
}

fn write_loop(rx: Receiver<(u64, SaveJob)>, shared: Arc<Shared>, disk: DraftDisk) {
    let mut cache = SaveCache::default();
    while let Ok(mut next) = rx.recv() {
        // A server save owns the authorized snapshot. Run it before a later
        // local-only save that might come from an agent after the editor closes.
        while next.1.server.is_none() {
            let Ok(newer) = rx.try_recv() else { break };
            next = newer;
        }
        let (number, job) = next;
        let revision = job.revision;
        let result = job.run(&mut cache, Some(&disk));
        let mut progress = shared.progress.lock().expect("draft writer");
        progress.completed = progress.completed.max(number);
        match result {
            Ok(receipt) => {
                if receipt != SaveReceipt::Pending
                    || progress.receipt.is_none_or(|(saved, _)| saved != revision)
                {
                    progress.receipt = Some((revision, receipt));
                }
                progress.written = progress.written.max(number);
                progress.mailbox_written = progress.mailbox_written.max(number);
            }
            Err(SaveError::Mailbox(err)) => {
                progress.written = progress.written.max(number);
                progress.mailbox_error = Some(err);
            }
            Err(SaveError::File(err)) => progress.error = Some(err),
        }
        shared.done.notify_all();
    }
}

/// The writer and watcher serialize publication of draft.md with reading
/// it back. The editor only clones this handle, so it never waits for I/O.
#[derive(Clone)]
pub struct DraftDisk {
    folder: std::path::PathBuf,
    published: Arc<Mutex<Arc<str>>>,
}

impl DraftDisk {
    fn publish(&self, text: String) -> Result<(), String> {
        let mut published = self.published.lock().expect("draft file");
        workspace::write_draft_file(&self.folder, &text)?;
        *published = text.into();
        Ok(())
    }

    /// Only return content if it differs from Fell's current publication.
    /// A missing file is reported as `NotFound`.
    pub fn read_outside_edit(&self) -> io::Result<Option<String>> {
        self.read_outside_edit_after_open(|| {})
    }

    fn read_outside_edit_after_open(
        &self,
        after_open: impl FnOnce(),
    ) -> io::Result<Option<String>> {
        let path = self.folder.join("draft.md");
        let (mut file, published) = {
            let published = self.published.lock().expect("draft file");
            let file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&path)?;
            (file, Arc::clone(&published))
        };
        after_open();
        let opened = file.metadata()?;
        if !opened.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "draft.md is not a file",
            ));
        }
        let mut text = String::new();
        file.read_to_string(&mut text)?;
        if text == published.as_ref() {
            return Ok(None);
        }
        // An outside write can change the open inode before a newer save
        // replaces the path. Let the event for that replacement observe it.
        let current = match std::fs::symlink_metadata(&path) {
            Ok(current) => current,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        Ok((opened.dev() == current.dev() && opened.ino() == current.ino()).then_some(text))
    }

    pub(crate) fn same_writer(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.published, &other.published)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_superseded_inode_cannot_supply_an_outside_edit() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("draft");
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("draft.md");
        let disk = DraftDisk {
            folder,
            published: Arc::new(Mutex::new("".into())),
        };
        disk.publish("original publication".into()).unwrap();

        let read = disk.read_outside_edit_after_open(|| {
            // The outside write changes the open inode, then Fell replaces
            // the path with a newer inode before the watcher reads.
            std::fs::write(&path, "stale outside text").unwrap();
            disk.publish("newer publication".into()).unwrap();
        });

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "newer publication");
        assert_eq!(read.unwrap(), None);
        assert_eq!(disk.read_outside_edit().unwrap(), None);
    }
}
