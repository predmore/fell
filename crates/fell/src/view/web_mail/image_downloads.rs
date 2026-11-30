//! Originals shared by the two renderers within one message's consent.

use std::collections::VecDeque;
use std::sync::{Arc, Weak};

use fell_render::WebMail;

use super::{CACHE_SIZE, Key, remote_images};

#[derive(Clone)]
pub(super) struct Message {
    pub id: String,
    pub sender: Option<String>,
    pub mail: Weak<WebMail>,
}

impl Message {
    pub(super) fn new(key: &Key) -> Self {
        Self {
            id: key.id.clone(),
            sender: key.sender.clone(),
            mail: Arc::downgrade(&key.mail),
        }
    }

    pub(super) fn matches(&self, key: &Key) -> bool {
        self.id == key.id
            && self.sender == key.sender
            && Weak::ptr_eq(&self.mail, &Arc::downgrade(&key.mail))
    }
}

#[derive(Default)]
pub(super) struct Downloads(VecDeque<Entry>);

struct Entry {
    message: Message,
    download: Arc<remote_images::Download>,
    active: bool,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.download.cancel();
    }
}

impl Downloads {
    pub(super) fn job(&mut self, key: &Key) -> Option<remote_images::DownloadJob> {
        if !key.images {
            return None;
        }
        self.0.retain(|entry| entry.message.mail.strong_count() > 0);
        let index = self.0.iter().position(|entry| entry.message.matches(key));
        let mut entry = index
            .and_then(|index| self.0.remove(index))
            .unwrap_or_else(|| Entry {
                message: Message::new(key),
                download: Arc::default(),
                active: false,
            });
        entry.active = true;
        let job = entry.download.job();
        self.0.push_back(entry);
        self.prune();
        Some(job)
    }

    pub(super) fn prune(&mut self) {
        while self.0.len() > CACHE_SIZE {
            // Both renderers may still be waiting on a download. Keep its
            // consent scope available until that work has been released.
            let Some(index) = self
                .0
                .iter()
                .enumerate()
                .filter(|(_, entry)| Arc::strong_count(&entry.download) == 1)
                .min_by_key(|(_, entry)| entry.active)
                .map(|(index, _)| index)
            else {
                break;
            };
            self.0.remove(index);
        }
    }

    pub(super) fn cancel_unshown(&mut self, shown: impl Fn(&Message) -> bool) {
        for entry in &mut self.0 {
            if entry.active && !shown(&entry.message) {
                entry.active = false;
                entry.download.cancel();
            }
        }
    }

    pub(super) fn retry(&self, id: &str) {
        for entry in &self.0 {
            if entry.message.id == id {
                entry.download.retry();
            }
        }
    }

    pub(super) fn revoke(&mut self, sender: &str) {
        self.0
            .retain(|entry| entry.message.sender.as_deref() != Some(sender));
    }
}
