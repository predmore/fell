This is `gpui_platform_linux` 0.3.0 (Apache-2.0), GPUI's Linux backend, from
crates.io. It matches tag `v0.3.0` of https://github.com/zed-industries/gpui.
Fell uses `gpui` 0.3.0 itself unchanged. Only `src`, `LICENSE-APACHE` and the
published manifest are kept. Every change is marked `Fell patch` in the source.

The Wayland code that these changes need is private to this crate, so they
cannot live in Fell. Everything else Fell used to patch in gpui 0.2.2 is now
upstream or done in Fell with public GPUI API (see the PR that moved Fell to
gpui 0.3).

## Touchpad momentum (#946)

Wayland compositors hand clients raw finger deltas, so a touchpad flick stopped
dead when the fingers lifted. The backend records finger and continuous scroll
deltas with their compositor timestamps. On `wl_pointer.axis_stop` it starts a
coast from the velocity of the last 100 ms (`src/kinetic_scroll.rs`). Each
window frame callback then dispatches one `ScrollEvent` with the decayed delta,
so every scrollable element coasts and nothing runs while idle. The coast stops
on new finger input, fingers resting on the pad (`zwp_pointer_gestures_v1` hold,
version 3), a button, any key press, pointer motion, or the pointer leaving.
Wheel input never coasts: a frame with discrete steps, or a wheel source, is a
wheel. `gpui_platform_linux::set_kinetic_scrolling(false)` turns it off. The
math is public under `gpui_platform_linux::kinetic_scroll` (doc-hidden), so
Fell's `crates/fell/tests/kinetic_scroll.rs` can test it. X11 is not built.

Files: `src/kinetic_scroll.rs`, `src/linux/wayland/client.rs`.

To drop it: GPUI's Wayland backend would report touchpad scrolls with
`TouchPhase::Started`/`Ended` (from `axis_stop`) and apply the momentum it
already synthesizes for touchscreen pans (`gestures.rs`) to them.

## Rich paste (#526)

`gpui_platform_linux::clipboard::read_html(limit)` returns the `text/html`
another app offers on the Wayland clipboard, so compose can paste rich text as
Markdown. It reads at most `limit` bytes within 250 ms (a slow owner gets the
plain text instead), decodes UTF-8 or BOM-marked UTF-16, and ignores Fell's own
selections. Text reads also accept a bare `text/plain` offer, after the UTF-8
types.

Files: `src/clipboard.rs`, `src/linux/wayland/clipboard.rs`.

To drop it: a GPUI clipboard read that returns HTML (for example a
`ClipboardEntry` for it).

## Clipboard checkpoints (#573)

`gpui_platform_linux::clipboard::checkpoint()` and `matches()` let compose
record its unnamed register without waiting on another app that owns the
clipboard. The Wayland clipboard counts selection changes, and a checkpoint
reads an external selection on the background executor, so a selection the
compositor offers again after a focus change still matches. Without a Wayland
connection on the thread (tests, headless) they return `None`, and Fell compares
`App::read_from_clipboard` instead (`crates/fell/src/platform.rs`).

Files: `src/clipboard.rs`, `src/linux/wayland/clipboard.rs`,
`src/linux/wayland/client.rs` (a thread-local handle to the connection).

To drop it: a GPUI way to tell whether the clipboard changed since a point in
time without a blocking read, such as a change counter on `App`.

## Build

`src/gpui_platform_linux.rs` has `#![allow(warnings)]`. A path dependency gets
no `--cap-lints`, so upstream warnings would show in Fell's builds. The crate is
excluded from Fell's workspace, so Fell's clippy does not lint it.

## Updating

Replace `src` with the new release's, then reapply the `Fell patch` hunks. The
diff against the published crate shows them:

```sh
curl -sL https://static.crates.io/crates/gpui_platform_linux/gpui_platform_linux-0.3.0.crate | tar xz
diff -ru gpui_platform_linux-0.3.0/src vendor/gpui_platform_linux/src
```
