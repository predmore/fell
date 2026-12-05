//! Named spacing for padding, gaps and margins between UI elements.
//!
//! These steps are not for text metrics, row heights or hit-test geometry.

/// Padding, gaps and margins between UI elements.
///
/// Use these when the space is already one of 4, 8, 12, 16, 24 or 32 px.
/// Do not use them for text metrics, row heights or hit-test geometry.
pub(crate) mod space {
    /// 4 px.
    pub const XS: f32 = 4.;
    /// 8 px.
    pub const SM: f32 = 8.;
    /// 12 px.
    pub const MD: f32 = 12.;
    /// 16 px.
    pub const LG: f32 = 16.;
    /// 24 px.
    pub const XL: f32 = 24.;
    /// 32 px. Part of the scale; no surface in this pass uses it yet.
    #[allow(dead_code)]
    pub const XXL: f32 = 32.;
}

#[cfg(test)]
mod tests {
    use super::space;

    #[test]
    fn steps_stay_on_the_four_pixel_scale() {
        assert_eq!(
            [
                space::XS,
                space::SM,
                space::MD,
                space::LG,
                space::XL,
                space::XXL
            ],
            [4., 8., 12., 16., 24., 32.]
        );
    }
}
