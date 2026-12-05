//! Animate changes to message rows while holding the reader's scroll anchor.

use std::{collections::HashMap, rc::Rc, time::Instant};

use gpui::{Pixels, ScrollHandle, px};

use super::web_mail;
use crate::model::thread_structure::{MessageRow, visible_slot};
use crate::motion::{self, Motion, Transition};
use crate::scroll_anchor::ScrollAnchor;

#[derive(Default)]
pub(super) struct FoldMotion {
    painted: Vec<MessageRow>,
    change: Option<Change>,
}

struct Change {
    rows: Vec<Option<(MessageRow, f32)>>,
    web: Rc<HashMap<String, web_mail::Frame>>,
    slide: Option<Transition>,
    anchor: Option<ScrollAnchor>,
    starting_y: Pixels,
    old_cursor: usize,
}

pub(super) struct FoldFrame {
    pub rows: Vec<Option<(MessageRow, f32)>>,
    pub web: Rc<HashMap<String, web_mail::Frame>>,
    pub anchor: Option<ScrollAnchor>,
    pub progress: f32,
    pub old_cursor: usize,
}

impl FoldMotion {
    pub fn begin(
        &mut self,
        rows: &[MessageRow],
        (old_cursor, cursor): (usize, usize),
        scroll: &ScrollHandle,
        (start, painted_offset): (usize, Pixels),
        (motion, now): (Motion, Instant),
        web: impl FnOnce() -> HashMap<String, web_mail::Frame>,
    ) {
        if rows.len() != self.painted.len() || rows == self.painted && self.change.is_none() {
            return;
        }
        let previous = self.change.take();
        let moving = |index| {
            previous
                .as_ref()
                .and_then(|change| change.rows.get(index))
                .is_some_and(Option::is_some)
        };
        let changed = rows
            .iter()
            .zip(&self.painted)
            .enumerate()
            .map(|(index, (new, &old))| {
                if *new == old && !moving(index) {
                    return None;
                }
                let height = scroll.bounds_for_item(start + index)?.size.height;
                Some((old, f32::from(height)))
            })
            .collect();

        let captured = ScrollAnchor::capture_message_at(scroll, old_cursor, start, painted_offset)
            .map(|anchor| (anchor, cursor))
            .or_else(|| {
                let anchor = ScrollAnchor::capture_at(scroll, start, painted_offset)?;
                (anchor.index < rows.len()).then_some((anchor, visible_slot(rows, anchor.index)))
            });
        let (anchor, starting_y) = match captured {
            Some((mut anchor, index)) => {
                // A replacement fold row can start well above the old
                // cursor. Start from its drawn position to avoid moving the
                // whole viewport before the rows begin to slide.
                let starting_y = scroll
                    .bounds_for_item(start + index)
                    .map_or(anchor.y, |bounds| {
                        bounds.top() + painted_offset - scroll.bounds().top()
                    });
                anchor.index = index;
                // If the selected body used to start above the viewport,
                // land on the collapsed header as the body shrinks.
                if rows.get(index) != Some(&MessageRow::Expanded) {
                    anchor.y = anchor.y.max(px(0.));
                }
                (Some(anchor), starting_y)
            }
            None => (None, px(0.)),
        };
        let slide = motion.start(motion::SLIDE, now);
        let mut held_web = previous.map_or_else(Rc::default, |change| change.web);
        if slide.is_some() {
            Rc::make_mut(&mut held_web)
                .extend(web().into_iter().map(|(id, frame)| (id, frame.retained())));
        }
        self.change = Some(Change {
            rows: changed,
            web: held_web,
            slide,
            anchor,
            starting_y,
            old_cursor,
        });
    }

    pub fn running(&self) -> bool {
        self.change.is_some()
    }

    pub fn release_anchor(&mut self) {
        if let Some(change) = &mut self.change {
            change.anchor = None;
        }
    }

    pub fn frame(
        &mut self,
        rows: &[MessageRow],
        motion: Motion,
        now: Instant,
    ) -> Option<FoldFrame> {
        let frame = self.change.as_ref().map(|change| {
            let progress = if motion.enabled() {
                motion::progress(change.slide.as_ref(), now)
            } else {
                1.
            };
            let anchor = change.anchor.map(|mut anchor| {
                anchor.y = px(motion::lerp(
                    change.starting_y.into(),
                    anchor.y.into(),
                    progress,
                ));
                anchor
            });
            FoldFrame {
                rows: if progress < 1. {
                    change.rows.clone()
                } else {
                    Vec::new()
                },
                web: change.web.clone(),
                anchor,
                progress,
                old_cursor: change.old_cursor,
            }
        });
        self.painted.clear();
        self.painted.extend_from_slice(rows);
        if let Some(frame) = &frame {
            if frame.progress < 0.5 {
                for (row, from) in self.painted.iter_mut().zip(&frame.rows) {
                    if let Some((old, _)) = from {
                        *row = *old;
                    }
                }
            }
            if frame.progress >= 1. {
                self.change = None;
            }
        }
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        InteractiveElement, ParentElement, Render, StatefulInteractiveElement, Styled, div, point,
    };

    #[test]
    fn an_interrupted_glide_holds_the_painted_cursor_position() {
        struct Cards(ScrollHandle);

        impl Render for Cards {
            fn render(
                &mut self,
                _: &mut gpui::Window,
                _: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                div()
                    .id("fold-scroll")
                    .h(px(120.))
                    .overflow_y_scroll()
                    .track_scroll(&self.0)
                    .children((0..10).map(|_| div().h(px(40.)).flex_none()))
            }
        }

        let mut app = gpui::TestAppContext::single();
        let scroll = ScrollHandle::new();
        let (_, cx) = app.add_window_view(|_, _| Cards(scroll.clone()));
        cx.run_until_parked();
        scroll.set_offset(point(px(0.), px(-180.)));

        let now = Instant::now();
        let motion = Motion::new(true);
        let mut folds = FoldMotion::default();
        folds.frame(&[MessageRow::Expanded; 10], motion, now);
        let mut rows = [MessageRow::Collapsed; 10];
        rows[1] = MessageRow::Earlier(7);
        rows[2..8].fill(MessageRow::Hidden);
        rows[9] = MessageRow::Expanded;
        folds.begin(
            &rows,
            (5, 1),
            &scroll,
            (0, px(-140.)),
            (motion, now),
            HashMap::new,
        );

        let first = folds.frame(&rows, motion, now).unwrap().anchor.unwrap();
        assert_eq!(first.y, px(-100.), "the fold row starts where it was drawn");
        let final_frame = folds.frame(&rows, motion, now + motion::SLIDE).unwrap();
        let final_anchor = final_frame.anchor.unwrap();
        assert_eq!(final_anchor.index, 1);
        assert_eq!(
            final_anchor.y,
            px(60.),
            "the old cursor was painted at Y=60"
        );
    }
}
