//! List density: how tall the thread rows are and how their two lines sit.
//!
//! Every density keeps the two lines docs/ux.md asks for, at the same text
//! size and width, so switching never reshapes a row's text: only row
//! heights, the unread bar and the gap between the lines change. A change
//! interpolates [`Rows`] frame by frame while the list keeps the selected
//! row where it was drawn.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Density {
    Compact,
    #[default]
    Comfortable,
    Spacious,
}

impl Density {
    pub const ALL: [Self; 3] = [Self::Compact, Self::Comfortable, Self::Spacious];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Comfortable => "comfortable",
            Self::Spacious => "spacious",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|density| density.as_str() == text)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Compact => "Compact",
            Self::Comfortable => "Comfortable",
            Self::Spacious => "Spacious",
        }
    }

    /// The next density, wrapping, or the previous one when `backwards`.
    pub fn cycle(self, backwards: bool) -> Self {
        let index = Self::ALL.iter().position(|item| *item == self).unwrap_or(1);
        let step = if backwards { Self::ALL.len() - 1 } else { 1 };
        Self::ALL[(index + step) % Self::ALL.len()]
    }

    /// Each line of a row is a 22 px box. Compact trims the
    /// padding to a little over a line's leading; Spacious adds about as
    /// much again as Comfortable has.
    pub const fn rows(self) -> Rows {
        match self {
            Self::Compact => Rows {
                height: 56.0,
                ink: 40.0,
                gap: 1.0,
            },
            Self::Comfortable => Rows {
                height: 68.0,
                ink: 44.0,
                gap: 3.0,
            },
            Self::Spacious => Rows {
                height: 80.0,
                ink: 48.0,
                gap: 5.0,
            },
        }
    }
}

/// The height of each of a row's two lines.
#[cfg(test)]
const LINE_PX: f32 = 22.0;

/// One thread row's vertical metrics. Rows in a list all share them, so the
/// list can place, scroll to and animate any row from its index.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rows {
    /// The row's height.
    pub height: f32,
    /// The unread bar's height: the part of the row that holds ink.
    pub ink: f32,
    /// The space between the two lines.
    pub gap: f32,
}

impl Default for Rows {
    fn default() -> Self {
        Density::default().rows()
    }
}

impl Rows {
    /// Where ink starts below the row's top.
    pub fn ink_inset(self) -> f32 {
        (self.height - self.ink) / 2.0
    }

    /// The metrics `t` of the way from `self` to `to`, in whole device
    /// pixels at `scale`, so row edges and text stay on the pixel grid.
    pub fn lerp(self, to: Rows, t: f32, scale: f32) -> Rows {
        let at = |from: f32, to: f32| crate::motion::snap(crate::motion::lerp(from, to, t), scale);
        Rows {
            height: at(self.height, to.height),
            ink: at(self.ink, to.ink),
            gap: at(self.gap, to.gap),
        }
    }
}

/// The list offset that keeps the point `anchor` pixels into the viewport
/// over the same place in the list when rows go from `from` to `to` pixels
/// tall, in a list of `count` rows and a `viewport` that tall. GPUI offsets
/// are 0 at the top and negative below.
pub fn anchored_offset(
    anchor: f32,
    offset: f32,
    (from, to): (f32, f32),
    count: usize,
    viewport: f32,
) -> f32 {
    let place = (anchor - offset) / from;
    let max = (count as f32 * to - viewport).max(0.0);
    (anchor - place * to).clamp(-max, 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn densities_round_trip_and_cycle_both_ways() {
        for density in Density::ALL {
            assert_eq!(Density::parse(density.as_str()), Some(density));
            assert_eq!(density.cycle(false).cycle(true), density);
        }
        assert_eq!(Density::Spacious.cycle(false), Density::Compact);
        assert_eq!(Density::Compact.cycle(true), Density::Spacious);
        assert_eq!(Density::parse("dense"), None);
    }

    #[test]
    fn every_density_fits_two_lines_and_keeps_ink_inside_the_row() {
        for density in Density::ALL {
            let rows = density.rows();
            assert!(2.0 * LINE_PX + rows.gap < rows.ink + 6.0);
            assert!(rows.ink < rows.height);
            assert!(rows.ink_inset() > 4.0);
        }
        assert_eq!(Rows::default(), Density::Comfortable.rows());
    }

    #[test]
    fn interpolated_rows_stay_on_the_pixel_grid() {
        let from = Density::Comfortable.rows();
        let to = Density::Compact.rows();
        assert_eq!(from.lerp(to, 0.0, 1.0), from);
        assert_eq!(from.lerp(to, 1.0, 1.0), to);
        let half = from.lerp(to, 0.5, 2.0);
        assert_eq!(half.height, 62.0);
        assert_eq!((half.height * 2.0).fract(), 0.0);
        let third = from.lerp(to, 0.33, 2.0);
        assert_eq!((third.height * 2.0).fract(), 0.0);
    }

    #[test]
    fn anchored_offset_keeps_the_anchor_still_until_an_edge() {
        // Row 10's centre at 300 px in a 600 px viewport, rows 68 -> 56.
        let offset = 300.0 - 10.5 * 68.0;
        let next = anchored_offset(300.0, offset, (68.0, 56.0), 100, 600.0);
        assert_eq!(10.5 * 56.0 + next, 300.0);
        // Near the top, rows above cannot fill the space: the list stays at 0.
        assert_eq!(anchored_offset(100.0, 0.0, (68.0, 56.0), 100, 600.0), 0.0);
        // Near the end, the list cannot scroll past its last row.
        let end = -(100.0 * 68.0 - 600.0);
        assert_eq!(
            anchored_offset(550.0, end, (68.0, 56.0), 100, 600.0),
            -(100.0 * 56.0 - 600.0)
        );
        // A short list never scrolls.
        assert_eq!(anchored_offset(0.0, 0.0, (56.0, 80.0), 5, 600.0), 0.0);
    }
}
