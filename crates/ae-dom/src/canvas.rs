//! HTML canvas bitmap backing store.
//!
//! Spec: WHATWG HTML, the `canvas` element. The bitmap is the intrinsic size
//! given by the `width` and `height` content attributes (300 by 150 when those
//! attributes are missing). `fillRect` writes straight sRGB bytes into that
//! bitmap. Setting either attribute drops the bitmap so the next paint is
//! transparent again. Text, paths, and `drawImage` are not stored here.

use std::collections::HashMap;

use ae_base::NodeSlot;
use ae_html::Namespace;

use crate::{Document, DomError};

/// Largest bitmap edge this host will allocate.
const MAX_EDGE: u32 = 4096;
/// Largest bitmap, in bytes. Matches the PNG decoder's image cap.
const MAX_BYTES: usize = 16 * 1024 * 1024;

/// Straight sRGB RGBA8 canvas bitmap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanvasBitmap {
    /// Bitmap width in pixels.
    pub width: u32,
    /// Bitmap height in pixels.
    pub height: u32,
    /// Row-major straight RGBA8, `width * height * 4` bytes.
    pub rgba: Vec<u8>,
}

/// One `fillRect` against a canvas bitmap.
///
/// Spec: WHATWG HTML, `CanvasRenderingContext2D.fillRect`. The rectangle is in
/// bitmap pixels. `color` is straight sRGB RGBA8.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasFill {
    /// Bitmap width the context is using.
    pub bitmap_width: u32,
    /// Bitmap height the context is using.
    pub bitmap_height: u32,
    /// Rectangle origin x.
    pub x: f64,
    /// Rectangle origin y.
    pub y: f64,
    /// Rectangle width. Negative values flip the rectangle.
    pub width: f64,
    /// Rectangle height. Negative values flip the rectangle.
    pub height: f64,
    /// Straight sRGB RGBA8 source color.
    pub color: [u8; 4],
}

impl Document {
    /// The canvas bitmap for `slot`, if a `fillRect` has written one.
    #[must_use]
    pub fn canvas_bitmap(&self, slot: NodeSlot) -> Option<&CanvasBitmap> {
        self.canvas_bitmaps.get(&slot)
    }

    /// Every canvas bitmap in the document, keyed by element slot.
    #[must_use]
    pub fn canvas_bitmaps(&self) -> &HashMap<NodeSlot, CanvasBitmap> {
        &self.canvas_bitmaps
    }

    /// Drops `slot`'s bitmap.
    ///
    /// Spec: WHATWG HTML, the `canvas` element. Setting `width` or `height`
    /// clears the bitmap to transparent black. Absence paints the same pixels.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `slot` is not an HTML `canvas`.
    pub fn clear_canvas(&mut self, slot: NodeSlot) -> Result<(), DomError> {
        self.require_canvas(slot)?;
        self.canvas_bitmaps.remove(&slot);
        Ok(())
    }

    /// Writes `fill.color` through the rectangle into `slot`'s bitmap.
    ///
    /// A size change allocates a new transparent bitmap first. A zero axis
    /// drops the bitmap and paints nothing.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `slot` is not an HTML `canvas`,
    /// or [`DomError::IndexSize`] when the bitmap is larger than this host
    /// allocates.
    pub fn fill_canvas_rect(&mut self, slot: NodeSlot, fill: CanvasFill) -> Result<(), DomError> {
        self.require_canvas(slot)?;
        if fill.bitmap_width == 0 || fill.bitmap_height == 0 {
            self.canvas_bitmaps.remove(&slot);
            return Ok(());
        }
        ensure_bitmap(
            &mut self.canvas_bitmaps,
            slot,
            fill.bitmap_width,
            fill.bitmap_height,
        )?;
        if let Some(bitmap) = self.canvas_bitmaps.get_mut(&slot) {
            paint_rect(bitmap, fill.x, fill.y, fill.width, fill.height, fill.color);
        }
        Ok(())
    }

    fn require_canvas(&self, slot: NodeSlot) -> Result<(), DomError> {
        if self.element_local_name(slot)? == "canvas"
            && self.element_namespace(slot)? == Namespace::Html
        {
            return Ok(());
        }
        Err(DomError::TypeMismatch)
    }
}

fn ensure_bitmap(
    bitmaps: &mut HashMap<NodeSlot, CanvasBitmap>,
    slot: NodeSlot,
    width: u32,
    height: u32,
) -> Result<(), DomError> {
    let bytes = byte_len(width, height)?;
    let same = bitmaps
        .get(&slot)
        .is_some_and(|bitmap| bitmap.width == width && bitmap.height == height);
    if same {
        return Ok(());
    }
    bitmaps.insert(
        slot,
        CanvasBitmap {
            width,
            height,
            rgba: vec![0; bytes],
        },
    );
    Ok(())
}

fn byte_len(width: u32, height: u32) -> Result<usize, DomError> {
    if width > MAX_EDGE || height > MAX_EDGE {
        return Err(DomError::IndexSize);
    }
    let pixels = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .ok_or(DomError::Capacity)?;
    let bytes = pixels.checked_mul(4).ok_or(DomError::Capacity)?;
    if bytes > MAX_BYTES {
        return Err(DomError::IndexSize);
    }
    Ok(bytes)
}

fn paint_rect(bitmap: &mut CanvasBitmap, x: f64, y: f64, w: f64, h: f64, color: [u8; 4]) {
    let Some((x, w)) = normalize_span(x, w) else {
        return;
    };
    let Some((y, h)) = normalize_span(y, h) else {
        return;
    };
    let x0 = floor_to_u32(x, bitmap.width);
    let y0 = floor_to_u32(y, bitmap.height);
    let x1 = ceil_to_u32(x + w, bitmap.width);
    let y1 = ceil_to_u32(y + h, bitmap.height);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    for py in y0..y1 {
        for px in x0..x1 {
            write_pixel(bitmap, px, py, color);
        }
    }
}

fn normalize_span(origin: f64, size: f64) -> Option<(f64, f64)> {
    if !origin.is_finite() || !size.is_finite() || size == 0.0 {
        return None;
    }
    if size < 0.0 {
        let flipped = origin + size;
        flipped.is_finite().then_some((flipped, -size))
    } else {
        Some((origin, size))
    }
}

/// Floor of `value` clamped to `0..=limit`.
fn floor_to_u32(value: f64, limit: u32) -> u32 {
    if !value.is_finite() || value <= 0.0 || limit == 0 {
        return 0;
    }
    if value >= f64::from(limit) {
        return limit;
    }
    let mut edge = 0u32;
    let mut next = 1.0_f64;
    while next <= value && edge < limit {
        edge += 1;
        next += 1.0;
    }
    edge
}

/// Ceil of `value` clamped to `0..=limit`.
fn ceil_to_u32(value: f64, limit: u32) -> u32 {
    if !value.is_finite() || value <= 0.0 || limit == 0 {
        return 0;
    }
    if value >= f64::from(limit) {
        return limit;
    }
    let mut edge = 0u32;
    let mut step = 0.0_f64;
    while step < value && edge < limit {
        edge += 1;
        step += 1.0;
    }
    edge
}

fn write_pixel(bitmap: &mut CanvasBitmap, x: u32, y: u32, color: [u8; 4]) {
    let Ok(width) = usize::try_from(bitmap.width) else {
        return;
    };
    let Ok(x) = usize::try_from(x) else {
        return;
    };
    let Ok(y) = usize::try_from(y) else {
        return;
    };
    let Some(index) = y
        .checked_mul(width)
        .and_then(|row| row.checked_add(x))
        .and_then(|pixel| pixel.checked_mul(4))
    else {
        return;
    };
    let Some(slot) = bitmap.rgba.get_mut(index..index + 4) else {
        return;
    };
    slot.copy_from_slice(&color);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_rect_writes_srgb_bytes() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let canvas = document.create_element("canvas")?;
        document.fill_canvas_rect(
            canvas,
            CanvasFill {
                bitmap_width: 4,
                bitmap_height: 2,
                x: 0.0,
                y: 0.0,
                width: 4.0,
                height: 2.0,
                color: [0, 128, 0, 255],
            },
        )?;
        let bitmap = document.canvas_bitmap(canvas).ok_or(DomError::NotFound)?;
        assert_eq!(bitmap.width, 4);
        assert_eq!(bitmap.height, 2);
        assert_eq!(bitmap.rgba, [0, 128, 0, 255].repeat(8));
        document.clear_canvas(canvas)?;
        assert!(document.canvas_bitmap(canvas).is_none());
        Ok(())
    }
}
