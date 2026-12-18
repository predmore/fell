//! Fell patch: rich paste and clipboard checkpoints on Wayland.
//!
//! GPUI's `App` reads only text and images from the clipboard, and reading
//! another app's selection blocks until that app answers. These functions
//! reach the Wayland connection of the calling (main) thread directly. They
//! return `None` when the thread has no Wayland connection, as in tests,
//! headless runs and X11, so callers can fall back to `App`'s clipboard.

use std::hash::{Hash, Hasher};
use std::sync::{Arc, OnceLock};

use gpui::{BackgroundExecutor, ClipboardEntry, ClipboardItem};

/// The system clipboard as it was when an editor last updated its own
/// register. Compare it later to tell whether another app copied since.
#[derive(Clone)]
pub struct ClipboardCheckpoint {
    generation: Option<u64>,
    contents: Arc<OnceLock<Option<u64>>>,
}

impl ClipboardCheckpoint {
    /// A checkpoint of `item`, for platforms without a Wayland connection.
    pub fn from_item(item: Option<&ClipboardItem>) -> Self {
        Self::ready(None, item)
    }

    pub(crate) fn ready(generation: Option<u64>, item: Option<&ClipboardItem>) -> Self {
        Self {
            generation,
            contents: Arc::new(item.map(fingerprint).into()),
        }
    }

    /// Reads the contents on the background executor. `read` returns `None`
    /// when the owner never answered, which matches nothing.
    pub(crate) fn deferred(
        generation: Option<u64>,
        executor: &BackgroundExecutor,
        read: impl FnOnce() -> Option<Option<ClipboardItem>> + Send + 'static,
    ) -> Self {
        let contents = Arc::new(OnceLock::new());
        let result = contents.clone();
        executor
            .spawn(async move {
                if let Some(value) = read() {
                    let _ = result.set(value.as_ref().map(fingerprint));
                }
            })
            .detach();
        Self {
            generation,
            contents,
        }
    }

    pub(crate) fn matches_generation(&self, generation: u64) -> bool {
        self.generation == Some(generation)
    }

    /// Whether `item` has the contents this checkpoint recorded. False while
    /// a deferred read is still running.
    pub fn matches_item(&self, item: Option<&ClipboardItem>) -> bool {
        self.contents
            .get()
            .is_some_and(|known| *known == item.map(fingerprint))
    }
}

fn fingerprint(item: &ClipboardItem) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for entry in item.entries() {
        std::mem::discriminant(entry).hash(&mut hasher);
        match entry {
            ClipboardEntry::String(text) => {
                text.text.hash(&mut hasher);
                text.metadata.hash(&mut hasher);
            }
            ClipboardEntry::Image(image) => {
                image.format.mime_type().hash(&mut hasher);
                image.id.hash(&mut hasher);
            }
            ClipboardEntry::ExternalPaths(paths) => paths.paths().hash(&mut hasher),
        }
    }
    hasher.finish()
}

/// The `text/html` another app offers on the Wayland clipboard, up to
/// `limit` bytes. It waits at most 250 ms, so a slow owner gets the plain
/// text instead, and decodes UTF-8 or UTF-16. `None` when there is none, it
/// is larger, or the selection is this app's own.
pub fn read_html(limit: usize) -> Option<String> {
    #[cfg(feature = "wayland")]
    {
        crate::linux::fell_read_html(limit)
    }
    #[cfg(not(feature = "wayland"))]
    {
        let _ = limit;
        None
    }
}

/// A checkpoint of the Wayland clipboard that does not wait on another
/// app: its contents are read in the background. `None` without Wayland.
pub fn checkpoint() -> Option<ClipboardCheckpoint> {
    #[cfg(feature = "wayland")]
    {
        crate::linux::fell_clipboard_checkpoint()
    }
    #[cfg(not(feature = "wayland"))]
    None
}

/// Whether the Wayland clipboard still holds `checkpoint`, including after
/// a focus change makes the compositor offer the same selection again.
/// `None` without Wayland.
pub fn matches(checkpoint: &ClipboardCheckpoint) -> Option<bool> {
    #[cfg(feature = "wayland")]
    {
        crate::linux::fell_clipboard_matches(checkpoint)
    }
    #[cfg(not(feature = "wayland"))]
    {
        let _ = checkpoint;
        None
    }
}
