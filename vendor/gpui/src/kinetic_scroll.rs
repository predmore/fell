//! Touchpad momentum ("kinetic scrolling") for platforms whose compositor
//! hands clients raw finger deltas, as Wayland does.
//!
//! The platform backend feeds [`KineticScroll`] the scroll deltas of each
//! finger frame with the compositor's millisecond timestamps. When the
//! fingers lift (`wl_pointer.axis_stop`), [`KineticScroll::release`]
//! estimates the fling velocity from the deltas just before the lift, and
//! [`KineticScroll::tick`] then yields one decaying delta per presented
//! frame until the coast falls below [`STOP_VELOCITY`].
//!
//! The coast is an exponential slowdown, `v(t) = v0 * e^(-t / DECAY)`, so the
//! distance it covers, `v0 * DECAY * (1 - e^(-t / DECAY))`, only ever
//! approaches its end: there is no overshoot and nothing to snap back. Each
//! tick is computed from the time since the lift, not the time since the
//! last tick, so a late or skipped frame catches up rather than slowing the
//! coast down.
//!
//! The deltas arrive after the compositor and libinput applied natural
//! scrolling and any scroll factor, so the coast follows both.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static ENABLED: AtomicBool = AtomicBool::new(true);

/// Turns touchpad momentum on or off for every window. It is on by default.
/// A coast that is already running finishes either way.
pub fn set_kinetic_scrolling(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

/// Whether a touchpad flick keeps scrolling after the fingers lift.
pub fn kinetic_scrolling_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Only finger deltas this close to the lift count toward its velocity.
pub const VELOCITY_WINDOW_MS: u32 = 100;
/// Fingers that rest this long before lifting stop the scroll where it is.
pub const IDLE_LIFT_MS: u32 = 50;
/// Slower lifts don't coast, so a careful drag lands where it was left.
/// Applied per axis, which also drops the small sideways drift of a
/// vertical flick. Pixels per second.
pub const MIN_FLING_VELOCITY: f32 = 150.0;
/// The fastest fling, per axis, in pixels per second. It coasts
/// `MAX_FLING_VELOCITY * DECAY` = 2000 px.
pub const MAX_FLING_VELOCITY: f32 = 8000.0;
/// Time constant of the slowdown. A fling coasts `velocity * DECAY` in
/// total, two thirds of it in the first `DECAY`. This is GTK's deceleration
/// friction of 4 per second.
pub const DECAY: Duration = Duration::from_millis(250);
/// The coast ends below this speed, under half a pixel per frame at 60 Hz.
/// Pixels per second.
pub const STOP_VELOCITY: f32 = 20.0;
/// At most this many finger deltas are kept, which covers the velocity
/// window at any touchpad report rate.
const MAX_SAMPLES: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Sample {
    time_ms: u32,
    delta: [f32; 2],
}

/// Recent finger deltas, and the fling velocity they make on lift.
#[derive(Clone, Debug, Default)]
pub struct VelocityTracker {
    samples: VecDeque<Sample>,
}

impl VelocityTracker {
    /// Records one frame of finger deltas at the compositor's `time_ms`.
    pub fn push(&mut self, time_ms: u32, delta: [f32; 2]) {
        self.samples
            .retain(|sample| time_ms.wrapping_sub(sample.time_ms) <= VELOCITY_WINDOW_MS);
        if self.samples.len() == MAX_SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back(Sample { time_ms, delta });
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }

    /// The velocity in pixels per second of the fingers lifting at `time_ms`,
    /// or `None` when they rested first or moved too little to fling. Clears
    /// the history either way.
    pub fn release(&mut self, time_ms: u32) -> Option<[f32; 2]> {
        let samples = std::mem::take(&mut self.samples);
        let last = samples.back()?;
        if time_ms.wrapping_sub(last.time_ms) > IDLE_LIFT_MS {
            return None;
        }
        let recent: Vec<_> = samples
            .iter()
            .filter(|sample| time_ms.wrapping_sub(sample.time_ms) <= VELOCITY_WINDOW_MS)
            .collect();
        let first = recent.first()?;
        let span_ms = last.time_ms.wrapping_sub(first.time_ms);
        if span_ms == 0 {
            return None;
        }
        // The first delta covers the time before `first`, so it is left out.
        let mut distance = [0.0; 2];
        for sample in &recent[1..] {
            distance[0] += sample.delta[0];
            distance[1] += sample.delta[1];
        }
        let seconds = span_ms as f32 / 1000.0;
        let velocity = distance.map(|d| {
            let v = (d / seconds).clamp(-MAX_FLING_VELOCITY, MAX_FLING_VELOCITY);
            if v.abs() < MIN_FLING_VELOCITY { 0.0 } else { v }
        });
        (velocity != [0.0; 2]).then_some(velocity)
    }
}

/// One fling slowing to a stop.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Coast {
    velocity: [f32; 2],
    /// Distance already handed out, per axis.
    travelled: [f32; 2],
}

impl Coast {
    pub fn new(velocity: [f32; 2]) -> Self {
        Self {
            velocity,
            travelled: [0.0; 2],
        }
    }

    /// How far the coast has moved `elapsed` after the lift.
    pub fn offset(&self, elapsed: Duration) -> [f32; 2] {
        let tau = DECAY.as_secs_f32();
        let spent = 1.0 - (-elapsed.as_secs_f32() / tau).exp();
        self.velocity.map(|v| v * tau * spent)
    }

    /// The speed per axis `elapsed` after the lift.
    pub fn velocity(&self, elapsed: Duration) -> [f32; 2] {
        let remaining = (-elapsed.as_secs_f32() / DECAY.as_secs_f32()).exp();
        self.velocity.map(|v| v * remaining)
    }

    /// The delta to scroll by for a frame `elapsed` after the lift, or `None`
    /// once the coast has slowed below [`STOP_VELOCITY`].
    pub fn step(&mut self, elapsed: Duration) -> Option<[f32; 2]> {
        let [vx, vy] = self.velocity(elapsed);
        if vx.abs().max(vy.abs()) < STOP_VELOCITY {
            return None;
        }
        let offset = self.offset(elapsed);
        let delta = [offset[0] - self.travelled[0], offset[1] - self.travelled[1]];
        self.travelled = offset;
        Some(delta)
    }
}

/// The finger history and the running coast of one pointer.
#[derive(Clone, Debug, Default)]
pub struct KineticScroll {
    tracker: VelocityTracker,
    coast: Option<(Coast, Instant)>,
}

impl KineticScroll {
    /// A frame of finger deltas. New finger movement ends any coast. A zero
    /// delta is not movement: Hyprland sends one with the lift.
    pub fn track(&mut self, time_ms: u32, delta: [f32; 2]) {
        if delta == [0.0; 2] {
            return;
        }
        self.coast = None;
        self.tracker.push(time_ms, delta);
    }

    /// The fingers lifted at `time_ms` (compositor time) and `now`. Starts a
    /// coast when they were flicked and momentum is on. Returns whether one
    /// started.
    pub fn release(&mut self, time_ms: u32, now: Instant) -> bool {
        let velocity = self.tracker.release(time_ms);
        self.coast = velocity
            .filter(|_| kinetic_scrolling_enabled())
            .map(|velocity| (Coast::new(velocity), now));
        self.coast.is_some()
    }

    /// Stops any coast and forgets the finger history: a click, a key, a
    /// wheel notch, fingers resting on the pad, or the pointer leaving.
    pub fn cancel(&mut self) {
        self.coast = None;
        self.tracker.clear();
    }

    pub fn is_coasting(&self) -> bool {
        self.coast.is_some()
    }

    /// The delta to scroll by in the frame presented at `now`. `None` when
    /// nothing is coasting, which also ends a coast that has run out.
    pub fn tick(&mut self, now: Instant) -> Option<[f32; 2]> {
        let (coast, start) = self.coast.as_mut()?;
        let delta = coast.step(now.saturating_duration_since(*start));
        if delta.is_none() {
            self.coast = None;
        }
        delta
    }
}
