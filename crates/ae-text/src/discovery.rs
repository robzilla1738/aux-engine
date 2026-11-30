#![forbid(unsafe_code)]

//! System font enumeration.
//!
//! Spec: CSS Fonts 4 §5. The macOS path asks Core Text for descriptors and
//! reads the font files itself. Other targets return
//! [`TextError::DiscoveryUnavailable`] instead of an empty success.

use crate::error::TextError;
use crate::face::Face;

/// A face Core Text (or another enumerator) can load from a file.
#[derive(Debug, Clone, PartialEq)]
pub struct SystemFont {
    /// CSS family name.
    pub family: String,
    /// PostScript name, when the descriptor has one.
    pub postscript: String,
    /// Style name from the descriptor.
    pub style: String,
    /// Filesystem path of the font file.
    pub path: String,
    /// CSS weight approximated from the Core Text weight trait.
    pub weight: u16,
    /// CSS stretch percentage approximated from the width trait.
    pub stretch: f64,
    /// Italic or oblique trait.
    pub italic: bool,
}

impl SystemFont {
    /// Reads the file and parses a face, preferring the collection index whose
    /// PostScript name matches.
    ///
    /// # Errors
    /// Returns [`TextError::Io`] when the file cannot be read and
    /// [`TextError::InvalidFont`] when no index parses.
    pub fn load(&self) -> Result<Face, TextError> {
        let bytes = std::fs::read(&self.path).map_err(TextError::Io)?;
        let mut fallback = None;
        for index in 0..16u32 {
            let face = Face::from_bytes_named(&bytes, index, Some(self.family.clone()));
            let Ok(face) = face else {
                if index == 0 && fallback.is_none() {
                    continue;
                }
                break;
            };
            if self.postscript.is_empty()
                || face.postscript().eq_ignore_ascii_case(&self.postscript)
            {
                return Ok(face);
            }
            if fallback.is_none() {
                fallback = Some(face);
            }
        }
        fallback.ok_or(TextError::InvalidFont)
    }
}

/// Enumerates installed fonts.
///
/// # Errors
/// Non-Apple targets return [`TextError::DiscoveryUnavailable`]. Apple targets
/// return [`TextError::DiscoveryFailed`] when Core Text yields no loadable file.
pub fn discover_system_fonts() -> Result<Vec<SystemFont>, TextError> {
    #[cfg(target_vendor = "apple")]
    {
        crate::coretext::enumerate()
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        Err(TextError::DiscoveryUnavailable)
    }
}

/// Maps a Core Text weight trait in −1..=1 onto CSS 1..=1000.
///
/// The anchors are the Core Text trait samples `WebKit` uses (−0.8 → 100 through
/// 0.62 → 900). Values between anchors are linear. The result is clamped.
#[must_use]
pub(crate) fn weight_from_trait(trait_value: f64) -> u16 {
    const STOPS: [(f64, f64); 9] = [
        (-0.8, 100.0),
        (-0.6, 200.0),
        (-0.4, 300.0),
        (0.0, 400.0),
        (0.23, 500.0),
        (0.3, 600.0),
        (0.4, 700.0),
        (0.56, 800.0),
        (0.62, 900.0),
    ];
    let weight = if trait_value <= STOPS[0].0 {
        lerp_edge(-1.0, 1.0, STOPS[0].0, STOPS[0].1, trait_value)
    } else if trait_value >= STOPS[8].0 {
        lerp_edge(STOPS[8].0, STOPS[8].1, 1.0, 1000.0, trait_value)
    } else {
        let mut found = STOPS[8].1;
        for pair in STOPS.windows(2) {
            let (left, right) = (pair[0], pair[1]);
            if trait_value <= right.0 {
                let span = right.0 - left.0;
                let t = if span.abs() <= f64::EPSILON {
                    0.0
                } else {
                    (trait_value - left.0) / span
                };
                found = left.1 + (right.1 - left.1) * t;
                break;
            }
        }
        found
    };
    round_weight(weight.clamp(1.0, 1000.0))
}

/// Maps a Core Text width trait onto a CSS stretch percentage, clamped to 50..=200.
#[must_use]
pub(crate) fn stretch_from_trait(trait_value: f64) -> f64 {
    (100.0 + trait_value * 100.0).clamp(50.0, 200.0)
}

fn lerp_edge(x0: f64, y0: f64, x1: f64, y1: f64, x: f64) -> f64 {
    let span = x1 - x0;
    if span.abs() <= f64::EPSILON {
        return y0;
    }
    y0 + (y1 - y0) * ((x - x0) / span)
}

fn round_weight(value: f64) -> u16 {
    let mut whole = 0u16;
    let mut rest = value;
    while rest >= 1.0 {
        rest -= 1.0;
        whole = whole.saturating_add(1);
    }
    if rest >= 0.5 {
        whole = whole.saturating_add(1);
    }
    whole.clamp(1, 1000)
}

#[cfg(test)]
mod tests {
    use super::{stretch_from_trait, weight_from_trait};

    #[test]
    fn trait_anchors() {
        assert_eq!(weight_from_trait(0.0), 400);
        assert_eq!(weight_from_trait(0.4), 700);
        assert_eq!(weight_from_trait(-0.4), 300);
        let stretch = stretch_from_trait(0.0);
        assert!(stretch > 99.0 && stretch < 101.0, "{stretch}");
    }
}
