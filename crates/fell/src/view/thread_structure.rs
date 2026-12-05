//! Animate changes to message rows while holding the reader's scroll anchor.

use std::time::Instant;

use gpui::{Pixels, ScrollHandle, px};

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
    slide: Option<Transition>,
    anchor: Option<ScrollAnchor>,
    starting_y: Pixels,
}

pub(super) struct FoldFrame {
    pub rows: Vec<Option<(MessageRow, f32)>>,
    pub anchor: Option<ScrollAnchor>,
    pub progress: f32,
}

impl FoldMotion {
    pub fn begin(
        &mut self,
        rows: &[MessageRow],
        (old_cursor, cursor): (usize, usize),
        scroll: &ScrollHandle,
        (start, painted_offset): (usize, Pixels),
        motion: Motion,
        now: Instant,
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

        let captured = ScrollAnchor::capture_message(scroll, old_cursor, start)
            .map(|anchor| (anchor, cursor))
            .or_else(|| {
                let anchor = ScrollAnchor::capture(scroll, start)?;
                (anchor.index < rows.len()).then_some((anchor, visible_slot(rows, anchor.index)))
            });
        let (anchor, starting_y) = match captured {
            Some((mut anchor, index)) => {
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
        self.change = Some(Change {
            rows: changed,
            slide: motion.start(motion::SLIDE, now),
            anchor,
            starting_y,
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
                anchor,
                progress,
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
