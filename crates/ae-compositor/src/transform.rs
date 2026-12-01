//! Scroll offset and pinch-zoom about a viewport focal point.
//!
//! Spec: Aux Engine SPEC §13 (scroll and pinch-zoom run off the main thread).
//! Rubber-band and spring integration are absent; offsets clamp to the content.

use crate::MAX_CONTENT_EXTENT;
use crate::error::{CompositorError, validation};

/// Scroll position and pinch scale mapping content pixels into the viewport.
///
/// `scroll` is the content point under the viewport origin. One viewport pixel
/// covers `1 / scale` content pixels. Scale is clamped to
/// [`Self::MIN_SCALE`]..=[`Self::MAX_SCALE`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollPinch {
    scroll_x: f32,
    scroll_y: f32,
    scale: f32,
    viewport_width: u32,
    viewport_height: u32,
    content_width: u32,
    content_height: u32,
}

impl ScrollPinch {
    /// Smallest pinch scale. `0.25` is exact in binary32.
    pub const MIN_SCALE: f32 = 0.25;
    /// Largest pinch scale. `8` is exact in binary32.
    pub const MAX_SCALE: f32 = 8.0;

    /// Identity scale with the viewport origin at the content origin.
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] when an edge is zero or above
    /// [`MAX_CONTENT_EXTENT`](crate::MAX_CONTENT_EXTENT).
    pub fn new(
        viewport_width: u32,
        viewport_height: u32,
        content_width: u32,
        content_height: u32,
    ) -> Result<Self, CompositorError> {
        validate_extent(viewport_width, viewport_height, "viewport")?;
        validate_extent(content_width, content_height, "content")?;
        Ok(Self {
            scroll_x: 0.0,
            scroll_y: 0.0,
            scale: 1.0,
            viewport_width,
            viewport_height,
            content_width,
            content_height,
        })
    }

    /// Current pinch scale.
    #[must_use]
    pub const fn scale(self) -> f32 {
        self.scale
    }

    /// Content point under the viewport origin.
    #[must_use]
    pub const fn scroll(self) -> (f32, f32) {
        (self.scroll_x, self.scroll_y)
    }

    /// Viewport size in CSS pixels.
    #[must_use]
    pub const fn viewport(self) -> (u32, u32) {
        (self.viewport_width, self.viewport_height)
    }

    /// Content size in CSS pixels.
    #[must_use]
    pub const fn content(self) -> (u32, u32) {
        (self.content_width, self.content_height)
    }

    /// Moves the scroll offset by a viewport-pixel delta.
    ///
    /// A positive `horizontal` delta reveals content to the right. The delta is
    /// divided by the pinch scale, then the offset is clamped.
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] when a delta is non-finite.
    pub fn scroll_by(&mut self, horizontal: f32, vertical: f32) -> Result<(), CompositorError> {
        if !horizontal.is_finite() || !vertical.is_finite() {
            return Err(validation("scroll delta must be finite"));
        }
        self.scroll_x += horizontal / self.scale;
        self.scroll_y += vertical / self.scale;
        self.clamp_scroll();
        Ok(())
    }

    /// Sets the pinch scale about a viewport focal point.
    ///
    /// The content point under `(focal_x, focal_y)` stays fixed, then scroll
    /// is clamped to the content. `scale` is clamped to
    /// [`Self::MIN_SCALE`]..=[`Self::MAX_SCALE`].
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] when the scale or focal point
    /// is non-finite, or the scale is not positive.
    pub fn pinch_to(
        &mut self,
        scale: f32,
        focal_x: f32,
        focal_y: f32,
    ) -> Result<(), CompositorError> {
        if !scale.is_finite() || scale <= 0.0 {
            return Err(validation("pinch scale must be finite and positive"));
        }
        if !focal_x.is_finite() || !focal_y.is_finite() {
            return Err(validation("pinch focal point must be finite"));
        }
        let content_x = self.scroll_x + focal_x / self.scale;
        let content_y = self.scroll_y + focal_y / self.scale;
        self.scale = clamp_scale(scale);
        self.scroll_x = content_x - focal_x / self.scale;
        self.scroll_y = content_y - focal_y / self.scale;
        self.clamp_scroll();
        Ok(())
    }

    /// Maps a content point into viewport pixels.
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] when an input or the mapped
    /// point is non-finite.
    pub fn content_to_viewport(&self, x: f32, y: f32) -> Result<(f32, f32), CompositorError> {
        if !x.is_finite() || !y.is_finite() {
            return Err(validation("content point must be finite"));
        }
        let mapped_x = (x - self.scroll_x) * self.scale;
        let mapped_y = (y - self.scroll_y) * self.scale;
        if !mapped_x.is_finite() || !mapped_y.is_finite() {
            return Err(validation("viewport point is non-finite"));
        }
        Ok((mapped_x, mapped_y))
    }

    /// Maps a viewport point into content pixels.
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] when an input or the mapped
    /// point is non-finite.
    pub fn viewport_to_content(&self, x: f32, y: f32) -> Result<(f32, f32), CompositorError> {
        if !x.is_finite() || !y.is_finite() {
            return Err(validation("viewport point must be finite"));
        }
        let mapped_x = self.scroll_x + x / self.scale;
        let mapped_y = self.scroll_y + y / self.scale;
        if !mapped_x.is_finite() || !mapped_y.is_finite() {
            return Err(validation("content point is non-finite"));
        }
        Ok((mapped_x, mapped_y))
    }

    /// Integer content rectangle covering the visible area, clipped to the content.
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] when the visible edges are non-finite.
    pub fn visible_content_rect(&self) -> Result<crate::ContentRect, CompositorError> {
        let x0 = floor_extent(self.scroll_x)?;
        let y0 = floor_extent(self.scroll_y)?;
        let visible_width = extent_to_f32(self.viewport_width) / self.scale;
        let visible_height = extent_to_f32(self.viewport_height) / self.scale;
        let x1 = ceil_extent(self.scroll_x + visible_width)?.min(self.content_width);
        let y1 = ceil_extent(self.scroll_y + visible_height)?.min(self.content_height);
        let x0 = x0.min(self.content_width.saturating_sub(1));
        let y0 = y0.min(self.content_height.saturating_sub(1));
        let width = x1.saturating_sub(x0).max(1);
        let height = y1.saturating_sub(y0).max(1);
        Ok(crate::ContentRect {
            x: x0,
            y: y0,
            width,
            height,
        })
    }

    fn clamp_scroll(&mut self) {
        self.scroll_x = clamp_scroll_axis(
            self.scroll_x,
            self.content_width,
            self.viewport_width,
            self.scale,
        );
        self.scroll_y = clamp_scroll_axis(
            self.scroll_y,
            self.content_height,
            self.viewport_height,
            self.scale,
        );
    }
}

fn validate_extent(width: u32, height: u32, label: &str) -> Result<(), CompositorError> {
    if width == 0 || height == 0 || width > MAX_CONTENT_EXTENT || height > MAX_CONTENT_EXTENT {
        return Err(validation(format!(
            "{label} edges must be 1..={MAX_CONTENT_EXTENT}"
        )));
    }
    Ok(())
}

fn clamp_scale(scale: f32) -> f32 {
    scale.clamp(ScrollPinch::MIN_SCALE, ScrollPinch::MAX_SCALE)
}

fn clamp_scroll_axis(offset: f32, content: u32, viewport: u32, scale: f32) -> f32 {
    let visible = extent_to_f32(viewport) / scale;
    let mut max_offset = extent_to_f32(content) - visible;
    if max_offset < 0.0 || !max_offset.is_finite() {
        max_offset = 0.0;
    }
    if offset < 0.0 || !offset.is_finite() {
        0.0
    } else if offset > max_offset {
        max_offset
    } else {
        offset
    }
}

fn floor_extent(value: f32) -> Result<u32, CompositorError> {
    if !value.is_finite() || value < 0.0 {
        return Err(validation("content edge must be finite and non-negative"));
    }
    let floored = value.floor();
    if floored > extent_to_f32(MAX_CONTENT_EXTENT) {
        return Err(validation("content edge exceeds the compositor extent"));
    }
    Ok(f32_to_u32(floored))
}

fn ceil_extent(value: f32) -> Result<u32, CompositorError> {
    if !value.is_finite() || value < 0.0 {
        return Err(validation("content edge must be finite and non-negative"));
    }
    let ceiled = value.ceil();
    if ceiled > extent_to_f32(MAX_CONTENT_EXTENT) {
        return Err(validation("content edge exceeds the compositor extent"));
    }
    Ok(f32_to_u32(ceiled))
}

/// `value` is a validated extent at most [`MAX_CONTENT_EXTENT`], which is exact in `f32`.
#[allow(clippy::cast_precision_loss)]
fn extent_to_f32(value: u32) -> f32 {
    value as f32
}

/// `value` is a non-negative integer at most [`MAX_CONTENT_EXTENT`].
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn f32_to_u32(value: f32) -> u32 {
    value as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(left: f32, right: f32) -> bool {
        (left - right).abs() < 0.001
    }

    #[test]
    fn pinch_keeps_the_focal_content_point_fixed() -> Result<(), CompositorError> {
        let mut transform = ScrollPinch::new(200, 200, 1000, 1000)?;
        let before = transform.viewport_to_content(100.0, 80.0)?;
        transform.pinch_to(2.0, 100.0, 80.0)?;
        let after = transform.viewport_to_content(100.0, 80.0)?;
        assert!(close(before.0, after.0));
        assert!(close(before.1, after.1));
        assert!(close(transform.scale(), 2.0));
        assert!(close(transform.scroll().0, 50.0));
        assert!(close(transform.scroll().1, 40.0));
        Ok(())
    }

    #[test]
    fn scroll_clamps_to_the_content() -> Result<(), CompositorError> {
        let mut transform = ScrollPinch::new(200, 100, 1000, 400)?;
        transform.scroll_by(10_000.0, -50.0)?;
        assert!(close(transform.scroll().0, 800.0));
        assert!(close(transform.scroll().1, 0.0));
        transform.pinch_to(2.0, 0.0, 0.0)?;
        assert!(transform.scroll().0 <= 900.0);
        assert!(transform.scale() <= ScrollPinch::MAX_SCALE);
        assert!(ScrollPinch::new(0, 10, 10, 10).is_err());
        Ok(())
    }
}
