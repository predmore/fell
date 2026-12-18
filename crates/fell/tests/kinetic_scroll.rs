//! The touchpad momentum math in Fell's GPUI Linux backend patch
//! (`vendor/gpui_platform_linux/src/kinetic_scroll.rs`), driven with synthetic finger
//! sequences. GPUI is not a workspace member, so tests inside it would not run.

use std::time::{Duration, Instant};

use gpui_platform_linux::kinetic_scroll::{
    Coast, DECAY, IDLE_LIFT_MS, KineticScroll, MAX_FLING_VELOCITY, STOP_VELOCITY, VelocityTracker,
};

/// Finger frames every `interval` ms from `start`, each moving `delta`.
/// Returns the time of the last frame.
fn flick(tracker: &mut VelocityTracker, start: u32, interval: u32, deltas: &[[f32; 2]]) -> u32 {
    let mut time = start;
    for delta in deltas {
        tracker.push(time, *delta);
        time += interval;
    }
    time - interval
}

fn close(a: f32, b: f32, tolerance: f32) -> bool {
    (a - b).abs() <= tolerance
}

#[test]
fn steady_flick_measures_its_speed() {
    let mut tracker = VelocityTracker::default();
    // 30 px every 10 ms is 3000 px/s downward.
    let last = flick(&mut tracker, 1_000, 10, &[[0.0, 30.0]; 12]);
    let [vx, vy] = tracker.release(last + 8).unwrap();
    assert_eq!(vx, 0.0);
    assert!(close(vy, 3000.0, 1.0), "{vy}");
}

#[test]
fn only_the_deltas_just_before_the_lift_count() {
    let mut tracker = VelocityTracker::default();
    // A slow drag, then a fast flick in the last 100 ms.
    let slow_end = flick(&mut tracker, 0, 10, &[[0.0, 2.0]; 40]);
    let last = flick(&mut tracker, slow_end + 10, 10, &[[0.0, -40.0]; 10]);
    let [_, vy] = tracker.release(last + 5).unwrap();
    assert!(close(vy, -4000.0, 1.0), "{vy}");
}

#[test]
fn resting_before_lifting_does_not_fling() {
    let mut tracker = VelocityTracker::default();
    let last = flick(&mut tracker, 0, 10, &[[0.0, 30.0]; 10]);
    assert_eq!(tracker.release(last + IDLE_LIFT_MS + 1), None);
}

#[test]
fn slow_lifts_and_sideways_drift_do_not_coast() {
    let mut tracker = VelocityTracker::default();
    // 1 px per 10 ms is 100 px/s, under the fling threshold.
    let last = flick(&mut tracker, 0, 10, &[[0.0, 1.0]; 10]);
    assert_eq!(tracker.release(last + 5), None);

    // A vertical flick with a little sideways drift coasts straight.
    let last = flick(&mut tracker, 5_000, 10, &[[0.5, 25.0]; 10]);
    let [vx, vy] = tracker.release(last + 5).unwrap();
    assert_eq!(vx, 0.0);
    assert!(close(vy, 2500.0, 1.0), "{vy}");
}

#[test]
fn a_single_frame_or_an_empty_history_does_not_fling() {
    let mut tracker = VelocityTracker::default();
    assert_eq!(tracker.release(100), None);
    tracker.push(100, [0.0, 80.0]);
    assert_eq!(tracker.release(105), None);
}

#[test]
fn release_forgets_the_history() {
    let mut tracker = VelocityTracker::default();
    let last = flick(&mut tracker, 0, 10, &[[0.0, 30.0]; 10]);
    assert!(tracker.release(last + 5).is_some());
    assert_eq!(tracker.release(last + 6), None);
}

#[test]
fn extreme_flicks_are_capped() {
    let mut tracker = VelocityTracker::default();
    let last = flick(&mut tracker, 0, 5, &[[-500.0, 500.0]; 10]);
    assert_eq!(
        tracker.release(last + 5),
        Some([-MAX_FLING_VELOCITY, MAX_FLING_VELOCITY])
    );
}

#[test]
fn timestamps_that_wrap_still_measure() {
    let mut tracker = VelocityTracker::default();
    let mut time = u32::MAX - 45;
    for _ in 0..10 {
        tracker.push(time, [0.0, 20.0]);
        time = time.wrapping_add(10);
    }
    let last = time.wrapping_sub(10);
    let [_, vy] = tracker.release(last.wrapping_add(5)).unwrap();
    assert!(close(vy, 2000.0, 1.0), "{vy}");
}

#[test]
fn coast_slows_monotonically_and_never_overshoots() {
    let mut coast = Coast::new([0.0, 2000.0]);
    let limit = 2000.0 * DECAY.as_secs_f32();
    let mut position = 0.0;
    let mut last_delta = f32::INFINITY;
    let mut frames = 0;
    let frame = Duration::from_micros(16_667);
    while let Some([dx, dy]) = coast.step(frame * (frames + 1)) {
        assert_eq!(dx, 0.0);
        assert!(dy > 0.0, "frame {frames} moved backwards: {dy}");
        assert!(
            dy <= last_delta,
            "frame {frames} sped up: {dy} > {last_delta}"
        );
        last_delta = dy;
        position += dy;
        assert!(position < limit);
        frames += 1;
    }
    // 2000 px/s coasts 500 px and stops after about 1.15 s.
    assert!(close(
        position,
        limit,
        STOP_VELOCITY * DECAY.as_secs_f32() + 0.5
    ));
    assert!((60..=90).contains(&frames), "{frames} frames");
}

#[test]
fn late_frames_catch_up_to_the_same_curve() {
    let mut smooth = Coast::new([0.0, -3000.0]);
    let mut choppy = Coast::new([0.0, -3000.0]);
    let mut smooth_total = 0.0;
    for frame in 1..=30 {
        smooth_total += smooth.step(Duration::from_millis(10 * frame)).unwrap()[1];
    }
    let mut choppy_total = 0.0;
    for ms in [40, 50, 200, 300] {
        choppy_total += choppy.step(Duration::from_millis(ms)).unwrap()[1];
    }
    assert!(close(smooth_total, choppy_total, 0.01));
    assert!(close(
        smooth_total,
        choppy.offset(Duration::from_millis(300))[1],
        0.01
    ));
}

#[test]
fn coast_ends_below_the_stop_speed() {
    let mut coast = Coast::new([0.0, 1000.0]);
    // 1000 * e^(-t / 0.25 s) < 20 after t = 0.25 s * ln(50) ≈ 978 ms.
    assert!(coast.step(Duration::from_millis(970)).is_some());
    assert_eq!(coast.step(Duration::from_millis(990)), None);
}

#[test]
fn new_fingers_and_cancel_stop_a_coast() {
    let start = Instant::now();
    let mut kinetic = KineticScroll::default();
    for i in 0..10 {
        kinetic.track(i * 10, [0.0, 30.0]);
    }
    assert!(kinetic.release(95, start));
    assert!(kinetic.tick(start + Duration::from_millis(16)).is_some());

    // Fingers back on the pad stop it at once.
    kinetic.track(500, [0.0, 1.0]);
    assert!(!kinetic.is_coasting());
    assert_eq!(kinetic.tick(start + Duration::from_millis(32)), None);

    for i in 0..10 {
        kinetic.track(1_000 + i * 10, [0.0, 30.0]);
    }
    assert!(kinetic.release(1_095, start));
    kinetic.cancel();
    assert_eq!(kinetic.tick(start + Duration::from_millis(16)), None);
    // The history went with it, so a stray stop does not restart it.
    assert!(!kinetic.release(1_096, start));
}

#[test]
fn a_finished_coast_stops_ticking() {
    let start = Instant::now();
    let mut kinetic = KineticScroll::default();
    for i in 0..10 {
        kinetic.track(i * 10, [0.0, 30.0]);
    }
    assert!(kinetic.release(95, start));
    assert_eq!(kinetic.tick(start + Duration::from_secs(5)), None);
    assert!(!kinetic.is_coasting());
}

#[test]
fn a_zero_delta_with_the_lift_is_not_movement() {
    // Hyprland sends a zero axis value alongside axis_stop. Fingers that
    // rested 60 ms before lifting must still not fling.
    let start = Instant::now();
    let mut kinetic = KineticScroll::default();
    for i in 0..4 {
        kinetic.track(i * 10, [0.0, 30.0]);
    }
    kinetic.track(90, [0.0, 0.0]);
    assert!(!kinetic.release(90, start));

    // And a zero delta does not cancel a running coast.
    for i in 0..10 {
        kinetic.track(1_000 + i * 10, [0.0, 30.0]);
    }
    kinetic.track(1_095, [0.0, 0.0]);
    assert!(kinetic.release(1_095, start));
    kinetic.track(1_100, [0.0, 0.0]);
    assert!(kinetic.is_coasting());
}
