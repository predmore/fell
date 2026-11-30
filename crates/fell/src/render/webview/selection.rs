//! Text and geometry measured in WebKit, in the order the message copies.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
};

use fell_render::ListLabelStyle;
use gpui::SharedString;
use serde::Deserialize;
use unicode_segmentation::UnicodeSegmentation;

use crate::render::native::{Lead, Marker, TextCtx};

pub(super) const PROBE: &str = include_str!("selection.js");

#[derive(Deserialize)]
pub(super) struct Block {
    quote: u8,
    list: u8,
    line: bool,
    cell: Option<(u32, u32, u32)>,
    marker: Option<ListMarker>,
    runs: Vec<Run>,
}

#[derive(Deserialize)]
struct ListMarker {
    style: String,
    // The probe counts beyond the HTML start/value attribute's i32 range.
    ordinal: Option<i64>,
}

impl ListMarker {
    fn resolve(self, depth: u8) -> Marker {
        let style = match self.style.as_str() {
            "disc" => return Marker::Bullet(0),
            "circle" => return Marker::Bullet(1),
            "square" => return Marker::Bullet(2),
            "lower-alpha" | "lower-latin" => ListLabelStyle::LowerAlpha,
            "upper-alpha" | "upper-latin" => ListLabelStyle::UpperAlpha,
            "lower-roman" => ListLabelStyle::LowerRoman,
            "upper-roman" => ListLabelStyle::UpperRoman,
            _ => ListLabelStyle::Decimal,
        };
        match self.ordinal {
            Some(value) if value >= 0 => Marker::Ordinal(style, value as u64),
            Some(value) => Marker::SignedDecimal(value),
            None => Marker::Bullet(usize::from(depth.saturating_sub(1))),
        }
    }
}

#[derive(Deserialize)]
struct Run {
    before: String,
    text: String,
    rects: Vec<[f32; 4]>,
    rtl: bool,
    carets: Option<Carets>,
}

#[derive(Deserialize)]
pub(crate) struct Carets {
    pub rtl: bool,
    /// Interior grapheme boundaries, as fractions of the run in reading order.
    pub advances: Vec<f32>,
}

pub(crate) struct TextBlock {
    pub range: Range<usize>,
    pub ctx: TextCtx,
    pub vertical: [f32; 2],
    pub first_line_height: f32,
}

pub(crate) struct Fragment {
    pub range: Range<usize>,
    pub rect: [f32; 4],
    pub rtl: bool,
    pub carets: Option<Carets>,
}

/// The bitmap's text has UTF-8 offsets and raster-pixel rectangles. Drawing
/// it at a new size or panning it never changes those offsets.
pub(crate) struct SnapshotText {
    pub text: SharedString,
    pub fingerprint: u64,
    pub blocks: Vec<TextBlock>,
    word_edges: Vec<usize>,
    grapheme_edges: Vec<usize>,
    fragments: Vec<Fragment>,
    /// Prefix maximum of the bottom edge. Together with the sorted tops,
    /// this finds visible text without walking the entire message per frame.
    bottoms: Vec<f32>,
}

impl SnapshotText {
    #[cfg(test)]
    pub(crate) fn fixture(json: &str) -> Self {
        Self::new(serde_json::from_str(json).unwrap(), Some).unwrap()
    }

    pub(super) fn new(
        blocks: Vec<Block>,
        rect: impl Fn([f32; 4]) -> Option<[f32; 4]>,
    ) -> Option<Self> {
        let mut text = String::new();
        let mut paragraphs = Vec::new();
        let mut fragments = Vec::new();
        let mut hash = DefaultHasher::new();
        for block in blocks {
            let mut start = text.len();
            let mut vertical = [f32::INFINITY, f32::NEG_INFINITY];
            let mut first_line_height = 0.;
            for run in block.runs {
                if run.text.is_empty() {
                    continue;
                }
                let rects: Vec<_> = run.rects.into_iter().filter_map(&rect).collect();
                if rects.is_empty() {
                    continue;
                }
                if start == text.len() {
                    if start > 0 {
                        text.push_str("\n\n");
                        start = text.len();
                    }
                } else {
                    text.push_str(&run.before);
                }
                for rect in &rects {
                    if rect[1] < vertical[0] {
                        vertical[0] = rect[1];
                        first_line_height = rect[3];
                    }
                    vertical[1] = vertical[1].max(rect[1] + rect[3]);
                }
                let from = text.len();
                text.push_str(&run.text);
                let range = from..text.len();
                let mut carets = run.carets.filter(|carets| {
                    rects.len() == 1
                        && carets.advances.first().is_some_and(|first| *first > 0.)
                        && carets.advances.last().is_some_and(|last| *last < 1.)
                        && carets.advances.windows(2).all(|pair| pair[0] < pair[1])
                });
                fragments.extend(rects.into_iter().map(|rect| Fragment {
                    rect,
                    range: range.clone(),
                    rtl: run.rtl,
                    carets: carets.take(),
                }));
            }
            if start < text.len() {
                let range = start..text.len();
                range.hash(&mut hash);
                paragraphs.push(TextBlock {
                    range,
                    vertical,
                    first_line_height,
                    ctx: TextCtx {
                        quote: block.quote,
                        list: block.list,
                        lead: if block.line { Lead::Line } else { Lead::Block },
                        marker: block.marker.map(|marker| marker.resolve(block.list)),
                        cell: block.cell,
                        ..TextCtx::default()
                    },
                });
            }
        }
        if fragments.is_empty() {
            return None;
        }
        text.hash(&mut hash);
        let word_edges = text
            .split_word_bound_indices()
            .map(|(start, _)| start)
            .chain([text.len()])
            .collect();
        let grapheme_edges = text
            .grapheme_indices(true)
            .map(|(start, _)| start)
            .chain([text.len()])
            .collect();
        fragments.sort_by(|a, b| {
            a.rect[1]
                .total_cmp(&b.rect[1])
                .then(a.rect[0].total_cmp(&b.rect[0]))
        });
        let mut bottom = 0_f32;
        let bottoms = fragments
            .iter()
            .map(|fragment| {
                bottom = bottom.max(fragment.rect[1] + fragment.rect[3]);
                bottom
            })
            .collect();
        Some(Self {
            text: text.into(),
            fingerprint: hash.finish(),
            blocks: paragraphs,
            word_edges,
            grapheme_edges,
            fragments,
            bottoms,
        })
    }

    pub(crate) fn between(&self, top: f32, bottom: f32) -> &[Fragment] {
        let start = self.bottoms.partition_point(|&edge| edge < top);
        let end = self
            .fragments
            .partition_point(|fragment| fragment.rect[1] <= bottom);
        &self.fragments[start.min(end)..end]
    }

    pub(crate) fn word_at(&self, offset: usize) -> Range<usize> {
        let at = self
            .word_edges
            .partition_point(|&edge| edge <= offset)
            .saturating_sub(1)
            .min(self.word_edges.len() - 2);
        self.word_edges[at]..self.word_edges[at + 1]
    }

    /// Include the enclosing boundaries if an inline element splits a grapheme.
    pub(crate) fn grapheme_edges(&self, range: &Range<usize>) -> &[usize] {
        let start = self
            .grapheme_edges
            .partition_point(|&edge| edge <= range.start)
            - 1;
        let end = self
            .grapheme_edges
            .partition_point(|&edge| edge < range.end);
        &self.grapheme_edges[start..=end]
    }
}
