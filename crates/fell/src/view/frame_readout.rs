//! An opt-in readout of the inbox frame interval measured by FELL_FRAME_LOG.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    App, Context, Div, InteractiveElement, ParentElement, StatefulInteractiveElement, Styled,
    WeakEntity, Window, div, prelude::FluentBuilder, px, rgb,
};

use crate::motion::{self, Motion, Transition};
use crate::theme::Theme;

use super::{Inbox, bar_px};

const WINDOW: usize = 120;
const UPDATE: Duration = Duration::from_millis(250);

#[derive(Default)]
pub(super) struct FrameReadout(Option<State>);

struct State {
    samples: Rc<RefCell<Samples>>,
    enabled: bool,
    fade: Option<(f32, Transition)>,
}

impl State {
    fn opacity(&self, now: Instant) -> f32 {
        let target = f32::from(self.enabled);
        self.fade.map_or(target, |(from, fade)| {
            motion::lerp(from, target, fade.progress(now))
        })
    }
}

impl FrameReadout {
    pub(super) fn toggle(&mut self, motion: Motion, now: Instant) {
        let previous = self.0.take();
        let from = previous.as_ref().map_or(0., |state| state.opacity(now));
        let fade = motion.start(motion::FADE, now).map(|fade| (from, fade));
        self.0 = match previous {
            Some(mut state) if state.enabled => fade.map(|fade| {
                state.enabled = false;
                state.fade = Some(fade);
                state
            }),
            _ => Some(State {
                samples: Rc::new(RefCell::new(Samples {
                    times: VecDeque::with_capacity(WINDOW),
                    ..Samples::default()
                })),
                enabled: true,
                fade,
            }),
        };
    }

    pub(super) fn frame(&mut self, motion: Motion, now: Instant) -> Option<Frame> {
        let state = self.0.as_mut()?;
        let animating = motion.enabled() && state.fade.is_some_and(|(_, fade)| fade.running(now));
        if !animating {
            state.fade = None;
            if !state.enabled {
                self.0 = None;
                return None;
            }
        }
        Some(Frame {
            reading: state.samples.borrow().shown,
            clickable: state.enabled,
            opacity: state.opacity(now),
            animating,
        })
    }

    pub(super) fn sample(&self, started: Instant, cx: &Context<Inbox>) -> Option<PendingFrame> {
        let state = self.0.as_ref().filter(|state| state.enabled)?;
        // Publishing schedules one refresh. Skip its paint so the readout
        // doesn't measure its own update and keep an idle window drawing.
        if std::mem::take(&mut state.samples.borrow_mut().skip_next) {
            return None;
        }
        Some(PendingFrame {
            samples: state.samples.clone(),
            inbox: cx.weak_entity(),
            started,
        })
    }
}

#[derive(Default)]
struct Samples {
    times: VecDeque<Duration>,
    shown: Option<[u16; 2]>,
    pending: bool,
    skip_next: bool,
}

impl Samples {
    fn record(&mut self, elapsed: Duration) -> Option<Duration> {
        if self.times.len() == WINDOW {
            self.times.pop_front();
        }
        self.times.push_back(elapsed);
        if std::mem::replace(&mut self.pending, true) {
            return None;
        }
        Some(self.shown.map_or(Duration::ZERO, |_| UPDATE))
    }

    fn publish(&mut self) -> bool {
        self.pending = false;
        let Some(last) = self.times.back().copied() else {
            return false;
        };
        let mut sorted = [Duration::ZERO; WINDOW];
        let sorted = &mut sorted[..self.times.len()];
        for (slot, sample) in sorted.iter_mut().zip(&self.times) {
            *slot = *sample;
        }
        sorted.sort_unstable();
        let p95 = sorted[(sorted.len() * 95).div_ceil(100) - 1];
        let tenths = |value: Duration| (value.as_secs_f64() * 10_000.).round().min(10_000.) as u16;
        let reading = Some([tenths(last), tenths(p95)]);
        if self.shown == reading {
            return false;
        }
        self.shown = reading;
        self.skip_next = true;
        true
    }
}

pub(super) struct PendingFrame {
    samples: Rc<RefCell<Samples>>,
    inbox: WeakEntity<Inbox>,
    started: Instant,
}

impl PendingFrame {
    pub(super) fn painted(self, at: Instant, cx: &mut App) {
        let delay = self
            .samples
            .borrow_mut()
            .record(at.duration_since(self.started));
        let Some(delay) = delay else { return };
        cx.spawn(async move |cx| {
            cx.background_executor().timer(delay).await;
            let _ = self.inbox.update(cx, |inbox, cx| {
                if let Some(state) = inbox.frame_readout.0.as_ref()
                    && state.enabled
                    && Rc::ptr_eq(&state.samples, &self.samples)
                    && self.samples.borrow_mut().publish()
                {
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

pub(super) struct Frame {
    reading: Option<[u16; 2]>,
    clickable: bool,
    opacity: f32,
    pub(super) animating: bool,
}

impl Frame {
    pub(super) fn draw(
        self,
        theme: &Theme,
        width: f32,
        size: f32,
        window: &Window,
        cx: &Context<Inbox>,
    ) -> (f32, Div) {
        let caption = if width < 420. { "" } else { "Frame" };
        let mono = theme
            .mono_family
            .clone()
            .unwrap_or_else(|| "DejaVu Sans Mono".to_owned());
        let ui = theme.ui_family.as_ref();
        let figures = bar_px(window, "999.9", size, Some(&mono)).ceil();
        let measure = |text| bar_px(window, text, size, ui).ceil();
        let gap = 4.;
        let group_gap = 12.;
        let room = 2. * (figures + measure("ms"))
            + measure("p95")
            + 3. * gap
            + 2. * group_gap
            + measure("·")
            + if caption.is_empty() {
                0.
            } else {
                measure(caption) + gap
            };
        let metric = |caption: &str, index| {
            let displayed = self.reading.map_or_else(
                || "—".into(),
                |reading| match reading[index] {
                    10_000 => ">999".into(),
                    value => format!("{}.{}", value / 10, value % 10),
                },
            );
            div()
                .flex()
                .items_baseline()
                .gap(px(gap))
                .when(!caption.is_empty(), |label| label.child(caption.to_owned()))
                .child(
                    div()
                        .w(px(figures))
                        .font_family(mono.clone())
                        .text_right()
                        .child(displayed),
                )
                .child("ms")
        };
        let mut label = div()
            .id("frame-times")
            .flex()
            .items_center()
            .gap(px(group_gap))
            .h_full()
            .whitespace_nowrap()
            .text_color(rgb(theme.dimmed))
            .child(metric(caption, 0))
            .child("·")
            .child(metric("p95", 1));
        if self.clickable {
            let foreground = theme.foreground;
            label = label
                .cursor_pointer()
                .hover(move |style| style.text_color(rgb(foreground)))
                .on_click(cx.listener(|inbox, _, _, cx| inbox.toggle_frame_times(cx)));
        }
        (
            room,
            div()
                .w(px(room))
                .h_full()
                .flex_none()
                .opacity(self.opacity)
                .child(label),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publishes_the_latest_sample_and_nearest_rank_p95_of_the_bounded_window() {
        let mut samples = Samples::default();
        for ms in 1..=121 {
            let delay = samples.record(Duration::from_millis(ms));
            assert_eq!(delay, (ms == 1).then_some(Duration::ZERO));
        }
        assert!(samples.publish());
        // The retained window is 2..=121 and the 114th ranked sample is 115.
        assert_eq!(samples.shown, Some([1210, 1150]));
        assert!(samples.skip_next);
        assert!(!samples.publish());
        assert_eq!(samples.record(Duration::from_millis(10)), Some(UPDATE));
    }
}
