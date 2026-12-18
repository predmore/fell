//! Shared paint for layers over the inbox and composer.

use gpui::{BoxShadow, Div, Hsla, Styled, div, hsla, point, px, rgb};

use crate::theme::Theme;

pub(crate) fn panel<E: Styled>(panel: E, theme: &Theme) -> E {
    panel.rounded_md().shadow(vec![shadow(theme, 1.)])
}

pub(crate) fn shadow(theme: &Theme, opacity: f32) -> BoxShadow {
    let alpha = if theme.is_light() { 0.14 } else { 0.45 };
    BoxShadow {
        color: hsla(0., 0., 0., alpha).opacity(opacity),
        offset: point(px(0.), px(8.)),
        blur_radius: px(24.),
        spread_radius: px(-4.),
        inset: false,
    }
}

/// Paint only. The owner keeps its existing pointer handling.
pub(crate) fn backdrop(theme: &Theme, opacity: f32) -> Div {
    div()
        .absolute()
        .inset_0()
        .bg(backdrop_color(theme, opacity))
}

fn backdrop_color(theme: &Theme, opacity: f32) -> Hsla {
    let alpha = if theme.is_light() { 0.30 } else { 0.40 };
    Hsla::from(rgb(theme.background)).opacity(alpha * opacity.clamp(0., 1.))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_overlay_colors_follow_the_theme_and_fade() {
        for theme in crate::theme::every_test_theme() {
            let (shadow_alpha, backdrop_alpha) = if theme.is_light() {
                (0.14, 0.30)
            } else {
                (0.45, 0.40)
            };
            let background = Hsla::from(rgb(theme.background));
            for opacity in [0., 0.5, 1.] {
                assert_eq!(
                    shadow(&theme, opacity).color,
                    hsla(0., 0., 0., shadow_alpha * opacity),
                    "{}",
                    theme.name,
                );
                assert_eq!(
                    backdrop_color(&theme, opacity),
                    background.opacity(backdrop_alpha * opacity),
                    "{}",
                    theme.name,
                );
            }
            // The backdrop sits below the panel, leaving its text and
            // marks on their original AA-checked theme surfaces.
            assert!(crate::theme::contrast_ok(&theme), "{}", theme.name);
        }
    }
}
