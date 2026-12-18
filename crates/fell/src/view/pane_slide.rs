//! The mail panes as the agent panel opens or closes beside them.
//!
//! The panel takes its slot at once, so the mail panes lay out in a new
//! width that frame. What moved on screen eases there instead: the list's
//! width, and the conversation frame's left and right edges in the window.
//! The frame can move without the list, as when a saved split keeps its
//! list and only the frame's centring gutters change. No GPUI.

use std::time::Instant;

use crate::motion::{self, Motion, Transition};

/// How the mail panes are laid out: the mail area's width, the split
/// (list and divider) and the list's width.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Layout {
    pub width: f32,
    pub split: f32,
    pub list: f32,
}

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

/// Where a slide starts.
#[derive(Clone, Copy)]
enum From {
    /// The old layout, placed again each frame, so motion that runs
    /// alongside (reading mode sliding the pane) keeps moving it.
    Layout(Layout),
    /// Where a slide that turned back had got to.
    Drawn(Panes),
}

#[derive(Clone, Copy)]
struct Last {
    open: bool,
    three: bool,
    layout: Layout,
    drawn: Panes,
    sliding: bool,
}

#[derive(Clone, Copy, Default)]
pub(super) struct PaneSlide {
    last: Option<Last>,
    slide: Option<(From, Transition)>,
}

impl PaneSlide {
    /// The panes this frame, laid out at `target`; `place` says where a
    /// layout puts them now. Only opening or closing the panel between two
    /// and three panes slides. A resize shows the new layout at once, as
    /// other resizes do, even mid-slide.
    pub fn frame(
        &mut self,
        (open, three): (bool, bool),
        target: Layout,
        place: impl Fn(Layout) -> Panes,
        motion: &Motion,
        now: Instant,
    ) -> Shown {
        let goal = place(target);
        if let Some(last) = self.last {
            if last.open == open && (last.three != three || last.layout != target) {
                self.slide = None;
            } else if last.open != open && last.three != three && last.drawn != goal {
                let from = if last.sliding {
                    From::Drawn(last.drawn)
                } else {
                    From::Layout(last.layout)
                };
                self.slide = motion.start(motion::PANE, now).map(|slide| (from, slide));
            }
        }
        let (drawn, panel_dx) = match self.slide {
            Some((from, slide)) if slide.running(now) => {
                let from = match from {
                    From::Layout(layout) => place(layout),
                    From::Drawn(drawn) => drawn,
                };
                let mut drawn = from.lerp(goal, slide.progress(now));
                // The frame keeps the width it is laid out at.
                drawn.right = drawn.left + (goal.right - goal.left);
                // Opening, the panel is going to its slot beside the new
                // frame; closing, it leaves from beside the old one.
                let beside = if three { goal.right } else { from.right };
                (drawn, (drawn.right - beside).max(0.0))
            }
            _ => {
                self.slide = None;
                (goal, 0.0)
            }
        };
        self.last = Some(Last {
            open,
            three,
            layout: target,
            drawn,
            sliding: self.slide.is_some(),
        });
        Shown {
            list: drawn.list,
            left: drawn.left,
            panel_dx,
        }
    }

    /// The list's width as last drawn.
    pub fn drawn_list(&self) -> Option<f32> {
        self.last.map(|last| last.drawn.list)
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
    use std::cell::Cell;
    use std::time::Duration;

    use super::*;

    const FRAME: f32 = 780.0;

    /// A reader like Fell's: the pane starts at the split (sliding left as
    /// reading mode comes in), 32 px insets, a frame up to 780 px centred
    /// in what is left.
    fn place(reading: &Cell<f32>) -> impl Fn(Layout) -> Panes + '_ {
        move |layout| {
            let pane = layout.split * (1.0 - reading.get());
            let room = layout.width - pane - 64.0;
            let width = room.min(FRAME);
            let left = pane + 32.0 + ((room - width) / 2.0).max(0.0);
            Panes {
                list: layout.list,
                left,
                right: left + width,
            }
        }
    }

    fn layout(width: f32, list: f32) -> Layout {
        Layout {
            width,
            split: list + 7.0,
            list,
        }
    }

    /// 1920 px with a saved 30 % split: the panel takes 567 px of the mail
    /// area but the list keeps 576 px.
    const SAVED_CLOSED: Layout = Layout {
        width: 1920.0,
        split: 583.0,
        list: 576.0,
    };
    const SAVED_OPEN: Layout = Layout {
        width: 1353.0,
        split: 583.0,
        list: 576.0,
    };

    /// Each frame, 10 ms apart, of a slide from `from` to `to`.
    fn slide(from: Layout, to: Layout, opening: bool) -> Vec<(Shown, Panes)> {
        let reading = Cell::new(0.0);
        let place = place(&reading);
        let motion = Motion::new(true);
        let start = Instant::now();
        let mut slide = PaneSlide::default();
        slide.frame((!opening, !opening), from, &place, &motion, start);
        (1..=20)
            .map(|frame| {
                let now = start + Duration::from_millis(frame * 10);
                let shown = slide.frame((opening, opening), to, &place, &motion, now);
                (shown, place(to))
            })
            .collect()
    }

    #[test]
    fn a_saved_split_glides_the_frame_when_the_panel_opens() {
        let reading = Cell::new(0.0);
        let closed = place(&reading)(SAVED_CLOSED);
        let open = place(&reading)(SAVED_OPEN);
        // The frame was centred well right of where it is going.
        assert!(closed.left > open.left + 200.0);
        let frames = slide(SAVED_CLOSED, SAVED_OPEN, true);
        // It starts where it was drawn, not at its new place.
        assert_eq!(frames[0].0.left, closed.left);
        let mut previous = closed.left;
        for (shown, goal) in &frames {
            assert_eq!(shown.list, 576.0);
            assert!(shown.left <= previous && shown.left >= goal.left);
            // The panel stays clear of the frame's right edge.
            let right = shown.left + (goal.right - goal.left);
            assert!(shown.panel_dx >= right - goal.right - 0.001);
            previous = shown.left;
        }
        assert_eq!(
            frames.last().unwrap().0,
            Shown {
                list: 576.0,
                left: open.left,
                panel_dx: 0.0
            }
        );
    }

    #[test]
    fn an_automatic_list_and_its_frame_move_together() {
        // The list narrows from 1075 to 508 px and the frame, with no
        // gutters, travels with the list's edge.
        let frames = slide(layout(1920.0, 1075.0), layout(1353.0, 508.0), true);
        for (shown, _) in frames {
            assert!((shown.left - shown.list - 39.0).abs() < 0.001);
            assert!(shown.list <= 1075.0 && shown.list >= 508.0);
        }
    }

    #[test]
    fn closing_keeps_the_leaving_panel_clear_of_the_frame() {
        let reading = Cell::new(0.0);
        let from = place(&reading)(SAVED_OPEN);
        // While the frame is still moving; then the panel has gone.
        let moving: Vec<_> = slide(SAVED_OPEN, SAVED_CLOSED, false)
            .into_iter()
            .filter(|(shown, goal)| shown.left < goal.left)
            .collect();
        assert!(moving.len() > 5);
        for (shown, goal) in moving {
            let right = shown.left + (goal.right - goal.left);
            assert!(shown.panel_dx >= right - from.right - 0.001);
        }
    }

    #[test]
    fn reading_mode_moves_both_ends_of_the_slide() {
        // The panel opens just as reading mode starts sliding the pane
        // left. Each frame stays between where the old and the new layout
        // put the frame at that moment's reading progress.
        let reading = Cell::new(0.0);
        let place = place(&reading);
        let motion = Motion::new(true);
        let start = Instant::now();
        let mut slide = PaneSlide::default();
        slide.frame((false, false), SAVED_CLOSED, &place, &motion, start);
        slide.frame((true, true), SAVED_OPEN, &place, &motion, start);
        for frame in 1..=15 {
            reading.set((frame as f32 / 10.0).min(1.0));
            let now = start + Duration::from_millis(frame * 10);
            let shown = slide.frame((true, true), SAVED_OPEN, &place, &motion, now);
            let (old, new) = (place(SAVED_CLOSED).left, place(SAVED_OPEN).left);
            assert!(
                shown.left <= old.max(new) + 0.001 && shown.left >= old.min(new) - 0.001,
                "frame {frame}: {} outside {new}..{old}",
                shown.left
            );
        }
    }

    #[test]
    fn resizes_and_reduced_motion_show_the_target_at_once() {
        let reading = Cell::new(0.0);
        let place = place(&reading);
        let motion = Motion::new(true);
        let now = Instant::now();
        let mut slide = PaneSlide::default();
        slide.frame((true, false), layout(1200.0, 340.0), &place, &motion, now);
        // Panel still open; the window grew into three panes.
        let to = layout(1600.0, 500.0);
        let shown = slide.frame((true, true), to, &place, &motion, now);
        assert_eq!(shown.left, place(to).left);
        assert!(!slide.running());

        // A resize mid-slide drops the slide too.
        let mut slide = PaneSlide::default();
        slide.frame((false, false), SAVED_CLOSED, &place, &motion, now);
        slide.frame((true, true), SAVED_OPEN, &place, &motion, now);
        assert!(slide.running());
        let narrow = layout(1100.0, 340.0);
        let later = now + Duration::from_millis(20);
        let shown = slide.frame((true, false), narrow, &place, &motion, later);
        assert_eq!(shown.left, place(narrow).left);
        assert!(!slide.running());

        let still = Motion::new(false);
        let mut slide = PaneSlide::default();
        slide.frame((false, false), SAVED_CLOSED, &place, &still, now);
        let shown = slide.frame((true, true), SAVED_OPEN, &place, &still, now);
        assert_eq!(shown.left, place(SAVED_OPEN).left);
    }

    #[test]
    fn a_resize_within_three_panes_mid_slide_shows_the_new_layout() {
        let reading = Cell::new(0.0);
        let place = place(&reading);
        let motion = Motion::new(true);
        let now = Instant::now();
        let mut slide = PaneSlide::default();
        slide.frame((false, false), SAVED_CLOSED, &place, &motion, now);
        slide.frame((true, true), SAVED_OPEN, &place, &motion, now);
        let later = now + Duration::from_millis(40);
        slide.frame((true, true), SAVED_OPEN, &place, &motion, later);
        assert!(slide.running());
        // The window grows by 200 px, still with three panes.
        let wider = Layout {
            width: SAVED_OPEN.width + 200.0,
            ..SAVED_OPEN
        };
        let resized = later + Duration::from_millis(10);
        let shown = slide.frame((true, true), wider, &place, &motion, resized);
        assert_eq!(shown.left, place(wider).left);
        assert_eq!(shown.panel_dx, 0.0);
        assert!(!slide.running());
    }

    #[test]
    fn a_reversal_starts_from_what_is_on_screen() {
        let reading = Cell::new(0.0);
        let place = place(&reading);
        let motion = Motion::new(true);
        let start = Instant::now();
        let mut slide = PaneSlide::default();
        slide.frame((false, false), SAVED_CLOSED, &place, &motion, start);
        slide.frame((true, true), SAVED_OPEN, &place, &motion, start);
        let mid = start + Duration::from_millis(40);
        let halfway = slide.frame((true, true), SAVED_OPEN, &place, &motion, mid);
        let (closed, open) = (place(SAVED_CLOSED).left, place(SAVED_OPEN).left);
        assert!(halfway.left < closed && halfway.left > open);
        let back = slide.frame((false, false), SAVED_CLOSED, &place, &motion, mid);
        assert!((back.left - halfway.left).abs() < 0.001);
    }
}
