//! What one lowering of a display list may hold in rasterized groups.
//!
//! A group a filter or mask processes is drawn into images before the scene is
//! rasterized, and a scene that lowers nested effect layers holds one surface
//! per layer while it draws. The budget bounds the pixels held at one time; a
//! group or scene that does not fit is drawn at a lower resolution, never left
//! out.
//!
//! Spec: Filter Effects 1 §5.

/// Pixels one lowered scene may hold, when four times its own pixel count is
/// less than this.
const MIN_RETAINED_PIXELS: f64 = 67_108_864.0;
/// What a group keeps however little is left, so that it still shows.
const MIN_GROUP_PIXELS: f64 = 4096.0;

/// What one lowering holds in rasterized groups.
#[derive(Debug)]
pub(crate) struct SurfaceBudget {
    limit: f64,
    retained: f64,
    #[cfg(test)]
    peak: f64,
    #[cfg(test)]
    work: f64,
    #[cfg(test)]
    deepest_layers: f64,
}

impl SurfaceBudget {
    /// The budget of a scene of `width` by `height` device pixels.
    pub(crate) fn new(width: u32, height: u32) -> Self {
        Self {
            limit: (4.0 * f64::from(width) * f64::from(height)).max(MIN_RETAINED_PIXELS),
            retained: 0.0,
            #[cfg(test)]
            peak: 0.0,
            #[cfg(test)]
            work: 0.0,
            #[cfg(test)]
            deepest_layers: 1.0,
        }
    }

    /// A pass with `limit` pixels of budget, for tests that prove the bounds.
    #[cfg(test)]
    pub(crate) fn with_limit(limit: f64) -> Self {
        Self {
            limit,
            retained: 0.0,
            peak: 0.0,
            work: 0.0,
            deepest_layers: 1.0,
        }
    }

    /// The factor, at most one, to scale each side of rasters totalling
    /// `pixels` by. One group takes at most half of what is left after keeping
    /// one minimum group for each of `remaining_surfaces` nested surfaces still
    /// to lower, so the per-group floor can never push held planes past the
    /// budget.
    #[allow(clippy::cast_possible_truncation)]
    pub(crate) fn fit(&self, pixels: f64, remaining_surfaces: u32) -> f32 {
        let reserve = f64::from(remaining_surfaces) * MIN_GROUP_PIXELS;
        let available = (self.limit - self.retained - reserve).max(0.0);
        let share = ((available * 0.5).max(MIN_GROUP_PIXELS.min(available))).min(available);
        (share / pixels).sqrt().min(1.0) as f32
    }

    /// Counts `pixels` that stay held.
    pub(crate) fn hold(&mut self, pixels: f64) {
        self.retained += pixels;
        #[cfg(test)]
        {
            self.peak = self.peak.max(self.retained);
        }
    }

    /// The factor, at most one, to scale a raster of `pixels` pixels whose
    /// scene composites `layers` nested layers by. A scene of nested layers
    /// keeps one surface per layer while it is drawn; half of what is left is
    /// shared between them. Callers keep every raster at least one pixel on
    /// each side after scaling.
    #[allow(clippy::cast_possible_truncation)]
    pub(crate) fn fit_layers(&self, pixels: f64, layers: f64) -> f32 {
        let share = (self.limit - self.retained).max(0.0) * 0.5;
        let target = (share / layers.max(1.0)).max(1.0);
        if pixels <= target {
            return 1.0;
        }
        (target / pixels).sqrt().min(1.0) as f32
    }

    /// The pixels held now, to return to once later rasters are dropped.
    pub(crate) fn held(&self) -> f64 {
        self.retained
    }

    /// Forgets what was held since [`Self::held`] returned `mark`.
    pub(crate) fn release_to(&mut self, mark: f64) {
        self.retained = mark;
    }

    /// Accounts for one rasterization of `pixels` pixels holding `layers`
    /// nested effect layers.
    pub(crate) fn charge(&mut self, pixels: f64, layers: f64) {
        #[cfg(test)]
        {
            self.work += pixels * layers;
            self.deepest_layers = self.deepest_layers.max(layers);
        }
        #[cfg(not(test))]
        {
            let _ = (&mut *self, pixels, layers);
        }
    }

    #[cfg(test)]
    pub(crate) fn limit(&self) -> f64 {
        self.limit
    }

    #[cfg(test)]
    pub(crate) fn peak_held(&self) -> f64 {
        self.peak
    }

    #[cfg(test)]
    pub(crate) fn work(&self) -> f64 {
        self.work
    }

    #[cfg(test)]
    pub(crate) fn deepest_layers(&self) -> f64 {
        self.deepest_layers
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_that_does_not_fit_is_scaled_down_not_dropped() {
        let mut pass = SurfaceBudget::new(100, 100);
        assert!((pass.fit(1.0e6, 0) - 1.0).abs() < f32::EPSILON);
        // Past half of what is left, both sides shrink to fit that half.
        let factor = pass.fit(4.0 * MIN_RETAINED_PIXELS, 0);
        assert!((factor - 0.353_55).abs() < 1.0e-4, "{factor}");
        let mark = pass.held();
        pass.hold(2.0 * MIN_RETAINED_PIXELS);
        // An exhausted budget hands out no more pixels; the caller's tile floor
        // keeps each raster one pixel on each side.
        let exhausted = pass.fit(4.0 * MIN_GROUP_PIXELS, 0);
        assert!(exhausted == 0.0, "{exhausted}");
        pass.release_to(mark);
        assert!((pass.fit(1.0e6, 0) - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn a_large_scene_holds_four_times_itself() {
        let pass = SurfaceBudget::new(8192, 8192);
        assert!((pass.fit(2.0 * 8192.0 * 8192.0, 0) - 1.0).abs() < f32::EPSILON);
        assert!(pass.fit(2.1 * 8192.0 * 8192.0, 0) < 1.0);
    }

    #[test]
    fn fit_reserves_one_minimum_group_for_each_remaining_surface() {
        let pass = SurfaceBudget::with_limit(1_000_000.0);
        let free = pass.fit(1_000_000.0, 0);
        let reserved = pass.fit(1_000_000.0, 4);
        assert!(reserved < free, "{reserved} !< {free}");
        let own = 1_000_000.0 * f64::from(reserved).powi(2);
        assert!(own <= 1_000_000.0 - 4.0 * MIN_GROUP_PIXELS, "{own}");
    }

    #[test]
    fn nested_layers_share_the_remaining_budget_and_keep_one_pixel() {
        let mut pass = SurfaceBudget::with_limit(1_000_000.0);
        pass.hold(400_000.0);
        // Half of what is left, 300 000 pixels, shared by 30 layers.
        let factor = pass.fit_layers(1_000_000.0, 30.0);
        assert!((factor - 0.1).abs() < 1.0e-5, "{factor}");
        // A single layer that already fits is never enlarged.
        assert!((pass.fit_layers(100_000.0, 2.0) - 1.0).abs() < f32::EPSILON);
        // An exhausted budget allocates a one-pixel scene; callers keep every
        // tile at least one pixel per side after scaling.
        pass.hold(600_000.0);
        assert!((pass.fit_layers(1_000_000.0, 10.0) - 0.001).abs() < 1.0e-5);
        pass.release_to(0.0);
        assert!((pass.fit_layers(1_000_000.0, 2.0) - 0.5).abs() < f32::EPSILON);
    }
}
