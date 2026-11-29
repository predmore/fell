//! Consent-scoped downloads for the native HTML reader.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Instant;

use fell_render::WebMail;
use gpui::{AppContext, Context};

use super::{Inbox, Key, Prompt, remote_images};
use crate::motion::{self, Transition};

const CACHE_SIZE: usize = 6;

#[derive(Default)]
pub(super) struct Downloads {
    pending: Option<Pending>,
    cached: VecDeque<Loaded>,
}

#[derive(Clone)]
struct Message {
    id: String,
    sender: Option<String>,
    mail: Weak<WebMail>,
}

impl Message {
    fn new(key: &Key) -> Self {
        Self {
            id: key.id.clone(),
            sender: key.sender.clone(),
            mail: Arc::downgrade(&key.mail),
        }
    }

    fn matches(&self, key: &Key) -> bool {
        self.id == key.id && Weak::ptr_eq(&self.mail, &Arc::downgrade(&key.mail))
    }
}

struct Pending {
    message: Message,
    allowed: Arc<AtomicBool>,
    _task: gpui::Task<()>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.allowed.store(false, Ordering::Release);
    }
}

struct Loaded {
    message: Message,
    pictures: Arc<crate::render::RemotePictures>,
    rasters: Arc<remote_images::RasterCache>,
    prior: Option<Arc<crate::render::RemotePictures>>,
    failure: Option<remote_images::UnavailableImages>,
    fade: Option<Transition>,
    retry: bool,
    retried: bool,
}

#[derive(Clone)]
pub(super) struct Frame {
    pub pictures: Option<Arc<crate::render::RemotePictures>>,
    pub prior: Option<Arc<crate::render::RemotePictures>>,
    pub progress: f32,
    pub loading: bool,
    fade: Option<Transition>,
}

impl Frame {
    pub(super) fn at(&self, now: Instant) -> Self {
        Self {
            progress: motion::progress(self.fade.as_ref(), now),
            ..self.clone()
        }
    }
}

impl Downloads {
    #[cfg(test)]
    pub(super) fn install_test_pictures(
        &mut self,
        key: &Key,
        pictures: crate::render::RemotePictures,
    ) {
        self.cached.push_back(Loaded {
            message: Message::new(key),
            pictures: Arc::new(pictures),
            rasters: Arc::default(),
            prior: None,
            failure: None,
            fade: None,
            retry: false,
            retried: false,
        });
    }

    fn get(&self, key: &Key) -> Option<&Loaded> {
        self.cached
            .iter()
            .find(|cached| cached.message.matches(key))
    }

    pub(super) fn rasters_for(&self, key: &Key) -> Option<Arc<remote_images::RasterCache>> {
        if !key.images {
            return None;
        }
        self.get(key).map(|loaded| Arc::clone(&loaded.rasters))
    }

    pub(super) fn frame(&self, key: &Key, loading: bool) -> Frame {
        let loaded = key.images.then(|| self.get(key)).flatten();
        Frame {
            pictures: loaded.map(|loaded| Arc::clone(&loaded.pictures)),
            prior: loaded.and_then(|loaded| loaded.prior.clone()),
            progress: 1.,
            loading: loading && loaded.is_none_or(|loaded| loaded.retry),
            fade: loaded.and_then(|loaded| loaded.fade),
        }
    }

    pub(super) fn prompt(&self, key: &Key, verified: bool, always: bool) -> Prompt {
        let Some(loaded) = self.get(key).filter(|loaded| !loaded.retry) else {
            return Prompt::Loading { verified, always };
        };
        if let Some(failure) = &loaded.failure {
            Prompt::NativeUnavailable {
                verified,
                always,
                failure: failure.clone(),
                retried: loaded.retried,
            }
        } else if always {
            Prompt::AllowedSender
        } else {
            Prompt::AllowedOnce { verified }
        }
    }

    pub(super) fn needs_download(&self, key: &Key) -> bool {
        self.get(key).is_none_or(|loaded| loaded.retry)
    }

    pub(super) fn pending_for(&self, key: &Key) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| pending.message.matches(key))
    }

    pub(super) fn has_download(&self, key: &Key) -> bool {
        self.get(key).is_some() || self.pending_for(key)
    }

    pub(super) fn has_pictures(&self, key: &Key) -> bool {
        self.get(key)
            .is_some_and(|loaded| loaded.pictures.images().next().is_some())
    }

    pub(super) fn awaiting(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn cancel(&mut self) {
        self.pending = None;
    }

    pub(super) fn retry(&mut self, id: &str) {
        for loaded in &mut self.cached {
            if loaded.message.id == id && loaded.failure.is_some() {
                loaded.retry = true;
            }
        }
    }

    pub(super) fn request(&mut self, key: &Key, urls: &[String], cx: &mut Context<Inbox>) {
        debug_assert!(self.pending.is_none());
        let previous = self.get(key).map(|loaded| Arc::clone(&loaded.pictures));
        let rasters = self.rasters_for(key);
        let urls = urls.to_vec();
        let allowed = Arc::new(AtomicBool::new(true));
        let permission = Arc::clone(&allowed);
        let ticket = Arc::clone(&allowed);
        let message = Message::new(key);
        let install = message.clone();
        let task = cx.spawn(async move |this, cx| {
            let native = previous.clone();
            let (pictures, rasters, failure) = cx
                .background_spawn(async move {
                    let reuse = (
                        native.as_deref().cloned().unwrap_or_default(),
                        rasters.as_deref().cloned().unwrap_or_default(),
                    );
                    remote_images::native_page(&urls, reuse, || permission.load(Ordering::Acquire))
                })
                .await;
            let _ = this.update(cx, |inbox, cx| {
                let loads = &mut inbox.web_mail.native_images;
                if loads
                    .pending
                    .as_ref()
                    .is_none_or(|pending| !Arc::ptr_eq(&pending.allowed, &ticket))
                {
                    return;
                }
                loads.cancel();
                loads.cached.retain(|prior| {
                    prior.message.id != install.id
                        || !Weak::ptr_eq(&prior.message.mail, &install.mail)
                });
                loads.cached.push_back(Loaded {
                    retried: previous.is_some(),
                    message: install,
                    pictures: Arc::new(pictures),
                    rasters: Arc::new(rasters),
                    prior: previous,
                    failure,
                    fade: inbox
                        .motion
                        .motion
                        .start(motion::FADE, inbox.motion.clock.now()),
                    retry: false,
                });
                cx.notify();
            });
        });
        self.pending = Some(Pending {
            message,
            allowed,
            _task: task,
        });
    }

    pub(super) fn prune(&mut self, cx: &mut Context<Inbox>) {
        while self.cached.len() > CACHE_SIZE {
            // A frame can still use an expanded card above the viewport to
            // lay out the conversation and keep the scroll position steady.
            let Some(old) = self
                .cached
                .iter()
                .position(|entry| Arc::strong_count(&entry.pictures) == 1)
            else {
                break;
            };
            let old = self.cached.remove(old).expect("cache entry");
            Self::release_pictures(&old.pictures, cx);
        }
    }

    pub(super) fn evict_sender(&mut self, sender: &str, cx: &mut Context<Inbox>) {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.message.sender.as_deref() == Some(sender))
        {
            self.cancel();
        }
        self.cached.retain(|entry| {
            let remove = entry.message.sender.as_deref() == Some(sender);
            if remove {
                Self::release_pictures(&entry.pictures, cx);
            }
            !remove
        });
    }

    pub(super) fn release(&mut self, app: &mut gpui::App) {
        self.cancel();
        for entry in self.cached.drain(..) {
            Self::release_pictures(&entry.pictures, app);
        }
    }

    fn release_pictures(pictures: &crate::render::RemotePictures, app: &mut gpui::App) {
        super::retire_images(pictures.images().cloned(), app);
    }
}
