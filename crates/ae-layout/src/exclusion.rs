#![forbid(unsafe_code)]

//! Float margin boxes that shorten line boxes.
//!
//! Spec: CSS 2.2 §9.5 (floats) and §9.5.2 (clearance). The space is copied
//! by value when a nested BFC starts, and threaded through in-flow blocks
//! that share the outer BFC.

/// Which side a float occupies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloatSide {
    /// `float: left` / `inline-start` in LTR.
    Left,
    /// `float: right` / `inline-end` in LTR.
    Right,
}

/// `clear` after blockification. Inlines ignore it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clear {
    /// `clear: none`.
    None,
    /// Clear left floats.
    Left,
    /// Clear right floats.
    Right,
    /// Clear both sides.
    Both,
}

#[derive(Debug, Clone, Copy)]
struct Exclusion {
    side: FloatSide,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

/// Immutable-by-convention list of float margin boxes in one BFC.
///
/// Callers that need a snapshot clone the value. `band` reports the inline
/// interval still open beside floats that overlap a block-direction range.
/// A float whose bottom equals `y` does not affect that line.
#[derive(Debug, Clone, Default)]
pub struct ExclusionSpace {
    floats: Vec<Exclusion>,
}

impl ExclusionSpace {
    /// No floats.
    #[must_use]
    pub fn new() -> Self {
        Self { floats: Vec::new() }
    }

    /// Records a margin box. Coordinates are the BFC border box.
    pub(crate) fn insert(&mut self, side: FloatSide, x: f64, y: f64, width: f64, height: f64) {
        self.floats.push(Exclusion {
            side,
            x,
            y,
            width,
            height,
        });
    }

    pub(crate) fn len(&self) -> usize {
        self.floats.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.floats.is_empty()
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        self.floats.truncate(len);
    }

    pub(crate) fn shift_block_from(&mut self, start: usize, dy: f64) {
        for float in self.floats.iter_mut().skip(start) {
            float.y += dy;
        }
    }

    /// Unclamped inline interval inside `[left, right]` not covered by floats
    /// overlapping `[y, y + height)`. When `start > end`, opposing floats
    /// leave negative space across the range and even a zero-width box does
    /// not fit.
    #[must_use]
    pub fn band_unclamped(&self, y: f64, height: f64, left: f64, right: f64) -> (f64, f64) {
        let mut start = left;
        let mut end = right;
        for float in &self.floats {
            let overlaps = float.y < y + height && float.y + float.height > y;
            if !overlaps {
                continue;
            }
            match float.side {
                FloatSide::Left => start = start.max(float.x + float.width),
                FloatSide::Right => end = end.min(float.x),
            }
        }
        (start, end)
    }

    /// Inline interval inside `[left, right]` not covered by floats overlapping
    /// `[y, y + height)`.
    #[must_use]
    pub fn band(&self, y: f64, height: f64, left: f64, right: f64) -> (f64, f64) {
        let (start, mut end) = self.band_unclamped(y, height, left, right);
        if start > end {
            end = start;
        }
        (start, end)
    }

    /// Lowest margin-box bottom, or `0` when the space is empty.
    #[must_use]
    pub fn lowest_bottom(&self) -> f64 {
        self.lowest_bottom_after(0)
    }

    /// Lowest bottom among floats inserted at or after `start`.
    #[must_use]
    pub(crate) fn lowest_bottom_after(&self, start: usize) -> f64 {
        self.floats
            .iter()
            .skip(start)
            .map(|float| float.y + float.height)
            .fold(0.0, f64::max)
    }

    /// Block-direction position the border edge must clear, in BFC coordinates.
    #[must_use]
    pub fn clear_limit(&self, clear: Clear) -> f64 {
        self.floats
            .iter()
            .filter(|float| match clear {
                Clear::None => false,
                Clear::Left => float.side == FloatSide::Left,
                Clear::Right => float.side == FloatSide::Right,
                Clear::Both => true,
            })
            .map(|float| float.y + float.height)
            .fold(0.0, f64::max)
    }

    /// Next float bottom strictly below `y`, if one exists.
    #[must_use]
    pub fn next_bottom(&self, y: f64) -> Option<f64> {
        self.floats
            .iter()
            .map(|float| float.y + float.height)
            .filter(|bottom| *bottom > y + 0.01)
            .fold(None, |best, bottom| {
                Some(best.map_or(bottom, |current: f64| current.min(bottom)))
            })
    }
}
