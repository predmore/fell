//! What Fell takes from GPUI's Linux backend beyond `App`: the application
//! itself, rich paste and clipboard checkpoints. The backend is patched
//! (`vendor/gpui_platform_linux`); outside a Wayland session, as in tests,
//! the clipboard falls back to `App`.

use gpui::App;

pub(crate) use gpui_platform_linux::clipboard::ClipboardCheckpoint;

/// A GPUI application on the Linux platform: Wayland, or headless when the
/// environment names no display.
pub fn application() -> gpui::Application {
    gpui::Application::with_platform(gpui_platform_linux::current_platform(false))
}

/// The `text/html` another app offers on the clipboard, up to `limit` bytes.
/// `None` when there is none, it is larger, it comes from Fell, or the
/// session is not Wayland.
pub(crate) fn read_html_from_clipboard(limit: usize) -> Option<String> {
    gpui_platform_linux::clipboard::read_html(limit)
}

/// Remember the clipboard without waiting on another app that owns it.
pub(crate) fn clipboard_checkpoint(cx: &App) -> ClipboardCheckpoint {
    gpui_platform_linux::clipboard::checkpoint()
        .unwrap_or_else(|| ClipboardCheckpoint::from_item(cx.read_from_clipboard().as_ref()))
}

/// Whether the clipboard still holds what `checkpoint` saw, including after
/// a focus change offers the same selection again.
pub(crate) fn clipboard_matches(checkpoint: &ClipboardCheckpoint, cx: &App) -> bool {
    gpui_platform_linux::clipboard::matches(checkpoint)
        .unwrap_or_else(|| checkpoint.matches_item(cx.read_from_clipboard().as_ref()))
}
