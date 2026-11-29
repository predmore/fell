This is gpui 0.2.2 (Apache-2.0) from crates.io, vendored for one fix.
Only `src`, `resources`, `build.rs` and the manifest are kept; the
manifest's example targets are removed.

Change (#483): on Wayland, `write_to_clipboard` and `write_to_primary`
sent the last key-press serial with the selection. Before the first key,
or after mouse-only input, that serial is 0 or stale and the compositor
ignores the selection, so a Copy made with the mouse never reached other
apps. A `LastInput` serial, updated on every key and pointer-button event,
is sent instead (`src/platform/linux/wayland/serial.rs`, `client.rs`).

Drop this patch once a gpui release sends a valid serial for
pointer-initiated selections.
