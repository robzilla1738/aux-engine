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

/// Compositing operator used by Canvas 2D (`globalCompositeOperation`).
///
/// Spec: WHATWG HTML, Canvas 2D Context (`GlobalCompositeOperation`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CanvasBlendMode {
    /// Default Porter-Duff `source-over`.
    #[default]
    SourceOver,
    /// Additive `lighter` (`plus-lighter`).
    Lighter,
    /// `copy` (replaces destination).
    Copy,
    /// `destination-over`.
    DestinationOver,
    /// `source-atop`.
    SourceAtop,
    /// `destination-out`.
    DestinationOut,
}

/// Line cap style for stroked paths (`lineCap`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CanvasLineCap {
    /// Flat end at exact endpoint (`"butt"`).
    #[default]
    Butt,
    /// Semicircular end (`"round"`).
    Round,
    /// Half-width square extension (`"square"`).
    Square,
}

/// Line join style for stroked paths (`lineJoin`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CanvasLineJoin {
    /// Mitered corner (`"miter"`).
    #[default]
    Miter,
    /// Circular corner (`"round"`).
    Round,
    /// Beveled corner (`"bevel"`).
    Bevel,
}

/// One device-space path segment sent by `CanvasRenderingContext2D`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CanvasPathCommand {
    /// Start a new subpath.
    MoveTo { x: f64, y: f64 },
    /// Straight line segment.
    LineTo { x: f64, y: f64 },
    /// Quadratic Bezier segment.
    QuadTo { cx: f64, cy: f64, x: f64, y: f64 },
    /// Cubic Bezier segment.
    CubicTo {
        c1x: f64,
        c1y: f64,
        c2x: f64,
        c2y: f64,
        x: f64,
        y: f64,
    },
    /// Close the current subpath back to its start point.
    Close,
}

/// Stroke style parameters in transformed or user units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasStrokeStyle {
    /// Effective stroke width in bitmap pixels.
    pub width: f64,
    /// Cap style.
    pub cap: CanvasLineCap,
    /// Join style.
    pub join: CanvasLineJoin,
    /// Miter limit ratio.
    pub miter_limit: f64,
}

/// Parameters for filling or stroking a path on a canvas bitmap.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasPathPaint<'a> {
    /// Bitmap width in pixels.
    pub bitmap_width: u32,
    /// Bitmap height in pixels.
    pub bitmap_height: u32,
    /// Backing color space.
    pub color_space: CanvasColorSpace,
    /// Device-space path commands.
    pub commands: &'a [CanvasPathCommand],
    /// Straight RGBA8 color in `color_space`.
    pub color: [u8; 4],
    /// Context `globalAlpha` in `0.0..=1.0`.
    pub alpha: f64,
    /// Context `globalCompositeOperation`.
    pub blend: CanvasBlendMode,
    /// `true` for even-odd fill rule, `false` for non-zero winding.
    pub even_odd: bool,
}

/// Parameters for `CanvasRenderingContext2D.drawImage` from another `<canvas>`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasDrawImage {
    /// Destination bitmap width in pixels.
    pub dst_width: u32,
    /// Destination bitmap height in pixels.
    pub dst_height: u32,
    /// Destination backing color space.
    pub color_space: CanvasColorSpace,
    /// Expected source bitmap width in pixels.
    pub src_width: u32,
    /// Expected source bitmap height in pixels.
    pub src_height: u32,
    /// Source crop rectangle.
    pub sx: f64,
    /// Source crop rectangle y.
    pub sy: f64,
    /// Source crop rectangle width.
    pub sw: f64,
    /// Source crop rectangle height.
    pub sh: f64,
    /// Destination rectangle x in pre-CTM user space.
    pub dx: f64,
    /// Destination rectangle y in pre-CTM user space.
    pub dy: f64,
    /// Destination rectangle width in pre-CTM user space.
    pub dw: f64,
    /// Destination rectangle height in pre-CTM user space.
    pub dh: f64,
    /// Current 2D affine transform `[a, b, c, d, e, f]`.
    pub transform: [f64; 6],
    /// Context `globalAlpha` in `0.0..=1.0`.
    pub alpha: f64,
    /// Context `globalCompositeOperation`.
    pub blend: CanvasBlendMode,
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

    /// Monotonic revision bumped whenever any `<canvas>` bitmap in this
    /// document is created, drawn into, resized, or cleared.
    #[must_use]
    pub const fn canvas_revision(&self) -> u64 {
        self.canvas_revision
    }

    /// Monotonic revision for one `<canvas>` element's bitmap (`0` if untouched).
    #[must_use]
    pub fn canvas_slot_revision(&self, slot: NodeSlot) -> u64 {
        self.canvas_slot_revisions.get(&slot).copied().unwrap_or(0)
    }

    fn bump_canvas_revision(&mut self, slot: NodeSlot) {
        self.canvas_revision = self.canvas_revision.wrapping_add(1);
        let entry = self.canvas_slot_revisions.entry(slot).or_insert(0);
        *entry = entry.wrapping_add(1);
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
        if self.canvas_bitmaps.remove(&slot).is_some() {
            self.bump_canvas_revision(slot);
        }
        Ok(())
    }

    /// Fills a path described by `paint.commands` into `slot`'s bitmap.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `slot` is not an HTML `canvas`,
    /// or [`DomError::IndexSize`] when the bitmap exceeds [`MAX_BYTES`].
    pub fn fill_canvas_path(
        &mut self,
        slot: NodeSlot,
        paint: &CanvasPathPaint<'_>,
    ) -> Result<(), DomError> {
        self.require_canvas(slot)?;
        if paint.bitmap_width == 0 || paint.bitmap_height == 0 {
            if self.canvas_bitmaps.remove(&slot).is_some() {
                self.bump_canvas_revision(slot);
            }
            return Ok(());
        }
        ensure_bitmap(
            &mut self.canvas_bitmaps,
            slot,
            paint.bitmap_width,
            paint.bitmap_height,
            paint.color_space,
        )?;
        let Some(bitmap) = self.canvas_bitmaps.get_mut(&slot) else {
            return Ok(());
        };
        rasterize_fill_path(bitmap, paint);
        self.bump_canvas_revision(slot);
        Ok(())
    }

    /// Strokes a path described by `paint.commands` into `slot`'s bitmap.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `slot` is not an HTML `canvas`,
    /// or [`DomError::IndexSize`] when the bitmap exceeds [`MAX_BYTES`].
    pub fn stroke_canvas_path(
        &mut self,
        slot: NodeSlot,
        paint: &CanvasPathPaint<'_>,
        stroke: CanvasStrokeStyle,
    ) -> Result<(), DomError> {
        self.require_canvas(slot)?;
        if paint.bitmap_width == 0 || paint.bitmap_height == 0 {
            if self.canvas_bitmaps.remove(&slot).is_some() {
                self.bump_canvas_revision(slot);
            }
            return Ok(());
        }
        ensure_bitmap(
            &mut self.canvas_bitmaps,
            slot,
            paint.bitmap_width,
            paint.bitmap_height,
            paint.color_space,
        )?;
        let Some(bitmap) = self.canvas_bitmaps.get_mut(&slot) else {
            return Ok(());
        };
        rasterize_stroke_path(bitmap, paint, stroke);
        self.bump_canvas_revision(slot);
        Ok(())
    }

    /// Draws `src_slot`'s canvas bitmap into `dst_slot`'s canvas bitmap.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when either slot is not an HTML `canvas`,
    /// or [`DomError::IndexSize`] when the destination bitmap exceeds [`MAX_BYTES`].
    pub fn draw_canvas_from_canvas(
        &mut self,
        dst_slot: NodeSlot,
        src_slot: NodeSlot,
        draw: CanvasDrawImage,
    ) -> Result<(), DomError> {
        self.require_canvas(dst_slot)?;
        self.require_canvas(src_slot)?;
        if draw.dst_width == 0 || draw.dst_height == 0 {
            if self.canvas_bitmaps.remove(&dst_slot).is_some() {
                self.bump_canvas_revision(dst_slot);
            }
            return Ok(());
        }
        if draw.src_width == 0 || draw.src_height == 0 || draw.sw == 0.0 || draw.sh == 0.0 {
            return Ok(());
        }
        ensure_bitmap(
            &mut self.canvas_bitmaps,
            dst_slot,
            draw.dst_width,
            draw.dst_height,
            draw.color_space,
        )?;
        if dst_slot == src_slot {
            let Some(cloned) = self.canvas_bitmaps.get(&src_slot).cloned() else {
                return Ok(());
            };
            if let Some(dst) = self.canvas_bitmaps.get_mut(&dst_slot) {
                blit_canvas(dst, &cloned, draw);
            }
            self.bump_canvas_revision(dst_slot);
            return Ok(());
        }
        let has_matching_src = self
            .canvas_bitmaps
            .get(&src_slot)
            .is_some_and(|b| b.width == draw.src_width && b.height == draw.src_height);
        if has_matching_src {
            let Some(src) = self.canvas_bitmaps.remove(&src_slot) else {
                return Ok(());
            };
            if let Some(dst) = self.canvas_bitmaps.get_mut(&dst_slot) {
                blit_canvas(dst, &src, draw);
            }
            self.canvas_bitmaps.insert(src_slot, src);
            self.bump_canvas_revision(dst_slot);
        } else if draw.blend == CanvasBlendMode::Copy
            && let Some(dst) = self.canvas_bitmaps.get_mut(&dst_slot)
        {
            // Untouched source canvas is transparent black, which under `copy`
            // would still clear the destination region; avoid allocation otherwise.
            let empty = CanvasBitmap {
                width: draw.src_width,
                height: draw.src_height,
                color_space: draw.color_space,
                rgba: Vec::new(),
            };
            blit_canvas(dst, &empty, draw);
            self.bump_canvas_revision(dst_slot);
        }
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
            if self.canvas_bitmaps.remove(&slot).is_some() {
                self.bump_canvas_revision(slot);
            }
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
        self.bump_canvas_revision(slot);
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
            if self.canvas_bitmaps.remove(&slot).is_some() {
                self.bump_canvas_revision(slot);
            }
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
        self.bump_canvas_revision(slot);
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
    if x0 == 0 && y0 == 0 && x1 == bitmap.width && y1 == bitmap.height && color == [0, 0, 0, 0] {
        bitmap.rgba.fill(0);
        return;
    }
    let width = bitmap.width as usize;
    let x0_usize = x0 as usize;
    let x1_usize = x1 as usize;
    for py in y0..y1 {
        let row_start = ((py as usize) * width + x0_usize) * 4;
        let row_end = ((py as usize) * width + x1_usize) * 4;
        let Some(row) = bitmap.rgba.get_mut(row_start..row_end) else {
            continue;
        };
        if color == [0, 0, 0, 0] {
            row.fill(0);
        } else {
            for px in row.as_chunks_mut::<4>().0 {
                *px = color;
            }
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
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn floor_to_u32(value: f64, limit: u32) -> u32 {
    if !value.is_finite() || value <= 0.0 || limit == 0 {
        return 0;
    }
    if value >= f64::from(limit) {
        return limit;
    }
    (value.floor() as u32).min(limit)
}

/// Ceil of `value` clamped to `0..=limit`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn ceil_to_u32(value: f64, limit: u32) -> u32 {
    if !value.is_finite() || value <= 0.0 || limit == 0 {
        return 0;
    }
    if value >= f64::from(limit) {
        return limit;
    }
    (value.ceil() as u32).min(limit)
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

fn read_pixel_at(bitmap: &CanvasBitmap, x: u32, y: u32) -> [u8; 4] {
    let Ok(width) = usize::try_from(bitmap.width) else {
        return [0; 4];
    };
    let Ok(x) = usize::try_from(x) else {
        return [0; 4];
    };
    let Ok(y) = usize::try_from(y) else {
        return [0; 4];
    };
    let Some(index) = y
        .checked_mul(width)
        .and_then(|row| row.checked_add(x))
        .and_then(|pixel| pixel.checked_mul(4))
    else {
        return [0; 4];
    };
    let Some(slot) = bitmap.rgba.get(index..index + 4) else {
        return [0; 4];
    };
    [slot[0], slot[1], slot[2], slot[3]]
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn to_u8_unit(value: f64) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn composite_pixel(
    dst: [u8; 4],
    src: [u8; 4],
    alpha_scale: f64,
    blend: CanvasBlendMode,
) -> [u8; 4] {
    let clamped_alpha = alpha_scale.clamp(0.0, 1.0);
    if dst[3] == 0 {
        return match blend {
            CanvasBlendMode::Copy
            | CanvasBlendMode::SourceOver
            | CanvasBlendMode::Lighter
            | CanvasBlendMode::DestinationOver => {
                let sa = (f64::from(src[3]) / 255.0) * clamped_alpha;
                if sa <= 1e-6 {
                    [0, 0, 0, 0]
                } else {
                    [src[0], src[1], src[2], to_u8_unit(sa)]
                }
            }
            CanvasBlendMode::SourceAtop | CanvasBlendMode::DestinationOut => [0, 0, 0, 0],
        };
    }
    if blend == CanvasBlendMode::SourceOver && clamped_alpha >= 1.0 - 1e-6 && src[3] == 255 {
        return src;
    }
    let sa = (f64::from(src[3]) / 255.0) * clamped_alpha;
    let sr = (f64::from(src[0]) / 255.0) * sa;
    let sg = (f64::from(src[1]) / 255.0) * sa;
    let sb = (f64::from(src[2]) / 255.0) * sa;

    let da = f64::from(dst[3]) / 255.0;
    let dr = (f64::from(dst[0]) / 255.0) * da;
    let dg = (f64::from(dst[1]) / 255.0) * da;
    let db = (f64::from(dst[2]) / 255.0) * da;

    let (or, og, ob, oa) = match blend {
        CanvasBlendMode::Copy => (sr, sg, sb, sa),
        CanvasBlendMode::SourceOver => (
            sr + dr * (1.0 - sa),
            sg + dg * (1.0 - sa),
            sb + db * (1.0 - sa),
            sa + da * (1.0 - sa),
        ),
        CanvasBlendMode::Lighter => (
            (sr + dr).min(1.0),
            (sg + dg).min(1.0),
            (sb + db).min(1.0),
            (sa + da).min(1.0),
        ),
        CanvasBlendMode::DestinationOver => (
            dr + sr * (1.0 - da),
            dg + sg * (1.0 - da),
            db + sb * (1.0 - da),
            da + sa * (1.0 - da),
        ),
        CanvasBlendMode::SourceAtop => (
            sr * da + dr * (1.0 - sa),
            sg * da + dg * (1.0 - sa),
            sb * da + db * (1.0 - sa),
            da,
        ),
        CanvasBlendMode::DestinationOut => (
            dr * (1.0 - sa),
            dg * (1.0 - sa),
            db * (1.0 - sa),
            da * (1.0 - sa),
        ),
    };

    if oa <= 1e-6 {
        return [0, 0, 0, 0];
    }
    [
        to_u8_unit(or / oa),
        to_u8_unit(og / oa),
        to_u8_unit(ob / oa),
        to_u8_unit(oa),
    ]
}

fn push_quad_curve(
    current: &mut Vec<[f64; 2]>,
    total_points: &mut usize,
    max_points: usize,
    p0: [f64; 2],
    ctrl: [f64; 2],
    end: [f64; 2],
) {
    const STEPS: u32 = 8;
    for step in 1..=STEPS {
        if *total_points >= max_points {
            break;
        }
        let t = f64::from(step) / f64::from(STEPS);
        let u = 1.0 - t;
        let px = u * u * p0[0] + 2.0 * u * t * ctrl[0] + t * t * end[0];
        let py = u * u * p0[1] + 2.0 * u * t * ctrl[1] + t * t * end[1];
        current.push([px, py]);
        *total_points += 1;
    }
}

fn push_cubic_curve(
    current: &mut Vec<[f64; 2]>,
    total_points: &mut usize,
    max_points: usize,
    p0: [f64; 2],
    c1: [f64; 2],
    c2: [f64; 2],
    end: [f64; 2],
) {
    const STEPS: u32 = 12;
    for step in 1..=STEPS {
        if *total_points >= max_points {
            break;
        }
        let t = f64::from(step) / f64::from(STEPS);
        let u = 1.0 - t;
        let u2 = u * u;
        let t2 = t * t;
        let px = u2 * u * p0[0] + 3.0 * u2 * t * c1[0] + 3.0 * u * t2 * c2[0] + t2 * t * end[0];
        let py = u2 * u * p0[1] + 3.0 * u2 * t * c1[1] + 3.0 * u * t2 * c2[1] + t2 * t * end[1];
        current.push([px, py]);
        *total_points += 1;
    }
}

fn flatten_subpaths(commands: &[CanvasPathCommand], close_all: bool) -> Vec<Vec<[f64; 2]>> {
    const MAX_POINTS: usize = 65_536;
    let mut subpaths: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut current: Vec<[f64; 2]> = Vec::new();
    let mut total_points = 0usize;
    let mut pos = [0.0_f64, 0.0_f64];
    let mut start = [0.0_f64, 0.0_f64];

    for cmd in commands {
        if total_points >= MAX_POINTS {
            break;
        }
        match *cmd {
            CanvasPathCommand::MoveTo { x, y } => {
                if !current.is_empty() {
                    if close_all
                        && let Some(&first) = current.first()
                        && current.last() != Some(&first)
                    {
                        current.push(first);
                    }
                    subpaths.push(std::mem::take(&mut current));
                }
                if x.is_finite() && y.is_finite() {
                    pos = [x, y];
                    start = pos;
                    current.push(pos);
                    total_points += 1;
                }
            }
            CanvasPathCommand::LineTo { x, y } => {
                if x.is_finite() && y.is_finite() {
                    pos = [x, y];
                    current.push(pos);
                    total_points += 1;
                }
            }
            CanvasPathCommand::QuadTo { cx, cy, x, y } => {
                if [cx, cy, x, y].iter().all(|v| v.is_finite()) {
                    push_quad_curve(
                        &mut current,
                        &mut total_points,
                        MAX_POINTS,
                        pos,
                        [cx, cy],
                        [x, y],
                    );
                    pos = [x, y];
                }
            }
            CanvasPathCommand::CubicTo {
                c1x,
                c1y,
                c2x,
                c2y,
                x,
                y,
            } => {
                if [c1x, c1y, c2x, c2y, x, y].iter().all(|v| v.is_finite()) {
                    push_cubic_curve(
                        &mut current,
                        &mut total_points,
                        MAX_POINTS,
                        pos,
                        [c1x, c1y],
                        [c2x, c2y],
                        [x, y],
                    );
                    pos = [x, y];
                }
            }
            CanvasPathCommand::Close => {
                if !current.is_empty() {
                    if current.last() != Some(&start) {
                        current.push(start);
                        total_points += 1;
                    }
                    pos = start;
                }
            }
        }
    }
    if !current.is_empty() {
        if close_all
            && let Some(&first) = current.first()
            && current.last() != Some(&first)
        {
            current.push(first);
        }
        subpaths.push(current);
    }
    subpaths
}

fn rasterize_fill_path(bitmap: &mut CanvasBitmap, paint: &CanvasPathPaint<'_>) {
    let subpaths = flatten_subpaths(paint.commands, true);
    if subpaths.is_empty() {
        return;
    }
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for path in &subpaths {
        for &[x, y] in path {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    let x0 = floor_to_u32(min_x, bitmap.width);
    let y0 = floor_to_u32(min_y, bitmap.height);
    let x1 = ceil_to_u32(max_x, bitmap.width);
    let y1 = ceil_to_u32(max_y, bitmap.height);
    if x0 >= x1 || y0 >= y1 {
        return;
    }

    let mut crossings: Vec<(f64, i32)> = Vec::new();
    for py in y0..y1 {
        let sy = f64::from(py) + 0.5;
        crossings.clear();
        for path in &subpaths {
            for edge in path.windows(2) {
                let [ax, ay] = edge[0];
                let [bx, by] = edge[1];
                if (ay <= sy && by > sy) || (by <= sy && ay > sy) {
                    let t = (sy - ay) / (by - ay);
                    let x = ax + t * (bx - ax);
                    let dir = if by > ay { 1 } else { -1 };
                    crossings.push((x, dir));
                }
            }
        }
        if crossings.is_empty() {
            continue;
        }
        crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
        if paint.even_odd {
            for pair in crossings.as_chunks::<2>().0 {
                let sx0 = floor_to_u32(pair[0].0 + 0.5, bitmap.width).max(x0);
                let sx1 = ceil_to_u32(pair[1].0 - 0.5, bitmap.width).min(x1);
                for px in sx0..sx1 {
                    let dst = read_pixel_at(bitmap, px, py);
                    let out = composite_pixel(dst, paint.color, paint.alpha, paint.blend);
                    write_pixel(bitmap, px, py, out);
                }
            }
        } else {
            let mut winding = 0i32;
            let mut start_x = 0.0_f64;
            for &(cx, dir) in &crossings {
                let prev = winding;
                winding += dir;
                if prev == 0 && winding != 0 {
                    start_x = cx;
                } else if prev != 0 && winding == 0 {
                    let sx0 = floor_to_u32(start_x + 0.5, bitmap.width).max(x0);
                    let sx1 = ceil_to_u32(cx - 0.5, bitmap.width).min(x1);
                    for px in sx0..sx1 {
                        let dst = read_pixel_at(bitmap, px, py);
                        let out = composite_pixel(dst, paint.color, paint.alpha, paint.blend);
                        write_pixel(bitmap, px, py, out);
                    }
                }
            }
        }
    }
}

fn point_to_segment_distance(
    px: f64,
    py: f64,
    ax: f64,
    ay: f64,
    bx: f64,
    by: f64,
    round_caps: bool,
) -> Option<f64> {
    let dx = bx - ax;
    let dy = by - ay;
    let len2 = dx * dx + dy * dy;
    if len2 <= 1e-12 {
        return round_caps.then(|| ((px - ax).powi(2) + (py - ay).powi(2)).sqrt());
    }
    let t = ((px - ax) * dx + (py - ay) * dy) / len2;
    if !round_caps && !(0.0..=1.0).contains(&t) {
        return None;
    }
    let clamped = t.clamp(0.0, 1.0);
    let proj_x = ax + clamped * dx;
    let proj_y = ay + clamped * dy;
    Some(((px - proj_x).powi(2) + (py - proj_y).powi(2)).sqrt())
}

#[allow(clippy::too_many_arguments)]
fn accumulate_stroke_mask(
    mask: &mut [f64],
    mask_w: usize,
    bounds: [u32; 4],
    bitmap_w: u32,
    bitmap_h: u32,
    subpaths: &[Vec<[f64; 2]>],
    stroke: CanvasStrokeStyle,
) {
    let [x0, y0, x1, y1] = bounds;
    let half = (stroke.width * 0.5).max(0.5);
    let pad = half + 1.0;
    let round = stroke.cap == CanvasLineCap::Round || stroke.join == CanvasLineJoin::Round;

    for path in subpaths {
        let closed = path.len() >= 2 && path.first() == path.last();
        let last_seg = path.len().saturating_sub(2);
        for (idx, seg) in path.windows(2).enumerate() {
            let [mut ax, mut ay] = seg[0];
            let [mut bx, mut by] = seg[1];
            if stroke.cap == CanvasLineCap::Square && !closed {
                let dx = bx - ax;
                let dy = by - ay;
                let len = (dx * dx + dy * dy).sqrt();
                if len > 1e-9 {
                    let ux = (dx / len) * half;
                    let uy = (dy / len) * half;
                    if idx == 0 {
                        ax -= ux;
                        ay -= uy;
                    }
                    if idx == last_seg {
                        bx += ux;
                        by += uy;
                    }
                }
            }
            let sx0 = floor_to_u32(ax.min(bx) - pad, bitmap_w).max(x0);
            let sy0 = floor_to_u32(ay.min(by) - pad, bitmap_h).max(y0);
            let sx1 = ceil_to_u32(ax.max(bx) + pad, bitmap_w).min(x1);
            let sy1 = ceil_to_u32(ay.max(by) + pad, bitmap_h).min(y1);
            let seg_round = round || (idx > 0 && idx < last_seg);
            for py in sy0..sy1 {
                let cy = f64::from(py) + 0.5;
                let row = usize::try_from(py - y0).unwrap_or(0) * mask_w;
                for px in sx0..sx1 {
                    let cx = f64::from(px) + 0.5;
                    if let Some(dist) = point_to_segment_distance(cx, cy, ax, ay, bx, by, seg_round)
                    {
                        let cov = (half + 0.5 - dist).clamp(0.0, 1.0);
                        if cov > 0.0
                            && let Some(cell) =
                                mask.get_mut(row + usize::try_from(px - x0).unwrap_or(0))
                        {
                            *cell = cell.max(cov);
                        }
                    }
                }
            }
        }
    }
}

fn rasterize_stroke_path(
    bitmap: &mut CanvasBitmap,
    paint: &CanvasPathPaint<'_>,
    stroke: CanvasStrokeStyle,
) {
    if !stroke.width.is_finite() || stroke.width <= 0.0 {
        return;
    }
    let subpaths = flatten_subpaths(paint.commands, false);
    if subpaths.is_empty() {
        return;
    }
    let pad = (stroke.width * 0.5).max(0.5) + 1.0;
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for path in &subpaths {
        for &[x, y] in path {
            min_x = min_x.min(x - pad);
            min_y = min_y.min(y - pad);
            max_x = max_x.max(x + pad);
            max_y = max_y.max(y + pad);
        }
    }
    let x0 = floor_to_u32(min_x, bitmap.width);
    let y0 = floor_to_u32(min_y, bitmap.height);
    let x1 = ceil_to_u32(max_x, bitmap.width);
    let y1 = ceil_to_u32(max_y, bitmap.height);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let mask_w = usize::try_from(x1 - x0).unwrap_or(0);
    let mask_h = usize::try_from(y1 - y0).unwrap_or(0);
    let Some(mask_len) = mask_w.checked_mul(mask_h) else {
        return;
    };
    if mask_len == 0 || mask_len > MAX_BYTES / 4 {
        return;
    }
    let mut mask = vec![0.0_f64; mask_len];
    accumulate_stroke_mask(
        &mut mask,
        mask_w,
        [x0, y0, x1, y1],
        bitmap.width,
        bitmap.height,
        &subpaths,
        stroke,
    );

    for row in 0..mask_h {
        let Ok(py) = u32::try_from(row).map(|r| y0 + r) else {
            continue;
        };
        for col in 0..mask_w {
            let cov = mask[row * mask_w + col];
            if cov <= 0.0 {
                continue;
            }
            let Ok(px) = u32::try_from(col).map(|c| x0 + c) else {
                continue;
            };
            let dst = read_pixel_at(bitmap, px, py);
            let out = composite_pixel(dst, paint.color, paint.alpha * cov, paint.blend);
            write_pixel(bitmap, px, py, out);
        }
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn compute_unit_x_span(
    draw: CanvasDrawImage,
    x0: u32,
    x1: u32,
    recip_dst_w: f64,
    scale_x: f64,
    src_width: i64,
) -> Option<(usize, usize, usize)> {
    let offset_x = draw.transform[4];
    let mut start_dst_x = None;
    let mut end_dst_x = 0u32;
    let mut start_src_x = 0usize;
    for px in x0..x1 {
        let ux = f64::from(px) + 0.5 - offset_x;
        let rx = (ux - draw.dx) * recip_dst_w;
        if !(0.0..1.0).contains(&rx) {
            continue;
        }
        let ix = (draw.sx + (ux - draw.dx) * scale_x).floor() as i64;
        if ix < 0 || ix >= src_width {
            continue;
        }
        if start_dst_x.is_none() {
            start_dst_x = Some(px);
            start_src_x = ix as usize;
        }
        end_dst_x = px + 1;
    }
    start_dst_x.map(|start| (start as usize, end_dst_x as usize, start_src_x))
}

fn blit_unit_stride_row(
    dst_slice: &mut [u8],
    src_slice: &[u8],
    alpha: f64,
    blend: CanvasBlendMode,
    opaque_source_over: bool,
    empty_dst_scales_alpha: bool,
) {
    let clamped_alpha = alpha.clamp(0.0, 1.0);
    for (dst_px, &spx) in dst_slice
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(src_slice.as_chunks::<4>().0.iter())
    {
        if spx[3] == 0 {
            continue;
        }
        if opaque_source_over && spx[3] == 255 {
            *dst_px = spx;
            continue;
        }
        if dst_px[3] == 0 && empty_dst_scales_alpha {
            let sa = (f64::from(spx[3]) / 255.0) * clamped_alpha;
            if sa > 1e-6 {
                *dst_px = [spx[0], spx[1], spx[2], to_u8_unit(sa)];
            }
            continue;
        }
        *dst_px = composite_pixel(*dst_px, spx, alpha, blend);
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_arguments
)]
fn blit_scaled_axis_aligned_row(
    dst_row: &mut [u8],
    src_row: &[u8],
    draw: CanvasDrawImage,
    x0: u32,
    x1: u32,
    inv_a: f64,
    recip_dst_w: f64,
    scale_x: f64,
    src_width: i64,
    copy_op: bool,
    opaque_source_over: bool,
) {
    let offset_x = draw.transform[4];
    for px in x0..x1 {
        let ux = inv_a * (f64::from(px) + 0.5 - offset_x);
        if !(0.0..1.0).contains(&((ux - draw.dx) * recip_dst_w)) {
            continue;
        }
        let ix = (draw.sx + (ux - draw.dx) * scale_x).floor() as i64;
        let spx = if ix < 0 || ix >= src_width {
            [0, 0, 0, 0]
        } else {
            src_row
                .get((ix as usize) * 4..(ix as usize) * 4 + 4)
                .map_or([0, 0, 0, 0], |s| [s[0], s[1], s[2], s[3]])
        };
        if spx[3] == 0 && !copy_op {
            continue;
        }
        let didx = (px as usize) * 4;
        let Some(dst_px) = dst_row.get_mut(didx..didx + 4) else {
            continue;
        };
        if opaque_source_over && spx[3] == 255 {
            dst_px.copy_from_slice(&spx);
            continue;
        }
        let out = composite_pixel(
            [dst_px[0], dst_px[1], dst_px[2], dst_px[3]],
            spx,
            draw.alpha,
            draw.blend,
        );
        dst_px.copy_from_slice(&out);
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn blit_canvas_axis_aligned(
    dst: &mut CanvasBitmap,
    src: &CanvasBitmap,
    draw: CanvasDrawImage,
    bounds: [u32; 4],
) {
    let [x0, y0, x1, y1] = bounds;
    let [m0, _, _, m3, offset_x, offset_y] = draw.transform;
    let inv_a = 1.0 / m0;
    let inv_d = 1.0 / m3;
    let recip_dst_w = 1.0 / draw.dw;
    let recip_dst_h = 1.0 / draw.dh;
    let scale_x = draw.sw * recip_dst_w;
    let scale_y = draw.sh * recip_dst_h;
    let src_w_usize = src.width as usize;
    let dst_w_usize = dst.width as usize;
    let src_width = i64::from(src.width);
    let src_height = i64::from(src.height);
    let copy_op = draw.blend == CanvasBlendMode::Copy;
    let opaque_source_over = draw.blend == CanvasBlendMode::SourceOver && draw.alpha >= 1.0 - 1e-6;
    let empty_dst_scales_alpha = matches!(
        draw.blend,
        CanvasBlendMode::Copy
            | CanvasBlendMode::SourceOver
            | CanvasBlendMode::Lighter
            | CanvasBlendMode::DestinationOver
    );
    let unit_x_span = if (inv_a * scale_x - 1.0).abs() <= 1e-12
        && (m0 - 1.0).abs() <= 1e-12
        && !copy_op
        && draw.sw > 0.0
    {
        compute_unit_x_span(draw, x0, x1, recip_dst_w, scale_x, src_width)
    } else {
        None
    };

    for py in y0..y1 {
        let uy = inv_d * (f64::from(py) + 0.5 - offset_y);
        let ry = (uy - draw.dy) * recip_dst_h;
        if !(0.0..1.0).contains(&ry) {
            continue;
        }
        let iy = (draw.sy + (uy - draw.dy) * scale_y).floor() as i64;
        let dst_row_start = (py as usize) * dst_w_usize * 4;
        if iy < 0 || iy >= src_height {
            if !copy_op {
                continue;
            }
            for px in x0..x1 {
                let ux = inv_a * (f64::from(px) + 0.5 - offset_x);
                if (0.0..1.0).contains(&((ux - draw.dx) * recip_dst_w))
                    && let Some(dst_px) = dst.rgba.get_mut(
                        dst_row_start + (px as usize) * 4..dst_row_start + (px as usize) * 4 + 4,
                    )
                {
                    dst_px.copy_from_slice(&[0, 0, 0, 0]);
                }
            }
            continue;
        }
        let src_row_start = (iy as usize) * src_w_usize * 4;
        let Some(src_row) = src.rgba.get(src_row_start..src_row_start + src_w_usize * 4) else {
            continue;
        };
        if let Some((px_start, px_end, ix_start)) = unit_x_span {
            let count = px_end.saturating_sub(px_start);
            if let (Some(dst_slice), Some(src_slice)) = (
                dst.rgba
                    .get_mut(dst_row_start + px_start * 4..dst_row_start + (px_start + count) * 4),
                src_row.get(ix_start * 4..(ix_start + count) * 4),
            ) {
                blit_unit_stride_row(
                    dst_slice,
                    src_slice,
                    draw.alpha,
                    draw.blend,
                    opaque_source_over,
                    empty_dst_scales_alpha,
                );
            }
            continue;
        }
        if let Some(dst_row) = dst
            .rgba
            .get_mut(dst_row_start..dst_row_start + dst_w_usize * 4)
        {
            blit_scaled_axis_aligned_row(
                dst_row,
                src_row,
                draw,
                x0,
                x1,
                inv_a,
                recip_dst_w,
                scale_x,
                src_width,
                copy_op,
                opaque_source_over,
            );
        }
    }
}

fn blit_dst_bounds(dst: &CanvasBitmap, draw: CanvasDrawImage) -> Option<[u32; 4]> {
    let [m0, m1, m2, m3, offset_x, offset_y] = draw.transform;
    let corners = [
        [draw.dx, draw.dy],
        [draw.dx + draw.dw, draw.dy],
        [draw.dx, draw.dy + draw.dh],
        [draw.dx + draw.dw, draw.dy + draw.dh],
    ];
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for [ux, uy] in corners {
        let tx = m0 * ux + m2 * uy + offset_x;
        let ty = m1 * ux + m3 * uy + offset_y;
        min_x = min_x.min(tx);
        min_y = min_y.min(ty);
        max_x = max_x.max(tx);
        max_y = max_y.max(ty);
    }
    let x0 = floor_to_u32(min_x, dst.width);
    let y0 = floor_to_u32(min_y, dst.height);
    let x1 = ceil_to_u32(max_x, dst.width);
    let y1 = ceil_to_u32(max_y, dst.height);
    (x0 < x1 && y0 < y1).then_some([x0, y0, x1, y1])
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn blit_canvas(dst: &mut CanvasBitmap, src: &CanvasBitmap, draw: CanvasDrawImage) {
    let [m0, m1, m2, m3, _, _] = draw.transform;
    let det = m0 * m3 - m1 * m2;
    if det.abs() <= 1e-12 {
        return;
    }
    let Some(bounds) = blit_dst_bounds(dst, draw) else {
        return;
    };
    if !src.rgba.is_empty()
        && m1 == 0.0
        && m2 == 0.0
        && m0 > 0.0
        && m3 > 0.0
        && draw.dw > 0.0
        && draw.dh > 0.0
    {
        blit_canvas_axis_aligned(dst, src, draw, bounds);
        return;
    }
    blit_canvas_general(dst, src, draw, bounds, det);
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn blit_canvas_general(
    dst: &mut CanvasBitmap,
    src: &CanvasBitmap,
    draw: CanvasDrawImage,
    bounds: [u32; 4],
    det: f64,
) {
    let [m0, m1, m2, m3, offset_x, offset_y] = draw.transform;
    let [x0, y0, x1, y1] = bounds;
    let empty_src = src.rgba.is_empty();
    let inv = 1.0 / det;
    let inv_a = m3 * inv;
    let inv_b = -m1 * inv;
    let inv_c = -m2 * inv;
    let inv_d = m0 * inv;
    let src_w_usize = src.width as usize;
    let dst_w_usize = dst.width as usize;
    let src_width = i64::from(src.width);
    let src_height = i64::from(src.height);
    let recip_dst_w = 1.0 / draw.dw;
    let recip_dst_h = 1.0 / draw.dh;
    let scale_x = draw.sw * recip_dst_w;
    let scale_y = draw.sh * recip_dst_h;
    let copy_op = draw.blend == CanvasBlendMode::Copy;
    let opaque_source_over = draw.blend == CanvasBlendMode::SourceOver && draw.alpha >= 1.0 - 1e-6;

    for py in y0..y1 {
        let rel_y = f64::from(py) + 0.5 - offset_y;
        let dst_row_start = (py as usize) * dst_w_usize * 4;
        for px in x0..x1 {
            let rel_x = f64::from(px) + 0.5 - offset_x;
            let ux = inv_a * rel_x + inv_c * rel_y;
            let uy = inv_b * rel_x + inv_d * rel_y;
            let rx = (ux - draw.dx) * recip_dst_w;
            let ry = (uy - draw.dy) * recip_dst_h;
            if !(0.0..1.0).contains(&rx) || !(0.0..1.0).contains(&ry) {
                continue;
            }
            let spx = if empty_src {
                [0, 0, 0, 0]
            } else {
                let fx = draw.sx + (ux - draw.dx) * scale_x;
                let fy = draw.sy + (uy - draw.dy) * scale_y;
                let ix = fx.floor() as i64;
                let iy = fy.floor() as i64;
                if ix < 0 || ix >= src_width || iy < 0 || iy >= src_height {
                    [0, 0, 0, 0]
                } else {
                    let sidx = ((iy as usize) * src_w_usize + (ix as usize)) * 4;
                    if let Some(s) = src.rgba.get(sidx..sidx + 4) {
                        [s[0], s[1], s[2], s[3]]
                    } else {
                        [0, 0, 0, 0]
                    }
                }
            };
            if spx[3] == 0 && !copy_op {
                continue;
            }
            let didx = dst_row_start + (px as usize) * 4;
            let Some(dst_px) = dst.rgba.get_mut(didx..didx + 4) else {
                continue;
            };
            if opaque_source_over && spx[3] == 255 {
                dst_px.copy_from_slice(&spx);
                continue;
            }
            let dpx = [dst_px[0], dst_px[1], dst_px[2], dst_px[3]];
            let out = composite_pixel(dpx, spx, draw.alpha, draw.blend);
            dst_px.copy_from_slice(&out);
        }
    }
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

    #[test]
    fn path_fill_and_stroke_render_pixels() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let canvas = document.create_element("canvas")?;
        let rect_cmds = [
            CanvasPathCommand::MoveTo { x: 1.0, y: 1.0 },
            CanvasPathCommand::LineTo { x: 4.0, y: 1.0 },
            CanvasPathCommand::LineTo { x: 4.0, y: 4.0 },
            CanvasPathCommand::LineTo { x: 1.0, y: 4.0 },
            CanvasPathCommand::Close,
        ];
        document.fill_canvas_path(
            canvas,
            &CanvasPathPaint {
                bitmap_width: 8,
                bitmap_height: 8,
                color_space: CanvasColorSpace::Srgb,
                commands: &rect_cmds,
                color: [200, 10, 20, 255],
                alpha: 1.0,
                blend: CanvasBlendMode::SourceOver,
                even_odd: false,
            },
        )?;
        let (_, center) = document.read_canvas_pixels(canvas, 8, 8, 2, 2, 1, 1)?;
        assert_eq!(center, [200, 10, 20, 255]);

        let stroke_cmds = [
            CanvasPathCommand::MoveTo { x: 1.0, y: 6.0 },
            CanvasPathCommand::LineTo { x: 7.0, y: 6.0 },
        ];
        document.stroke_canvas_path(
            canvas,
            &CanvasPathPaint {
                bitmap_width: 8,
                bitmap_height: 8,
                color_space: CanvasColorSpace::Srgb,
                commands: &stroke_cmds,
                color: [0, 255, 0, 255],
                alpha: 1.0,
                blend: CanvasBlendMode::SourceOver,
                even_odd: false,
            },
            CanvasStrokeStyle {
                width: 2.0,
                cap: CanvasLineCap::Round,
                join: CanvasLineJoin::Round,
                miter_limit: 10.0,
            },
        )?;
        let (_, line_px) = document.read_canvas_pixels(canvas, 8, 8, 4, 6, 1, 1)?;
        assert!(line_px[1] > 200 && line_px[3] > 200);
        Ok(())
    }

    #[test]
    fn canvas_blit_renders_cross_and_self_transforms() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let src = document.create_element("canvas")?;
        let dst = document.create_element("canvas")?;
        document.fill_canvas_rect(
            src,
            CanvasFill {
                bitmap_width: 8,
                bitmap_height: 8,
                color_space: CanvasColorSpace::Srgb,
                x: 1.0,
                y: 1.0,
                width: 3.0,
                height: 3.0,
                color: [200, 10, 20, 255],
            },
        )?;
        document.draw_canvas_from_canvas(
            dst,
            src,
            CanvasDrawImage {
                dst_width: 8,
                dst_height: 8,
                color_space: CanvasColorSpace::Srgb,
                src_width: 8,
                src_height: 8,
                sx: 1.0,
                sy: 1.0,
                sw: 3.0,
                sh: 3.0,
                dx: 0.0,
                dy: 0.0,
                dw: 3.0,
                dh: 3.0,
                transform: [1.0, 0.0, 0.0, 1.0, 2.0, 2.0],
                alpha: 1.0,
                blend: CanvasBlendMode::SourceOver,
            },
        )?;
        let (_, blitted) = document.read_canvas_pixels(dst, 8, 8, 3, 3, 1, 1)?;
        assert_eq!(blitted, [200, 10, 20, 255]);

        // Self-blit must safely snapshot source without corrupting destination.
        document.draw_canvas_from_canvas(
            dst,
            dst,
            CanvasDrawImage {
                dst_width: 8,
                dst_height: 8,
                color_space: CanvasColorSpace::Srgb,
                src_width: 8,
                src_height: 8,
                sx: 2.0,
                sy: 2.0,
                sw: 3.0,
                sh: 3.0,
                dx: 4.0,
                dy: 4.0,
                dw: 3.0,
                dh: 3.0,
                transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                alpha: 1.0,
                blend: CanvasBlendMode::Lighter,
            },
        )?;
        let (_, overlap_px) = document.read_canvas_pixels(dst, 8, 8, 4, 4, 1, 1)?;
        assert_eq!(overlap_px, [255, 20, 40, 255]);
        let (_, shifted_px) = document.read_canvas_pixels(dst, 8, 8, 5, 5, 1, 1)?;
        assert_eq!(shifted_px, [200, 10, 20, 255]);
        Ok(())
    }

    #[test]
    fn canvas_revision_tracks_per_slot_mutations() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let a = document.create_element("canvas")?;
        let b = document.create_element("canvas")?;
        assert_eq!(document.canvas_revision(), 0);
        assert_eq!(document.canvas_slot_revision(a), 0);
        assert_eq!(document.canvas_slot_revision(b), 0);

        document.fill_canvas_rect(
            a,
            CanvasFill {
                bitmap_width: 4,
                bitmap_height: 4,
                color_space: CanvasColorSpace::Srgb,
                x: 0.0,
                y: 0.0,
                width: 4.0,
                height: 4.0,
                color: [10, 20, 30, 255],
            },
        )?;
        assert_eq!(document.canvas_revision(), 1);
        assert_eq!(document.canvas_slot_revision(a), 1);
        assert_eq!(document.canvas_slot_revision(b), 0);

        document.draw_canvas_from_canvas(
            b,
            a,
            CanvasDrawImage {
                dst_width: 4,
                dst_height: 4,
                color_space: CanvasColorSpace::Srgb,
                src_width: 4,
                src_height: 4,
                sx: 0.0,
                sy: 0.0,
                sw: 4.0,
                sh: 4.0,
                dx: 0.0,
                dy: 0.0,
                dw: 4.0,
                dh: 4.0,
                transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                alpha: 0.5,
                blend: CanvasBlendMode::Lighter,
            },
        )?;
        assert_eq!(document.canvas_revision(), 2);
        assert_eq!(document.canvas_slot_revision(a), 1);
        assert_eq!(document.canvas_slot_revision(b), 1);

        document.clear_canvas(a)?;
        assert_eq!(document.canvas_revision(), 3);
        assert_eq!(document.canvas_slot_revision(a), 2);
        // Clearing an already-absent canvas is a no-op.
        document.clear_canvas(a)?;
        assert_eq!(document.canvas_revision(), 3);
        Ok(())
    }

    #[test]
    fn axis_aligned_blit_matches_exact_compositing_across_blends() {
        let mut src = CanvasBitmap {
            width: 6,
            height: 6,
            color_space: CanvasColorSpace::Srgb,
            rgba: vec![0; 6 * 6 * 4],
        };
        for y in 0..6u8 {
            for x in 0..6u8 {
                let c = if (x + y).is_multiple_of(3) {
                    [0, 0, 0, 0]
                } else {
                    [
                        x * 40,
                        y * 35,
                        (x + y) * 20,
                        if (x + y).is_multiple_of(2) { 255 } else { 140 },
                    ]
                };
                write_pixel(&mut src, u32::from(x), u32::from(y), c);
            }
        }
        for (blend, alpha, scale, seed_dst) in [
            (CanvasBlendMode::SourceOver, 1.0, 1.0, false),
            (CanvasBlendMode::SourceOver, 0.65, 1.0, false),
            (CanvasBlendMode::Lighter, 0.75, 1.0, false),
            (CanvasBlendMode::Lighter, 0.75, 1.0, true),
            (CanvasBlendMode::Copy, 0.5, 1.0, true),
            (CanvasBlendMode::SourceOver, 0.8, 1.5, true),
            (CanvasBlendMode::SourceOver, 0.8, 1.375, true),
        ] {
            let mut fast = CanvasBitmap {
                width: 10,
                height: 10,
                color_space: CanvasColorSpace::Srgb,
                rgba: vec![0; 10 * 10 * 4],
            };
            if seed_dst {
                paint_rect(&mut fast, 0.0, 0.0, 10.0, 10.0, [40, 80, 120, 180]);
            }
            let mut reference = fast.clone();
            let draw = CanvasDrawImage {
                dst_width: 10,
                dst_height: 10,
                color_space: CanvasColorSpace::Srgb,
                src_width: 6,
                src_height: 6,
                sx: 1.0,
                sy: 1.0,
                sw: 4.0,
                sh: 4.0,
                dx: 2.0,
                dy: 2.0,
                dw: 4.0 * scale,
                dh: 4.0 * scale,
                transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                alpha,
                blend,
            };
            blit_canvas(&mut fast, &src, draw);
            let Some(bounds) = blit_dst_bounds(&reference, draw) else {
                unreachable!("non-empty test draw bounds");
            };
            blit_canvas_general(&mut reference, &src, draw, bounds, 1.0);
            assert_eq!(
                fast.rgba, reference.rgba,
                "mismatch for blend={blend:?} alpha={alpha} scale={scale} seed_dst={seed_dst}"
            );
        }
    }
}
