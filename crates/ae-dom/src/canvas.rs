//! HTML canvas bitmap backing store (`srgb` and `display-p3`).
//!
//! Spec: WHATWG HTML, the `canvas` element. The bitmap is the intrinsic size
//! given by the `width` and `height` content attributes (300 by 150 when those
//! attributes are missing). `fillRect`, `clearRect`, and `putImageData` write
//! straight RGBA8 bytes in the context's color space (`srgb` or `display-p3`)
//! into that bitmap, while `getImageData` reads them back. Setting either
//! dimension attribute drops the bitmap so the next paint is transparent again.

use std::collections::HashMap;

use ae_base::NodeSlot;
use ae_html::Namespace;

use crate::{Document, DomError};

/// Largest bitmap edge this host will allocate.
const MAX_EDGE: u32 = 4096;
/// Largest bitmap, in bytes. Matches the PNG decoder's image cap.
const MAX_BYTES: usize = 16 * 1024 * 1024;

/// Canvas 2D backing store color space (`PredefinedColorSpace`).
///
/// Spec: WHATWG HTML, `PredefinedColorSpace` (`"srgb"` | `"display-p3"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CanvasColorSpace {
    /// Standard sRGB backing buffer (`"srgb"`).
    #[default]
    Srgb,
    /// Display P3 backing buffer (`"display-p3"`).
    DisplayP3,
}

impl CanvasColorSpace {
    /// Canonical `WebIDL` `PredefinedColorSpace` string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Srgb => "srgb",
            Self::DisplayP3 => "display-p3",
        }
    }

    /// Parses a `WebIDL` `PredefinedColorSpace` enum value.
    #[must_use]
    pub fn from_idl(name: &str) -> Option<Self> {
        match name {
            "srgb" => Some(Self::Srgb),
            "display-p3" => Some(Self::DisplayP3),
            _ => None,
        }
    }
}

/// Straight RGBA8 canvas bitmap in [`CanvasColorSpace`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanvasBitmap {
    /// Bitmap width in pixels.
    pub width: u32,
    /// Bitmap height in pixels.
    pub height: u32,
    /// Backing store color space (`srgb` or `display-p3`).
    pub color_space: CanvasColorSpace,
    /// Row-major straight RGBA8, `width * height * 4` bytes.
    pub rgba: Vec<u8>,
}

/// One `fillRect` or `clearRect` against a canvas bitmap.
///
/// Spec: WHATWG HTML, `CanvasRenderingContext2D.fillRect` / `clearRect`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasFill {
    /// Bitmap width the context is using.
    pub bitmap_width: u32,
    /// Bitmap height the context is using.
    pub bitmap_height: u32,
    /// Context backing color space.
    pub color_space: CanvasColorSpace,
    /// Rectangle origin x.
    pub x: f64,
    /// Rectangle origin y.
    pub y: f64,
    /// Rectangle width. Negative values flip the rectangle.
    pub width: f64,
    /// Rectangle height. Negative values flip the rectangle.
    pub height: f64,
    /// Straight RGBA8 source color in `color_space` (`[0, 0, 0, 0]` for `clearRect`).
    pub color: [u8; 4],
}

/// Parameters for `CanvasRenderingContext2D.putImageData`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanvasPutPixels<'a> {
    /// Bitmap width the context is using.
    pub bitmap_width: u32,
    /// Bitmap height the context is using.
    pub bitmap_height: u32,
    /// Context backing color space.
    pub color_space: CanvasColorSpace,
    /// Destination x offset in canvas pixels.
    pub dx: i64,
    /// Destination y offset in canvas pixels.
    pub dy: i64,
    /// Source `ImageData` width in pixels.
    pub width: u32,
    /// Source `ImageData` height in pixels.
    pub height: u32,
    /// Row-major RGBA8 pixels already converted to `color_space`.
    pub rgba: &'a [u8],
}

#[allow(clippy::similar_names, clippy::too_many_arguments)]
impl Document {
    /// The canvas bitmap for `slot`, if one has been initialized.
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
            fill.color_space,
        )?;
        if let Some(bitmap) = self.canvas_bitmaps.get_mut(&slot) {
            paint_rect(bitmap, fill.x, fill.y, fill.width, fill.height, fill.color);
        }
        Ok(())
    }

    /// Reads an `sw` by `sh` rectangle at `(sx, sy)` from `slot`'s canvas bitmap.
    ///
    /// Pixels outside the canvas bounds (or on an untouched canvas) read back as
    /// transparent black `[0, 0, 0, 0]` per WHATWG HTML `getImageData`.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `slot` is not an HTML `canvas`,
    /// or [`DomError::IndexSize`] when `sw * sh * 4` exceeds [`MAX_BYTES`].
    pub fn read_canvas_pixels(
        &self,
        slot: NodeSlot,
        bitmap_width: u32,
        bitmap_height: u32,
        sx: i64,
        sy: i64,
        sw: u32,
        sh: u32,
    ) -> Result<(Option<CanvasColorSpace>, Vec<u8>), DomError> {
        self.require_canvas(slot)?;
        let out_bytes = byte_len(sw, sh)?;
        let mut out = vec![0u8; out_bytes];
        let Some(bitmap) = self
            .canvas_bitmaps
            .get(&slot)
            .filter(|b| b.width == bitmap_width && b.height == bitmap_height)
        else {
            return Ok((None, out));
        };
        let bw = i64::from(bitmap.width);
        let bh = i64::from(bitmap.height);
        let Ok(stride) = usize::try_from(bitmap.width) else {
            return Ok((Some(bitmap.color_space), out));
        };
        let Ok(out_stride) = usize::try_from(sw) else {
            return Ok((Some(bitmap.color_space), out));
        };
        for dy in 0..sh {
            let py = sy.saturating_add(i64::from(dy));
            if py < 0 || py >= bh {
                continue;
            }
            let Ok(py_usize) = usize::try_from(py) else {
                continue;
            };
            let Ok(dy_usize) = usize::try_from(dy) else {
                continue;
            };
            for dx in 0..sw {
                let px = sx.saturating_add(i64::from(dx));
                if px < 0 || px >= bw {
                    continue;
                }
                let Ok(px_usize) = usize::try_from(px) else {
                    continue;
                };
                let Ok(dx_usize) = usize::try_from(dx) else {
                    continue;
                };
                let Some(src_idx) = py_usize
                    .checked_mul(stride)
                    .and_then(|r| r.checked_add(px_usize))
                    .and_then(|p| p.checked_mul(4))
                else {
                    continue;
                };
                let Some(dst_idx) = dy_usize
                    .checked_mul(out_stride)
                    .and_then(|r| r.checked_add(dx_usize))
                    .and_then(|p| p.checked_mul(4))
                else {
                    continue;
                };
                if let (Some(src), Some(dst)) = (
                    bitmap.rgba.get(src_idx..src_idx + 4),
                    out.get_mut(dst_idx..dst_idx + 4),
                ) {
                    dst.copy_from_slice(src);
                }
            }
        }
        Ok((Some(bitmap.color_space), out))
    }

    /// Writes `put.rgba` into `slot`'s canvas bitmap at `(put.dx, put.dy)`.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `slot` is not an HTML `canvas`,
    /// or [`DomError::IndexSize`] when the bitmap exceeds [`MAX_BYTES`].
    pub fn put_canvas_pixels(
        &mut self,
        slot: NodeSlot,
        put: CanvasPutPixels<'_>,
    ) -> Result<(), DomError> {
        self.require_canvas(slot)?;
        if put.bitmap_width == 0 || put.bitmap_height == 0 {
            self.canvas_bitmaps.remove(&slot);
            return Ok(());
        }
        ensure_bitmap(
            &mut self.canvas_bitmaps,
            slot,
            put.bitmap_width,
            put.bitmap_height,
            put.color_space,
        )?;
        let Some(bitmap) = self.canvas_bitmaps.get_mut(&slot) else {
            return Ok(());
        };
        let bw = i64::from(bitmap.width);
        let bh = i64::from(bitmap.height);
        let Ok(src_stride) = usize::try_from(put.width) else {
            return Ok(());
        };
        for sy in 0..put.height {
            let py = put.dy.saturating_add(i64::from(sy));
            if py < 0 || py >= bh {
                continue;
            }
            let Ok(py_u32) = u32::try_from(py) else {
                continue;
            };
            let Ok(sy_usize) = usize::try_from(sy) else {
                continue;
            };
            for sx in 0..put.width {
                let px = put.dx.saturating_add(i64::from(sx));
                if px < 0 || px >= bw {
                    continue;
                }
                let Ok(px_u32) = u32::try_from(px) else {
                    continue;
                };
                let Ok(sx_usize) = usize::try_from(sx) else {
                    continue;
                };
                let Some(src_idx) = sy_usize
                    .checked_mul(src_stride)
                    .and_then(|r| r.checked_add(sx_usize))
                    .and_then(|p| p.checked_mul(4))
                else {
                    continue;
                };
                if let Some(pixel) = put.rgba.get(src_idx..src_idx + 4) {
                    write_pixel(
                        bitmap,
                        px_u32,
                        py_u32,
                        [pixel[0], pixel[1], pixel[2], pixel[3]],
                    );
                }
            }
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
    color_space: CanvasColorSpace,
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
            color_space,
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
    fn fill_and_read_rect_roundtrips_pixels() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let canvas = document.create_element("canvas")?;
        document.fill_canvas_rect(
            canvas,
            CanvasFill {
                bitmap_width: 4,
                bitmap_height: 2,
                color_space: CanvasColorSpace::DisplayP3,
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
        assert_eq!(bitmap.color_space, CanvasColorSpace::DisplayP3);
        assert_eq!(bitmap.rgba, [0, 128, 0, 255].repeat(8));
        let (space, read) = document.read_canvas_pixels(canvas, 4, 2, 1, 0, 1, 1)?;
        assert_eq!(space, Some(CanvasColorSpace::DisplayP3));
        assert_eq!(read, [0, 128, 0, 255]);
        document.clear_canvas(canvas)?;
        assert!(document.canvas_bitmap(canvas).is_none());
        Ok(())
    }
}
