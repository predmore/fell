use std::{ops::Range, sync::Arc};

use gpui::{Bounds, Hitbox, HitboxBehavior, Pixels, Point, Window, point, px, size};
use smallvec::SmallVec;

use crate::render::webview::{SnapshotText, TextFragment};

use super::{Highlight, LineHit, Piece, strong_direction};

type RasterBand = ([f32; 4], f32);

struct CaretSlots<'a> {
    edges: &'a [usize],
    advances: Option<&'a [f32]>,
    rtl: bool,
}

impl CaretSlots<'_> {
    fn len(&self) -> usize {
        self.edges.len() - 1
    }

    fn advance(&self, index: usize) -> f32 {
        match &self.advances {
            Some(advances) if index > 0 => advances.get(index - 1).copied().unwrap_or(1.),
            _ => index as f32 / self.len() as f32,
        }
    }

    fn fraction(&self, x: f32, left: f32, width: f32) -> f32 {
        let fraction = ((x - left) / width).clamp(0., 1.);
        if self.rtl { 1. - fraction } else { fraction }
    }

    fn under(&self, fraction: f32) -> usize {
        match &self.advances {
            Some(advances) => advances.partition_point(|&advance| advance <= fraction),
            None => ((fraction * self.len() as f32) as usize).min(self.len() - 1),
        }
    }

    fn center(&self, index: usize) -> f32 {
        (self.advance(index) + self.advance(index + 1)) * 0.5
    }

    /// Offscreen graphemes cannot be endpoints, even when a run straddles the card.
    fn visible(&self, clip: &Range<f32>, left: f32, width: f32) -> Range<usize> {
        let a = self.fraction(clip.start, left, width);
        let b = self.fraction(clip.end, left, width);
        let edge = |fraction| {
            let index = self.under(fraction);
            let center = self.center(index);
            index + usize::from(center < fraction || (self.rtl && center == fraction))
        };
        edge(a.min(b))..edge(a.max(b))
    }
}

/// The snapshot may be moved by Wide view or scaled to fit the current card.
#[derive(Clone)]
pub(in crate::render::native) struct SnapshotLayout {
    pub map: Arc<SnapshotText>,
    pub bounds: Bounds<Pixels>,
    scale: f32,
    horizontal_clip: Range<f32>,
}

impl SnapshotLayout {
    pub(in crate::render::native) fn new(
        map: Arc<SnapshotText>,
        bounds: Bounds<Pixels>,
        scale: f32,
        window: &Window,
    ) -> Self {
        let mask = window.content_mask().bounds;
        let raster_x = |x| f32::from(x - bounds.left()) / scale;
        let left = raster_x(mask.left().max(bounds.left()));
        let right = raster_x(mask.right().min(bounds.right()));
        Self {
            map,
            bounds,
            scale,
            horizontal_clip: left..right,
        }
    }

    fn raster_point(&self, pointer: Point<Pixels>) -> (f32, f32) {
        let offset = pointer - self.bounds.origin;
        (
            f32::from(offset.x) / self.scale,
            f32::from(offset.y) / self.scale,
        )
    }

    fn slots<'a>(&'a self, part: &'a TextFragment) -> CaretSlots<'a> {
        let edges = self.map.grapheme_edges(&part.range);
        if let Some(carets) = &part.carets
            && carets.advances.len() + 2 == edges.len()
            && edges[0] == part.range.start
            && edges[edges.len() - 1] == part.range.end
        {
            return CaretSlots {
                edges,
                advances: Some(&carets.advances),
                rtl: carets.rtl,
            };
        }
        let rtl = self.map.text[part.range.clone()]
            .chars()
            .find_map(strong_direction)
            .unwrap_or(part.rtl);
        CaretSlots {
            edges,
            advances: None,
            rtl,
        }
    }

    pub(super) fn hit(&self, pointer: Point<Pixels>, on_text: bool) -> Option<LineHit> {
        let (x, y) = self.raster_point(pointer);
        let visible = &self.horizontal_clip;
        if visible.is_empty() {
            return None;
        }
        let x = x.clamp(visible.start, visible.end);
        let height = f32::from(self.bounds.size.height) / self.scale;
        let above = y < 0.;
        let below = y >= height;
        if !on_text
            && (above || below)
            && visible.start <= 0.
            && visible.end >= f32::from(self.bounds.size.width) / self.scale
        {
            let at = if above { 0 } else { self.map.text.len() };
            return Some(LineHit {
                caret: at,
                under: at,
            });
        }
        let distance = |value: f32, start: f32, length: f32| {
            (start - value).max(value - start - length).max(0.)
        };
        let mut radius = 0.;
        let y = y.clamp(0., height);
        loop {
            let nearest = self
                .map
                .between(y - radius, y + radius)
                .iter()
                .filter_map(|part| {
                    let [left, top, width, height] = part.rect;
                    if left >= visible.end || left + width <= visible.start {
                        return None;
                    }
                    let dx = distance(x, left, width);
                    let dy = distance(y, top, height);
                    if dy > radius || (on_text && dx != 0.) {
                        return None;
                    }
                    let clipped = if left < visible.start || left + width > visible.end {
                        let slots = self.slots(part);
                        let active = slots.visible(visible, left, width);
                        if active.is_empty() {
                            return None;
                        }
                        Some((slots, active))
                    } else {
                        None
                    };
                    Some((part, dx, dy, clipped))
                })
                .min_by(|(_, ax, ay, _), (_, bx, by, _)| ay.total_cmp(by).then(ax.total_cmp(bx)));
            if let Some((part, _, _, clipped)) = nearest {
                let [left, _, width, _] = part.rect;
                let (slots, active) = clipped.unwrap_or_else(|| {
                    let slots = self.slots(part);
                    let active = 0..slots.len();
                    (slots, active)
                });
                let fraction = slots.fraction(x, left, width);
                let under = slots.under(fraction);
                let caret = under + usize::from(fraction >= slots.center(under));
                return Some(LineHit {
                    caret: slots.edges[caret.clamp(active.start, active.end)],
                    under: slots.edges[under.clamp(active.start, active.end - 1)],
                });
            }
            if on_text || radius >= height {
                return None;
            }
            radius = (2. * radius).max(16.);
        }
    }

    pub(super) fn paragraph_at(&self, offset: usize) -> Range<usize> {
        let index = self
            .map
            .blocks
            .partition_point(|block| block.range.end < offset);
        let block = &self.map.blocks[index.min(self.map.blocks.len() - 1)].range;
        let range = super::paragraph_at(
            &self.map.text[block.clone()],
            offset.saturating_sub(block.start),
        );
        block.start + range.start..block.start + range.end
    }

    pub(super) fn pieces(&self, range: Range<usize>) -> impl Iterator<Item = Piece<'_>> {
        let first = self
            .map
            .blocks
            .partition_point(|block| block.range.end <= range.start);
        self.map.blocks[first..]
            .iter()
            .take_while(move |block| block.range.start < range.end)
            .map(move |block| Piece {
                text: &self.map.text[block.range.clone()],
                range: range.start.saturating_sub(block.range.start)
                    ..range.end.min(block.range.end) - block.range.start,
                ctx: block.ctx,
                skip: &[],
            })
    }

    pub(in crate::render::native) fn paint(
        &self,
        highlight: &Highlight,
        accent: u32,
        window: &mut Window,
    ) {
        // The raster carries both foreground and background. A translucent
        // tint preserves the authored ink, with enough accent to show on
        // paper near the theme's selection colour.
        let ink = gpui::Hsla::from(gpui::rgb(crate::motion::mix(highlight.color, accent, 0.55)));
        let ranges: Vec<_> = highlight
            .ranges_on(0..usize::MAX)
            .map(|(range, alpha)| (range.clone(), alpha))
            .collect();
        let ranges = disjoint_ranges(&ranges);
        self.for_visible_bands(
            window.content_mask().bounds,
            Some(&ranges),
            |bounds, alpha| {
                window.paint_quad(gpui::fill(bounds, ink.opacity(0.32 * alpha)));
            },
        );
    }

    pub(in crate::render::native) fn cursor_hitboxes(&self, window: &mut Window) -> Vec<Hitbox> {
        let mut hitboxes = Vec::new();
        self.for_visible_bands(window.content_mask().bounds, None, |bounds, _| {
            hitboxes.push(window.insert_hitbox(bounds, HitboxBehavior::Normal));
        });
        hitboxes
    }

    /// Clip the tint to the same grapheme slots used for caret placement.
    pub(super) fn selection_rects(
        &self,
        part: &TextFragment,
        ranges: &[(Range<usize>, f32)],
    ) -> SmallVec<[RasterBand; 3]> {
        let mut rects = SmallVec::<[RasterBand; 3]>::new();
        let mut slots = None;
        let [x, y, w, h] = part.rect;
        for (range, alpha) in ranges {
            let start = range.start.max(part.range.start);
            let end = range.end.min(part.range.end);
            if start >= end {
                continue;
            }
            if start == part.range.start && end == part.range.end {
                rects.push((part.rect, *alpha));
                continue;
            }
            let slots = slots.get_or_insert_with(|| self.slots(part));
            let offset = |byte| {
                let step = slots.edges.partition_point(|&edge| edge <= byte) - 1;
                w * slots.advance(step)
            };
            let (from, to) = (offset(start), offset(end));
            if to > from {
                let left = if slots.rtl { x + w - to } else { x + from };
                rects.push(([left, y, to - from, h], *alpha));
            }
        }
        rects.sort_unstable_by(|(a, _), (b, _)| a[0].total_cmp(&b[0]));
        rects
    }

    fn for_visible_bands(
        &self,
        mask: Bounds<Pixels>,
        selection: Option<&[(Range<usize>, f32)]>,
        mut draw: impl FnMut(Bounds<Pixels>, f32),
    ) {
        let visible = self.bounds.intersect(&mask);
        if visible.is_empty() {
            return;
        }
        let (left, top) = self.raster_point(visible.origin);
        let (right, bottom) = self.raster_point(point(visible.right(), visible.bottom()));
        let mut previous: Option<RasterBand> = None;
        let mut draw_band = |([x, y, w, h], alpha): RasterBand| {
            let bounds = Bounds {
                origin: self.bounds.origin + point(px(x * self.scale), px(y * self.scale)),
                size: size(px(w * self.scale), px(h * self.scale)),
            };
            draw(bounds.intersect(&visible), alpha);
        };
        let max_gap = if selection.is_some() { 0.01 } else { 1. };
        let mut append_band = |(rect @ [x, y, w, h], alpha): RasterBand| {
            if let Some(([start, row, width, height], shown)) = &mut previous
                && *shown == alpha
                && *row == y
                && *height == h
                && x <= *start + *width + max_gap
                && x >= *start
            {
                *width = width.max(x + w - *start);
            } else if let Some(band) = previous.replace((rect, alpha)) {
                draw_band(band);
            }
        };
        for part in self.map.between(top, bottom) {
            let [x, y, w, h] = part.rect;
            if x + w <= left || x >= right || y + h <= top {
                continue;
            }
            if let Some(ranges) = selection {
                self.selection_rects(part, ranges)
                    .into_iter()
                    .for_each(&mut append_band);
            } else {
                append_band((part.rect, 1.));
            }
        }
        if let Some(rect) = previous {
            draw_band(rect);
        }
    }
}

/// Use the stronger tint where the current and fading selections overlap.
fn disjoint_ranges(ranges: &[(Range<usize>, f32)]) -> SmallVec<[(Range<usize>, f32); 3]> {
    let mut cuts: SmallVec<[usize; 4]> = ranges
        .iter()
        .flat_map(|(range, _)| [range.start, range.end])
        .collect();
    cuts.sort_unstable();
    cuts.dedup();
    cuts.windows(2)
        .filter_map(|cut| {
            let range = cut[0]..cut[1];
            let alpha = ranges
                .iter()
                .filter(|(selected, _)| selected.contains(&range.start))
                .map(|(_, alpha)| *alpha)
                .fold(0., f32::max);
            (alpha > 0.).then_some((range, alpha))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(json: &str, clip: Range<f32>) -> SnapshotLayout {
        SnapshotLayout {
            map: Arc::new(SnapshotText::fixture(json)),
            bounds: Bounds::new(point(px(0.), px(0.)), size(px(800.), px(220.))),
            scale: 1.,
            horizontal_clip: clip,
        }
    }

    #[test]
    fn panned_side_exits_exclude_hidden_graphemes_in_both_directions() {
        let layout = layout(
            r#"[{"quote":0,"list":0,"line":false,"runs":[
                {"before":"","text":"ABCDE","rects":[[285,20,50,24]],"rtl":false},
                {"before":" ","text":"אבגדה","rects":[[445,20,50,24]],"rtl":true}
            ]}]"#,
            302. ..478.,
        );
        for (inside, outside, expected) in [(334., 280., "CDE"), (446., 510., "גדה")] {
            let at = |x| point(px(x), px(32.));
            let a = layout.hit(at(inside), true).unwrap().caret;
            let b = layout.hit(at(outside), false).unwrap().caret;
            for (anchor, head) in [(a, b), (b, a)] {
                let pieces: Vec<_> = layout.pieces(anchor.min(head)..anchor.max(head)).collect();
                assert_eq!(super::super::plain_text(&pieces), expected);
            }
        }
    }

    #[test]
    fn measured_carets_and_tint_follow_combining_and_rtl_graphemes() {
        let layout = layout(
            r#"[{"quote":0,"list":0,"line":false,"runs":[
                {"before":"","text":"íllWW","rects":[[0,20,100,24]],"rtl":false,
                    "carets":{"rtl":false,"advances":[0.1,0.2,0.3,0.65]}},
                {"before":" ","text":"ולש","rects":[[100,20,100,24]],"rtl":true,
                    "carets":{"rtl":true,"advances":[0.1,0.4]}}
            ]}]"#,
            0. ..800.,
        );
        for (part, x, bytes, tint) in [
            (&layout.map.between(20., 44.)[0], 8., 3, 0.),
            (&layout.map.between(20., 44.)[1], 192., 2, 190.),
        ] {
            let start = part.range.start;
            let end = start + bytes;
            let hit = layout.hit(point(px(x), px(32.)), true).unwrap();
            assert_eq!(
                hit,
                LineHit {
                    caret: end,
                    under: start
                }
            );
            assert_eq!(
                layout.selection_rects(part, &[(start..end, 1.)]).as_slice(),
                &[([tint, 20., 10., 24.], 1.)],
            );
        }
    }
}
