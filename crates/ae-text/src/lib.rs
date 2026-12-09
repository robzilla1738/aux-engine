//! Font parsing, system discovery, Unicode bidi, line breaking, and shaping.
//!
//! Spec: CSS Fonts 4 §5 (font matching); CSS Text 3 §4–§5 and CSS Writing Modes 4 §2
//! (direction and `unicode-bidi`); UAX #9, UAX #14, UAX #29. Shaping is `HarfRust`.
//! Metrics and cmap coverage are `Skrifa`. Segmentation and character properties are `ICU4X`.
//! macOS enumeration is Core Text, isolated in the Tier 1 `coretext` module.

#![cfg_attr(not(target_vendor = "apple"), forbid(unsafe_code))]

mod bidi;
mod builtin;
#[cfg(target_vendor = "apple")]
mod coretext;
mod discovery;
mod error;
mod face;
mod linebreak;
mod shape;

pub use bidi::{BaseDirection, BidiParams, UnicodeBidi, resolved_levels};
pub use builtin::builtin_mono_font;
pub use discovery::{
    SystemFont, candidate_order, discover_system_fonts, load_matching_face, normalize_fonts,
};
pub use error::TextError;
pub use face::{Face, FontQuery, FontSet, GenericFamily, Variation, builtin_face};
pub use linebreak::line_break_opportunities;
pub use shape::{Cluster, ShapedGlyph, ShapedText, shape_text};
