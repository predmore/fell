//! The mail panes as the agent panel opens or closes beside them.
//!
//! The panel takes its slot at once, so the mail panes lay out in a new
//! width that frame. What moved on screen eases there instead: the list's
//! width, and the conversation frame's left and right edges in the window.
//! The frame can move without the list, as when a saved split keeps its
//! list and only the frame's centring gutters change. No GPUI.

use std::time::Instant;

use crate::motion::{self, Motion, Transition};

/// Where the list ends and the conversation frame sits, in window pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Panes {
    pub list: f32,
    pub left: f32,
    pub right: f32,
}

impl Panes {
    fn lerp(self, to: Self, t: f32) -> Self {
        Self {
            list: motion::lerp(self.list, to.list, t),
            left: motion::lerp(self.left, to.left, t),
            right: motion::lerp(self.right, to.right, t),
        }
    }
}

/// What one frame shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Shown {
    /// The list's drawn width.
    pub list: f32,
    /// The frame's drawn left edge.
    pub left: f32,
    /// How far right of its place the panel is drawn, so the frame never
    /// lies under it.
    pub panel_dx: f32,
}

#[derive(Clone, Copy, Default)]
pub(super) struct PaneSlide {
    /// Last frame: whether the panel was open, whether three panes showed,
    /// and what was drawn.
    last: Option<(bool, bool, Panes)>,
    slide: Option<(Panes, Transition)>,
}

impl PaneSlide {
    /// The panes this frame, laid out at `target`. Only opening or closing
    /// the panel between two and three panes slides; a resize across that
    /// width shows the new layout at once, as other resizes do.
    pub fn frame(
        &mut self,
        (open, three): (bool, bool),
        target: Panes,
        motion: &Motion,
        now: Instant,
    ) -> Shown {
        if let Some((was_open, was_three, drawn)) = self.last
            && was_open != open
            && was_three != three
            && drawn != target
        {
            self.slide = motion.start(motion::PANE, now).map(|slide| (drawn, slide));
        }
        let (drawn, panel_dx) = match self.slide {
            Some((from, slide)) if slide.running(now) => {
                let mut drawn = from.lerp(target, slide.progress(now));
                // The frame keeps the width it is laid out at.
                drawn.right = drawn.left + (target.right - target.left);
                // Opening, the panel is going to its slot beside the target
                // frame; closing, it leaves from beside the old one.
                let beside = if three { target.right } else { from.right };
                (drawn, (drawn.right - beside).max(0.0))
            }
            _ => {
                self.slide = None;
                (target, 0.0)
            }
        };
        self.last = Some((open, three, drawn));
        Shown {
            list: drawn.list,
            left: drawn.left,
            panel_dx,
        }
    }

    /// The list's width as last drawn.
    pub fn drawn_list(&self) -> Option<f32> {
        self.last.map(|(_, _, drawn)| drawn.list)
    }

    pub fn running(&self) -> bool {
        self.slide.is_some()
    }

    /// End the slide: the next frame draws the target.
    pub fn settle(&mut self) {
        self.slide = None;
    }

    pub fn settle_if_done(&mut self, now: Instant) {
        if self.slide.is_some_and(|(_, slide)| !slide.running(now)) {
            self.slide = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn panes(list: f32, left: f32, width: f32) -> Panes {
        Panes {
            list,
            left,
            right: left + width,
        }
    }

    /// Each frame of a slide from `from` to `to` as the panel toggles.
    fn slide(from: Panes, to: Panes, opening: bool) -> Vec<(Shown, Panes)> {
        let motion = Motion::new(true);
        let start = Instant::now();
        let mut slide = PaneSlide::default();
        slide.frame((!opening, !opening), from, &motion, start);
        (1..=20)
            .map(|frame| {
                let now = start + Duration::from_millis(frame * 10);
                (slide.frame((opening, opening), to, &motion, now), to)
            })
            .collect()
    }

    #[test]
    fn a_saved_split_glides_the_frame_when_the_panel_opens() {
        // 1920 px, a saved 30 % split: the list stays 576 px; the frame's
        // gutters shrink from 250 px to none as the panel takes 567 px.
        let from = panes(576.0, 865.0, 780.0);
        let to = panes(576.0, 615.0, 712.0);
        let frames = slide(from, to, true);
        let first = frames[0].0;
        assert_eq!(first.list, 576.0);
        // The frame starts where it was drawn, not at its new place.
        let left = |(shown, _): (Shown, Panes)| shown.left;
        assert!(left(frames[0]) > 800.0, "{}", left(frames[0]));
        let mut previous = 865.0;
        for frame in frames.iter().copied() {
            let now = left(frame);
            assert!(now <= previous && now >= 615.0);
            // The panel stays clear of the frame's right edge.
            assert!(frame.0.panel_dx >= now + 712.0 - to.right - 0.001);
            previous = now;
        }
        assert_eq!(
            frames.last().unwrap().0,
            Shown {
                list: 576.0,
                left: 615.0,
                panel_dx: 0.0
            }
        );
    }

    #[test]
    fn an_automatic_list_and_its_frame_move_together() {
        // 1920 px automatic: the list narrows from 1075 to 508 px and the
        // frame, with no gutters, travels with the list's edge.
        let frames = slide(
            panes(1075.0, 1114.0, 780.0),
            panes(508.0, 547.0, 780.0),
            true,
        );
        for (shown, _) in frames {
            // The frame stays 39 px past the list's edge: its inset.
            assert!((shown.left - shown.list - 39.0).abs() < 0.001);
            assert!(shown.list <= 1075.0 && shown.list >= 508.0);
        }
    }

    #[test]
    fn closing_keeps_the_leaving_panel_clear_of_the_frame() {
        let from = panes(576.0, 615.0, 712.0);
        let to = panes(576.0, 865.0, 780.0);
        // While the frame is still moving; then the panel has gone.
        let moving: Vec<_> = slide(from, to, false)
            .into_iter()
            .filter(|(shown, to)| shown.left < to.left)
            .collect();
        assert!(moving.len() > 5);
        for (shown, _) in moving {
            let right = shown.left + 780.0;
            assert!(shown.panel_dx >= right - from.right - 0.001);
        }
    }

    #[test]
    fn resizes_and_reduced_motion_show_the_target_at_once() {
        let motion = Motion::new(true);
        let now = Instant::now();
        let mut slide = PaneSlide::default();
        slide.frame((true, false), panes(340.0, 400.0, 600.0), &motion, now);
        // Panel still open; the window grew into three panes.
        let shown = slide.frame((true, true), panes(500.0, 540.0, 780.0), &motion, now);
        assert_eq!(
            shown,
            Shown {
                list: 500.0,
                left: 540.0,
                panel_dx: 0.0
            }
        );
        assert!(!slide.running());

        let still = Motion::new(false);
        let mut slide = PaneSlide::default();
        slide.frame((false, false), panes(1075.0, 1114.0, 780.0), &still, now);
        let shown = slide.frame((true, true), panes(508.0, 547.0, 780.0), &still, now);
        assert_eq!(
            shown,
            Shown {
                list: 508.0,
                left: 547.0,
                panel_dx: 0.0
            }
        );
    }

    #[test]
    fn a_reversal_starts_from_what_is_on_screen() {
        let motion = Motion::new(true);
        let start = Instant::now();
        let closed = panes(576.0, 865.0, 780.0);
        let open = panes(576.0, 615.0, 712.0);
        let mut slide = PaneSlide::default();
        slide.frame((false, false), closed, &motion, start);
        slide.frame((true, true), open, &motion, start);
        let mid = start + Duration::from_millis(40);
        let halfway = slide.frame((true, true), open, &motion, mid);
        assert!(halfway.left < closed.left && halfway.left > open.left);
        let back = slide.frame((false, false), closed, &motion, mid);
        assert!((back.left - halfway.left).abs() < 0.001);
    }
}
