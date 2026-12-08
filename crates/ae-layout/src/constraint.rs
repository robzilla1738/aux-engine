#![forbid(unsafe_code)]

//! Available space for one layout attempt.
//!
//! Spec: CSS 2.2 §10.1 (containing block) and CSS Fragmentation 3 (fragmentainer).

/// The four `LayoutNG` inputs that describe the space a box is laid out into.
///
/// Formatters read this on every block and inline layout. Percentages use the
/// bases below. `bfc_*_offset` is this border box inside the nearest block
/// formatting context, so float exclusion tests share one coordinate space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConstraintSpace {
    /// Containing-block inline size, in CSS pixels.
    pub available_inline: f64,
    /// Containing-block block size when it is definite.
    pub available_block: Option<f64>,
    /// Inline percentage basis. For `horizontal-tb` this is the CB width.
    pub percentage_inline_basis: f64,
    /// Block percentage basis. `None` means a percentage block size is cyclic.
    pub percentage_block_basis: Option<f64>,
    /// Border-box inline origin in the nearest BFC.
    pub bfc_inline_offset: f64,
    /// Border-box block origin in the nearest BFC.
    pub bfc_block_offset: f64,
    /// Fragmentainer block size, when this box is being fragmented.
    pub fragmentainer_block_size: Option<f64>,
    /// Viewport scroll on the inline axis, in the root border-box coordinate space.
    pub scroll_inline: f64,
    /// Viewport scroll on the block axis, in the root border-box coordinate space.
    pub scroll_block: f64,
}

impl ConstraintSpace {
    /// A horizontal containing block of `available_inline` pixels, indefinite block size.
    #[must_use]
    pub fn horizontal(available_inline: f64) -> Self {
        Self {
            available_inline,
            available_block: None,
            percentage_inline_basis: available_inline,
            percentage_block_basis: None,
            bfc_inline_offset: 0.0,
            bfc_block_offset: 0.0,
            fragmentainer_block_size: None,
            scroll_inline: 0.0,
            scroll_block: 0.0,
        }
    }
}
