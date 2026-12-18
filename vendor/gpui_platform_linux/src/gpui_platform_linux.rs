#![cfg(any(target_os = "linux", target_os = "freebsd"))]
// Fell patch: a path dependency gets no `--cap-lints`, so upstream warnings
// would show in Fell's builds.
#![allow(warnings)]
mod linux;

pub use linux::{current_platform, linux_platform};

// Fell patch: touchpad momentum on Wayland. The math is public, and hidden,
// so Fell can test it.
#[doc(hidden)]
pub mod kinetic_scroll;
pub use kinetic_scroll::{kinetic_scrolling_enabled, set_kinetic_scrolling};

// Fell patch: rich paste and clipboard checkpoints.
pub mod clipboard;
