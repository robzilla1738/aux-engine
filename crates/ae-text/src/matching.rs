#![forbid(unsafe_code)]

//! Style distance between a font request and a candidate face.
//!
//! Spec: CSS Fonts 4 §5.2 step 4 — `font-stretch` narrows the family first,
//! then `font-style`, then `font-weight`. Every rank is a `(tier, gap)` pair
//! where the lower value is searched earlier, so comparing the three ranks in
//! that order reproduces the successive narrowing.

use crate::face::{Face, FaceStyleDescriptor, FontQuery};

/// One searched-in-order distance: the search direction, then how far the
/// face's range lies in that direction, in thousandths of the property's unit.
type Tier = (u8, u32);

/// The oblique angle from which a request prefers steeper faces over shallower
/// ones, and which separates a visible slant from an upright face.
///
/// Spec: CSS Fonts 4 §5.2 step 4.2.
const SLANT_PIVOT_DEG: f64 = 11.0;

/// Stretch, slope, and weight distance, narrowed in that order.
pub(crate) type StyleDistance = (Tier, Tier, (u8, u16));

/// Style distance of `face` from `query`, compared lexicographically.
pub(crate) fn style_distance(face: &Face, query: &FontQuery) -> StyleDistance {
    let (lo, hi) = face.weight_range();
    (
        stretch_rank(query.stretch, face.stretch_range()),
        slope_rank(face, query),
        weight_rank(query.weight, query.weight.clamp(lo, hi)),
    )
}

/// Whether two faces belong to one composite face for `query`: the same stretch
/// and slope distance, so only `unicode-range` or weight tells them apart.
pub(crate) fn same_width_and_slope(left: &Face, right: &Face, query: &FontQuery) -> bool {
    let (left_width, left_slope, _) = style_distance(left, query);
    let (right_width, right_slope, _) = style_distance(right, query);
    left_width == right_width && left_slope == right_slope
}

/// Distance in thousandths, saturating at the type's bounds.
fn milli(gap: f64) -> u32 {
    if !gap.is_finite() || gap <= 0.0 {
        return 0;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped to the range
    let scaled = (gap * 1000.0).round().min(f64::from(u32::MAX)) as u32;
    scaled
}

/// Spec: CSS Fonts 4 §5.2 step 4.1. A request at or below `100%` searches
/// narrower faces before wider ones; a wider request searches the other way.
pub(crate) fn stretch_rank(target: f64, (lo, hi): (f64, f64)) -> Tier {
    let wider_first = target > 100.0;
    if target < lo {
        (if wider_first { 1 } else { 2 }, milli(lo - target))
    } else if target > hi {
        (if wider_first { 2 } else { 1 }, milli(target - hi))
    } else {
        (0, 0)
    }
}

/// How a face can satisfy `font-style`.
struct Slope {
    /// The face has a true italic design.
    italic: bool,
    /// Oblique angles the face covers, in CSS degrees. `0..0` is upright, and
    /// `None` an italic design with no upright or oblique form.
    angles: Option<(f64, f64)>,
}

impl Slope {
    fn of(face: &Face) -> Self {
        match face.style_descriptor() {
            FaceStyleDescriptor::Normal => Self {
                italic: false,
                angles: Some((0.0, 0.0)),
            },
            FaceStyleDescriptor::Italic => Self {
                italic: true,
                angles: None,
            },
            FaceStyleDescriptor::Oblique(from, to) => Self {
                italic: false,
                angles: Some((from.min(to), from.max(to))),
            },
            FaceStyleDescriptor::Auto => {
                let italic = face.italic_capable();
                let angles = face
                    .slant_axis_angles()
                    .or_else(|| face.supports_upright().then_some((0.0, 0.0)))
                    .or_else(|| {
                        (!italic).then_some((
                            crate::color::DEFAULT_OBLIQUE_DEG,
                            crate::color::DEFAULT_OBLIQUE_DEG,
                        ))
                    });
                Self { italic, angles }
            }
        }
    }
}

/// Spec: CSS Fonts 4 §5.2 step 4.2.
fn slope_rank(face: &Face, query: &FontQuery) -> Tier {
    let slope = Slope::of(face);
    match (query.italic, query.oblique_deg) {
        (true, None) => italic_rank(&slope, query.italic_oblique_fallback),
        (_, Some(angle)) if angle.is_finite() => oblique_rank(&slope, angle),
        _ => oblique_rank(&slope, 0.0),
    }
}

/// An `italic` request: italic designs, then oblique faces from the pivot
/// upward, then shallower ones, then upright and backward-slanted faces.
///
/// `font-synthesis-style: oblique-only` blocks the oblique fallback
/// (CSS Fonts 4 §7.3), which leaves oblique faces as a last resort.
fn italic_rank(slope: &Slope, oblique_fallback: bool) -> Tier {
    if slope.italic {
        return (0, 0);
    }
    let Some((lo, hi)) = slope.angles else {
        return (5, 0);
    };
    let upright = lo <= 0.0 && hi >= 0.0;
    if !oblique_fallback {
        return if upright { (1, 0) } else { (4, 0) };
    }
    if hi >= SLANT_PIVOT_DEG {
        (1, milli(lo.max(SLANT_PIVOT_DEG) - SLANT_PIVOT_DEG))
    } else if hi > 0.0 {
        (2, milli(SLANT_PIVOT_DEG - hi))
    } else if upright {
        (3, 0)
    } else {
        (4, milli(-hi))
    }
}

/// An `oblique <angle>` request; `normal` is the angle zero.
fn oblique_rank(slope: &Slope, angle: f64) -> Tier {
    let Some((lo, hi)) = slope.angles else {
        // `normal` falls back to italic before a backward slant. A slanted
        // request never falls back to italic while any other face exists
        // (CSSWG resolution on CSS Fonts 4 §5.2, csswg-drafts#9389).
        return if angle == 0.0 { (2, 0) } else { (4, 0) };
    };
    // A backward slant is the forward search mirrored about zero.
    let (angle, lo, hi) = if angle < 0.0 {
        (-angle, -hi, -lo)
    } else {
        (angle, lo, hi)
    };
    if lo <= angle && angle <= hi {
        return (0, 0);
    }
    let ranked = if angle >= SLANT_PIVOT_DEG {
        if lo > angle {
            (0, lo - angle)
        } else if hi > 0.0 {
            (1, angle - hi)
        } else {
            (3, -hi)
        }
    } else if lo > angle {
        (1, lo - angle)
    } else if hi >= 0.0 {
        (0, angle - hi)
    } else {
        (3, -hi)
    };
    (ranked.0, milli(ranked.1))
}

/// Spec: CSS Fonts 4 §5.2 (`font-weight` matching). Lower rank wins.
///
/// For `400..=500`, check `target..=500` ascending, then `< target` descending,
/// then `> 500` ascending. For `< 400`, check `<= target` descending, then
/// `> target` ascending. For `> 500`, check `>= target` ascending, then
/// `< target` descending.
pub(crate) fn weight_rank(target: u16, candidate: u16) -> (u8, u16) {
    let gap = target.abs_diff(candidate);
    if (400..=500).contains(&target) {
        if candidate >= target && candidate <= 500 {
            (0, gap)
        } else if candidate < target {
            (1, gap)
        } else {
            (2, gap)
        }
    } else if target < 400 {
        if candidate <= target {
            (0, gap)
        } else {
            (1, gap)
        }
    } else if candidate >= target {
        (0, gap)
    } else {
        (1, gap)
    }
}

#[cfg(test)]
mod tests {
    use super::{Slope, italic_rank, oblique_rank, stretch_rank};

    fn angles(lo: f64, hi: f64) -> Slope {
        Slope {
            italic: false,
            angles: Some((lo, hi)),
        }
    }

    #[test]
    fn stretch_searches_narrower_first_up_to_normal_width() {
        assert_eq!(stretch_rank(100.0, (75.0, 125.0)), (0, 0));
        // Equidistant from `normal`: the narrower face is searched first.
        assert!(stretch_rank(100.0, (90.0, 90.0)) < stretch_rank(100.0, (110.0, 110.0)));
        assert!(stretch_rank(75.0, (50.0, 50.0)) < stretch_rank(75.0, (80.0, 80.0)));
        assert!(stretch_rank(125.0, (200.0, 200.0)) < stretch_rank(125.0, (112.5, 112.5)));
    }

    #[test]
    fn oblique_searches_away_from_upright_then_back() {
        assert!(oblique_rank(&angles(90.0, 90.0), 20.0) < oblique_rank(&angles(15.0, 15.0), 20.0));
        assert!(oblique_rank(&angles(5.0, 5.0), 20.0) < oblique_rank(&angles(0.0, 0.0), 20.0));
        // Below the pivot, shallower faces come first.
        assert!(oblique_rank(&angles(0.0, 0.0), 5.0) < oblique_rank(&angles(6.0, 6.0), 5.0));
        // Backward slants mirror the search.
        assert!(
            oblique_rank(&angles(-90.0, -90.0), -45.0) < oblique_rank(&angles(-20.0, -20.0), -45.0)
        );
        assert!(oblique_rank(&angles(20.0, 20.0), 0.0) < oblique_rank(&angles(-1.0, -1.0), 0.0));
    }

    #[test]
    fn italic_design_is_the_last_resort_of_a_slanted_request() {
        let italic = Slope {
            italic: true,
            angles: None,
        };
        for request in [5.0, 20.0, -20.0] {
            assert!(oblique_rank(&angles(0.0, 0.0), request) < oblique_rank(&italic, request));
            assert!(oblique_rank(&angles(-30.0, -30.0), request) < oblique_rank(&italic, request));
        }
        // `normal` still prefers an italic design to a backward slant.
        assert!(oblique_rank(&angles(5.0, 5.0), 0.0) < oblique_rank(&italic, 0.0));
        assert!(oblique_rank(&italic, 0.0) < oblique_rank(&angles(-5.0, -5.0), 0.0));
        assert!(italic_rank(&italic, true) < italic_rank(&angles(14.0, 14.0), true));
        assert!(italic_rank(&angles(14.0, 14.0), true) < italic_rank(&angles(0.0, 0.0), true));
        assert!(italic_rank(&angles(0.0, 0.0), false) < italic_rank(&angles(14.0, 14.0), false));
    }
}
