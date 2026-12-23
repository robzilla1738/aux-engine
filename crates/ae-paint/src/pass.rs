//! What one lowering of a display list may hold in rasterized groups.
//!
//! A group a filter or mask processes is drawn into images before the scene is
//! rasterized. The budget bounds the pixels held at one time; a group that
//! does not fit is drawn at a lower resolution, never left out.
//!
//! Spec: Filter Effects 1 §5.

/// Pixels one lowered scene may hold, when four times its own pixel count is
/// less than this.
const MIN_RETAINED_PIXELS: f64 = 67_108_864.0;
/// What a group keeps however little is left, so that it still shows.
const MIN_GROUP_PIXELS: f64 = 4096.0;

/// What one lowering holds in rasterized groups.
#[derive(Debug)]
pub(crate) struct FilterPass {
    limit: f64,
    retained: f64,
}

impl FilterPass {
    /// The budget of a scene of `width` by `height` device pixels.
    pub(crate) fn new(width: u32, height: u32) -> Self {
        Self {
            limit: (4.0 * f64::from(width) * f64::from(height)).max(MIN_RETAINED_PIXELS),
            retained: 0.0,
        }
    }

    /// The factor, at most one, to scale each side of rasters totalling
    /// `pixels` by. One group takes at most half of what is left.
    #[allow(clippy::cast_possible_truncation)]
    pub(crate) fn fit(&self, pixels: f64) -> f32 {
        let share = ((self.limit - self.retained) * 0.5).max(MIN_GROUP_PIXELS);
        (share / pixels).sqrt().min(1.0) as f32
    }

    /// Counts `pixels` that stay held.
    pub(crate) fn hold(&mut self, pixels: f64) {
        self.retained += pixels;
    }

    /// The pixels held now, to return to once later rasters are dropped.
    pub(crate) fn held(&self) -> f64 {
        self.retained
    }

    /// Forgets what was held since [`Self::held`] returned `mark`.
    pub(crate) fn release_to(&mut self, mark: f64) {
        self.retained = mark;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_that_does_not_fit_is_scaled_down_not_dropped() {
        let mut pass = FilterPass::new(100, 100);
        assert!((pass.fit(1.0e6) - 1.0).abs() < f32::EPSILON);
        // Past half of what is left, both sides shrink to fit that half.
        let factor = pass.fit(4.0 * MIN_RETAINED_PIXELS);
        assert!((factor - 0.353_55).abs() < 1.0e-4, "{factor}");
        let mark = pass.held();
        pass.hold(2.0 * MIN_RETAINED_PIXELS);
        let exhausted = pass.fit(4.0 * MIN_GROUP_PIXELS);
        assert!((exhausted - 0.5).abs() < f32::EPSILON, "{exhausted}");
        pass.release_to(mark);
        assert!((pass.fit(1.0e6) - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn a_large_scene_holds_four_times_itself() {
        let pass = FilterPass::new(8192, 8192);
        assert!((pass.fit(2.0 * 8192.0 * 8192.0) - 1.0).abs() < f32::EPSILON);
        assert!(pass.fit(2.1 * 8192.0 * 8192.0) < 1.0);
    }
}
