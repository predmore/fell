use std::{ops::Range, sync::Arc};

use gpui::{Bounds, Hitbox, HitboxBehavior, Pixels, Point, Window, point, px, size};
use smallvec::SmallVec;

use crate::render::webview::{SnapshotText, TextFragment};

use super::{Highlight, LineHit, Piece, strong_direction};

type RasterBand = ([f32; 4], f32);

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

    fn is_rtl(&self, part: &TextFragment) -> bool {
        self.map.text[part.range.clone()]
            .chars()
            .find_map(strong_direction)
            .unwrap_or(part.rtl)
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
                    (dy <= radius && (!on_text || dx == 0.)).then_some((part, dx, dy))
                })
                .min_by(|(_, ax, ay), (_, bx, by)| ay.total_cmp(by).then(ax.total_cmp(bx)));
            if let Some((part, _, _)) = nearest {
                let [left, _, width, _] = part.rect;
                let edges = self.map.grapheme_edges(&part.range);
                let graphemes = edges.len() - 1;
                let fraction = ((x - left) / width).clamp(0., 1.);
                let fraction = if above {
                    0.
                } else if below {
                    1.
                } else if self.is_rtl(part) {
                    1. - fraction
                } else {
                    fraction
                };
                let advance = fraction * graphemes as f32;
                return Some(LineHit {
                    caret: edges[advance.round() as usize],
                    under: edges[(advance.floor() as usize).min(graphemes - 1)],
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
        let ranges = disjoint_ranges(&highlight.ranges);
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
            let (edges, rtl) = *slots
                .get_or_insert_with(|| (self.map.grapheme_edges(&part.range), self.is_rtl(part)));
            let offset = |byte| {
                let step = edges.partition_point(|&edge| edge <= byte) - 1;
                w * step as f32 / (edges.len() - 1) as f32
            };
            let (from, to) = (offset(start), offset(end));
            if to > from {
                let left = if rtl { x + w - to } else { x + from };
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
