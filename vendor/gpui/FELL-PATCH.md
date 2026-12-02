This is gpui 0.2.2 (Apache-2.0) from crates.io, vendored for one fix.
Only `src`, `resources`, `build.rs` and the manifest are kept; the
manifest's example targets are removed.

Change (#483): on Wayland, `write_to_clipboard` and `write_to_primary`
sent the last key-press serial with the selection. Before the first key,
or after mouse-only input, that serial is 0 or stale and the compositor
ignores the selection, so a Copy made with the mouse never reached other
apps. A `LastInput` serial, updated on every key and pointer-button event,
is sent instead (`src/platform/linux/wayland/serial.rs`, `client.rs`).

Also (build only): `src/gpui.rs` gains `#![allow(warnings)]`. As a path
dependency, gpui no longer gets cargo's `--cap-lints` for registry crates,
so Fell's `clippy -D warnings` would otherwise fail on upstream warnings
(for example `float_literal_f32_fallback` in `src/taffy.rs`).

Drop this patch once a gpui release sends a valid serial for
pointer-initiated selections.

Also (#526): `App::read_html_from_clipboard(limit)` returns the
`text/html` another app offers on the Wayland clipboard, so compose can
paste rich text as Markdown. It reads at most `limit` bytes within 250 ms
(a slow owner gets the plain text instead), decodes UTF-8 or BOM-marked
UTF-16, and ignores the app's own selections. Text reads also accept a
bare `text/plain` offer, after the UTF-8 types. Other platforms
return None (`src/app.rs`, `src/platform.rs`, `src/platform/linux/platform.rs`,
`src/platform/linux/wayland/client.rs` and `clipboard.rs`).

Also (#582, #584): compose opts in to an estimated height for unseen
items via `ListState::new_with_estimated_item_height` in
`src/elements/list.rs`. Without an estimate, wheel scrolling after a
distant caret jump can skip the intervening source rows because they
have zero height until measured.

Also (#573): `App::clipboard_checkpoint` and `clipboard_matches` let
compose record its unnamed register without waiting on an external
clipboard owner. Wayland uses the offer generation and a bounded
background copy to handle reoffered selections on focus changes. X11
reads the external selection on its background executor.

Also (#503): selectable reader headers recolor a shaped line without
rebuilding its glyph layout (`src/text_system/line.rs`).

Also (#649): Wayland window activation supplies the serial and source
surface of the latest key or pointer press. This lets a keyboard shortcut
in Compose raise the Inbox with an XDG activation token.
