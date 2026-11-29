use crate::motion::{self, Glide, Motion};
use crate::render::webview::wide_display_scale;
use std::time::Instant;

/// The viewport's left edge in document CSS pixels, independent of raster density.
#[derive(Default)]
pub(super) struct Pan {
    left: f32,
    layout: Option<Layout>,
    glide: Option<Glide>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    card: f32,
    document: f32,
}

impl Layout {
    fn scale(self) -> f32 {
        wide_display_scale(self.card, self.document)
    }

    fn visible(self) -> f32 {
        (self.card / self.scale()).min(self.document)
    }

    fn clamp(self, left: f32) -> f32 {
        left.clamp(0., self.document - self.visible())
    }
}

impl Pan {
    pub(super) fn layout(&mut self, card: f32, document: f32, now: Instant) {
        let layout = Layout { card, document };
        if self.layout != Some(layout) {
            let (left, _) = self.drawn(now);
            self.left = layout.clamp(left);
            self.layout = Some(layout);
            self.settle();
        }
    }

    pub(super) fn can_pan(&self) -> bool {
        self.layout
            .is_some_and(|layout| layout.clamp(f32::MAX) * layout.scale() > 0.5)
    }

    pub(super) fn settle(&mut self) {
        self.glide = None;
    }

    pub(super) fn drawn(&mut self, now: Instant) -> (f32, bool) {
        if let Some(glide) = self.glide {
            if glide.running(now) {
                return (glide.value(now), true);
            }
            self.glide = None;
        }
        (self.left, false)
    }

    pub(super) fn step(&mut self, direction: f32, motion: Motion, now: Instant) -> bool {
        let Some(layout) = self.layout else {
            return false;
        };
        let target = self.left + direction * layout.visible() * 0.5;
        // The next key acts from the last key's destination.
        self.move_to(target, self.left, motion, now)
    }

    pub(super) fn scroll(&mut self, pixels: f32, now: Instant) -> bool {
        let Some(layout) = self.layout else {
            return false;
        };
        let (left, _) = self.drawn(now);
        self.move_to(
            left + pixels / layout.scale(),
            left,
            Motion::new(false),
            now,
        )
    }

    pub(super) fn reveal(
        &mut self,
        (start, end): (f32, f32),
        motion: Motion,
        now: Instant,
    ) -> bool {
        let Some(layout) = self.layout else {
            return false;
        };
        let (left, _) = self.drawn(now);
        let visible = layout.visible();
        let margin = (24. / layout.scale()).min((visible - (end - start)).max(0.) / 2.);
        let target = if start < left + margin || end - start > visible {
            start - margin
        } else if end > left + visible - margin {
            end - visible + margin
        } else {
            left
        };
        self.move_to(target, left, motion, now)
    }

    fn move_to(&mut self, target: f32, from: f32, motion: Motion, now: Instant) -> bool {
        let Some(layout) = self.layout else {
            return false;
        };
        let target = layout.clamp(target);
        self.left = target;
        self.glide = Glide::start(&motion, from, target, 0., motion::SLIDE, now);
        (target - from).abs() > 0.01
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pan_keeps_document_position_on_resize_and_clamps_at_the_edge() {
        let now = Instant::now();
        let mut pan = Pan::default();
        pan.layout(530., 2400., now);
        assert!(pan.can_pan());
        assert!(pan.step(1., Motion::new(false), now));
        assert_eq!(pan.drawn(now), (530., false));
        pan.layout(430., 2400., now);
        assert_eq!(pan.drawn(now), (530., false));
        assert!(pan.scroll(9000., now));
        assert_eq!(pan.drawn(now), (1540., false));
        assert!(!pan.scroll(1., now));
        pan.layout(900., 2400., now);
        assert_eq!(pan.drawn(now), (600., false));
        pan.layout(1200., 2400., now);
        assert!(!pan.can_pan());
        assert_eq!(pan.drawn(now), (0., false));
    }

    #[test]
    fn a_resize_during_a_pan_preserves_the_painted_position() {
        let now = Instant::now();
        let mut pan = Pan::default();
        pan.layout(530., 2400., now);
        pan.step(1., Motion::new(true), now);
        let mid = now + std::time::Duration::from_millis(30);
        let (left, running) = pan.drawn(mid);
        assert!(running && (0. ..530.).contains(&left));
        pan.layout(430., 2400., mid);
        assert_eq!(pan.drawn(mid), (left, false));
    }

    #[test]
    fn a_link_in_the_third_column_is_revealed_and_the_next_key_uses_the_target() {
        let now = Instant::now();
        let mut pan = Pan::default();
        pan.layout(530., 2400., now);
        assert!(pan.reveal((1880., 1930.), Motion::new(false), now));
        assert_eq!(pan.drawn(now), (918., false));
        pan.step(-1., Motion::new(true), now);
        assert_eq!(pan.drawn(now), (918., true));
        pan.step(-1., Motion::new(true), now);
        assert_eq!(pan.drawn(now), (388., true));
        pan.settle();
        assert_eq!(pan.drawn(now), (0., false));
    }
}
