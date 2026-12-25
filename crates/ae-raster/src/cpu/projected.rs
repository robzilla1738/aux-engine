//! Images lying on a plane seen in perspective, sampled from their shared
//! source as each region of the scene is drawn.
//!
//! Spec: CSS Transforms 2 §10.

use std::collections::HashMap;

use super::SrgbBlender;
use super::image::blend_image_pixel;
use super::layer::{LayerSurface, PixelBounds};
use crate::RasterError;
use crate::geometry::{Point, Rect, exact_u32_to_f32};
use crate::scene::{DisplayCommand, Image, Projection};

impl Projection {
    /// The plane point the device position `at` shows, if the plane is painted
    /// there.
    fn plane_point(&self, at: Point) -> Option<Point> {
        let h = self.to_plane.map(f64::from);
        let (x, y) = (f64::from(at.x), f64::from(at.y));
        let w = h[6] * x + h[7] * y + h[8];
        if !w.is_finite() || w.abs() <= 1.0e-9 {
            return None;
        }
        #[allow(clippy::cast_possible_truncation)]
        let local = Point {
            x: ((h[0] * x + h[1] * y + h[2]) / w) as f32,
            y: ((h[3] * x + h[4] * y + h[5]) / w) as f32,
        };
        // The mirror image of the plane behind the viewer never shows.
        let depth = self.depth[0] * local.x + self.depth[1] * local.y + self.depth[2];
        (self.area.contains(local) && depth > 0.0).then_some(local)
    }

    /// The device `x` positions on the row at `y` that the plane covers, as far
    /// as its edges can be solved for.
    fn row_interval(&self, y: f64) -> Option<(f64, f64)> {
        let matrix = self.to_plane.map(f64::from);
        // Along the row each homogeneous coordinate is linear in `x`.
        let [across, down, scale] =
            [0, 3, 6].map(|row| (matrix[row], matrix[row + 1] * y + matrix[row + 2]));
        let area = [self.area.x0, self.area.x1, self.area.y0, self.area.y1].map(f64::from);
        // Each bound holds where `slope x + offset` is not negative.
        let bounds = [
            scale,
            (across.0 - area[0] * scale.0, across.1 - area[0] * scale.1),
            (area[1] * scale.0 - across.0, area[1] * scale.1 - across.1),
            (down.0 - area[2] * scale.0, down.1 - area[2] * scale.1),
            (area[3] * scale.0 - down.0, area[3] * scale.1 - down.1),
        ];
        let (mut low, mut high) = (f64::NEG_INFINITY, f64::INFINITY);
        for (slope, offset) in bounds {
            if slope > 0.0 {
                low = low.max(-offset / slope);
            } else if slope < 0.0 {
                high = high.min(-offset / slope);
            } else if offset < 0.0 {
                return None;
            }
        }
        (low <= high).then_some((low, high))
    }

    /// The same projection for a scene moved by `(dx, dy)` device pixels.
    #[must_use]
    pub fn translated(&self, dx: f32, dy: f32) -> Self {
        let mut to_plane = self.to_plane;
        for row in [0, 3, 6] {
            to_plane[row + 2] -= to_plane[row] * dx + to_plane[row + 1] * dy;
        }
        Self { to_plane, ..*self }
    }
}

/// One projected image command.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Projected<'a> {
    pub(crate) rect: Rect,
    pub(crate) image: &'a Image,
    pub(crate) projection: &'a Projection,
    pub(crate) opacity: f32,
    pub(crate) clip: Option<Rect>,
}

/// Which pixels of a surface later opaque images of one run will overwrite.
#[derive(Debug, Default)]
pub(super) struct Occlusion {
    /// Per pixel, the run index of the topmost opaque image covering it.
    floor: Vec<u32>,
    /// Per row, the lowest of its floors.
    row_floor: Vec<u32>,
    /// Per row, how many pixels no opaque image covers.
    open: Vec<u32>,
}

impl<'a> Projected<'a> {
    /// The projected image `command` draws, if it is one.
    pub(crate) fn of(command: &'a DisplayCommand) -> Option<Self> {
        match command {
            DisplayCommand::ProjectedImage {
                rect,
                image,
                projection,
                opacity,
                clip,
            } => Some(Self {
                rect: *rect,
                image,
                projection,
                opacity: *opacity,
                clip: *clip,
            }),
            _ => None,
        }
    }

    /// The pixels of the command within `region` of a `width` by `height` scene.
    fn pixels(&self, width: u32, height: u32, region: PixelBounds) -> Option<PixelBounds> {
        let bounds = match self.clip {
            Some(clip) => self.rect.intersection(clip)?,
            None => self.rect,
        };
        let (x0, y0, x1, y1) = bounds.pixel_bounds(width, height)?;
        region.intersection(PixelBounds { x0, y0, x1, y1 })
    }

    /// Whether the clip keeps the pixel centre.
    fn keeps(&self, at: Point) -> bool {
        self.clip.is_none_or(|clip| clip.contains(at))
    }

    /// The straight-alpha sRGB sample shown at device position `at`.
    fn sample(&self, at: Point) -> Option<[u8; 4]> {
        let local = self.projection.plane_point(at)?;
        let (width, height) = (
            exact_u32_to_f32(self.image.width),
            exact_u32_to_f32(self.image.height),
        );
        let tile = self.projection.tile;
        let mut across = local.x - tile.x0;
        let mut down = local.y - tile.y0;
        if self.projection.repeating {
            across = across.rem_euclid(tile.width());
            down = down.rem_euclid(tile.height());
            // Rounding can leave a remainder equal to the divisor.
            if across >= tile.width() {
                across = 0.0;
            }
            if down >= tile.height() {
                down = 0.0;
            }
        }
        let u = across / tile.width() * width;
        let v = down / tile.height() * height;
        Some(sample_bilinear(self.image, u - 0.5, v - 0.5, self.opacity))
    }

    /// Draws the command, leaving out what `hidden` (floors and this command's
    /// run index) says will be overwritten.
    pub(super) fn draw(
        &self,
        framebuffer: &mut LayerSurface,
        width: u32,
        height: u32,
        blender: &mut SrgbBlender,
        hidden: Option<(&Occlusion, u32)>,
    ) -> Result<(), RasterError> {
        if self.opacity <= 0.0 {
            return Ok(());
        }
        let Some(area) = framebuffer
            .bounds()
            .and_then(|region| self.pixels(width, height, region))
        else {
            return Ok(());
        };
        let decode = crate::color::srgb_decode_u8_lut();
        let stride = framebuffer.width as usize;
        for y in area.y0..area.y1 {
            let row = (y - framebuffer.oy) as usize;
            if hidden.is_some_and(|(occlusion, rank)| occlusion.row_floor[row] > rank) {
                continue;
            }
            let start = row * stride;
            for x in area.x0..area.x1 {
                let index = start + (x - framebuffer.ox) as usize;
                if hidden.is_some_and(|(occlusion, rank)| occlusion.floor[index] > rank) {
                    continue;
                }
                let at = Point {
                    x: exact_u32_to_f32(x) + 0.5,
                    y: exact_u32_to_f32(y) + 0.5,
                };
                if !self.keeps(at) {
                    continue;
                }
                if let Some(pixel) = self.sample(at) {
                    blend_image_pixel(pixel, &mut framebuffer.pixels[index], 1.0, decode, blender)?;
                }
            }
        }
        Ok(())
    }

    /// Marks the pixels of `framebuffer` this opaque command certainly covers
    /// as hiding everything below run index `rank`.
    fn seal(
        &self,
        framebuffer: &LayerSurface,
        width: u32,
        height: u32,
        rank: u32,
        occlusion: &mut Occlusion,
    ) {
        let Some(area) = framebuffer
            .bounds()
            .and_then(|region| self.pixels(width, height, region))
        else {
            return;
        };
        let stride = framebuffer.width as usize;
        for y in area.y0..area.y1 {
            let row = (y - framebuffer.oy) as usize;
            if occlusion.open[row] == 0 {
                continue;
            }
            let center = exact_u32_to_f32(y) + 0.5;
            let Some((low, high)) = self.projection.row_interval(f64::from(center)) else {
                continue;
            };
            // One pixel inside each solved edge; the plane is convex on screen,
            // so two covered ends mean a covered run between them.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let (first, end) = (
                ((low - 0.5).ceil() + 1.0).max(f64::from(area.x0)) as u32,
                (high - 0.5).floor().min(f64::from(area.x1)).max(0.0) as u32,
            );
            let covered = |x: u32| {
                let at = Point {
                    x: exact_u32_to_f32(x) + 0.5,
                    y: center,
                };
                self.keeps(at) && self.projection.plane_point(at).is_some()
            };
            if first >= end || !covered(first) || !covered(end - 1) {
                continue;
            }
            let start = row * stride + (first - framebuffer.ox) as usize;
            for floor in &mut occlusion.floor[start..start + (end - first) as usize] {
                if *floor == 0 {
                    *floor = rank;
                    occlusion.open[row] -= 1;
                }
            }
        }
    }

    /// The command's pixels within `region` as an image, for rasterizers that
    /// only copy images, with the rectangle it fills.
    pub(crate) fn warp(
        &self,
        width: u32,
        height: u32,
        region: (u32, u32, u32, u32),
    ) -> Result<Option<(Rect, Image)>, RasterError> {
        let (x0, y0, x1, y1) = region;
        let Some(area) = self.pixels(width, height, PixelBounds { x0, y0, x1, y1 }) else {
            return Ok(None);
        };
        let (across, down) = (area.x1 - area.x0, area.y1 - area.y0);
        let mut pixels = vec![0_u8; (across as usize) * (down as usize) * 4];
        for (row, out) in pixels.chunks_exact_mut((across as usize) * 4).enumerate() {
            let y = area.y0 + u32::try_from(row).unwrap_or(0);
            for (x, pixel) in (area.x0..area.x1).zip(out.as_chunks_mut::<4>().0) {
                let at = Point {
                    x: exact_u32_to_f32(x) + 0.5,
                    y: exact_u32_to_f32(y) + 0.5,
                };
                if self.keeps(at)
                    && let Some(sample) = self.sample(at)
                {
                    *pixel = sample;
                }
            }
        }
        let rect = Rect {
            x0: exact_u32_to_f32(area.x0),
            y0: exact_u32_to_f32(area.y0),
            x1: exact_u32_to_f32(area.x1),
            y1: exact_u32_to_f32(area.y1),
        };
        Ok(Some((rect, Image::new(across, down, pixels)?)))
    }
}

/// For each command, whether it is a projected image that hides everything
/// below the pixels it covers. Empty of `true` unless two could overlap.
pub(super) fn opaque_commands(commands: &[DisplayCommand]) -> Vec<bool> {
    let mut opaque = vec![false; commands.len()];
    if commands.iter().filter_map(Projected::of).nth(1).is_none() {
        return opaque;
    }
    let mut images = HashMap::new();
    for (hides, command) in opaque.iter_mut().zip(commands) {
        if let Some(projected) = Projected::of(command)
            && projected.opacity >= 1.0
        {
            *hides = *images
                .entry(std::ptr::from_ref(projected.image))
                .or_insert_with(|| {
                    projected
                        .image
                        .pixels
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .all(|pixel| pixel[3] == u8::MAX)
                });
        }
    }
    opaque
}

/// Draws consecutive projected images, bottom first, without sampling what an
/// opaque one above overwrites. `opaque` says which commands hide what they
/// cover.
pub(super) fn draw_run(
    framebuffer: &mut LayerSurface,
    width: u32,
    height: u32,
    run: &[(Projected<'_>, bool)],
    blender: &mut SrgbBlender,
    occlusion: &mut Occlusion,
) -> Result<(), RasterError> {
    occlusion.floor.clear();
    occlusion.floor.resize(framebuffer.pixels.len(), 0);
    occlusion.open.clear();
    occlusion
        .open
        .resize(framebuffer.height as usize, framebuffer.width);
    // The bottom command hides nothing, so it is never marked.
    for (rank, (command, opaque)) in run.iter().enumerate().skip(1).rev() {
        if occlusion.open.iter().all(|&open| open == 0) {
            break;
        }
        if *opaque {
            let rank = u32::try_from(rank).unwrap_or(u32::MAX);
            command.seal(framebuffer, width, height, rank, occlusion);
        }
    }
    occlusion.row_floor.clear();
    if framebuffer.width > 0 {
        occlusion.row_floor.extend(
            occlusion
                .floor
                .chunks_exact(framebuffer.width as usize)
                .map(|row| row.iter().copied().min().unwrap_or(0)),
        );
    }
    for (rank, (command, _)) in run.iter().enumerate() {
        let rank = u32::try_from(rank).unwrap_or(u32::MAX);
        command.draw(framebuffer, width, height, blender, Some((occlusion, rank)))?;
    }
    Ok(())
}

/// Bilinear sample of straight-alpha sRGB pixels, interpolated premultiplied.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]
fn sample_bilinear(image: &Image, sample_x: f32, sample_y: f32, opacity: f32) -> [u8; 4] {
    let width = image.width.cast_signed();
    let height = image.height.cast_signed();
    if width == 0 || height == 0 {
        return [0, 0, 0, 0];
    }
    let fx = sample_x.floor();
    let fy = sample_y.floor();
    let tx = (sample_x - fx).clamp(0.0, 1.0);
    let ty = (sample_y - fy).clamp(0.0, 1.0);
    let x0 = (fx as i32).clamp(0, width - 1) as usize;
    let y0 = (fy as i32).clamp(0, height - 1) as usize;
    let x1 = (x0 + 1).min(width as usize - 1);
    let y1 = (y0 + 1).min(height as usize - 1);
    let stride = width as usize;
    let px = |cx: usize, cy: usize| -> [f32; 4] {
        let byte_idx = (cy * stride + cx) * 4;
        let pixel = &image.pixels[byte_idx..byte_idx + 4];
        let alpha = f32::from(pixel[3]) / 255.0;
        [
            f32::from(pixel[0]) * alpha,
            f32::from(pixel[1]) * alpha,
            f32::from(pixel[2]) * alpha,
            alpha,
        ]
    };
    let p00 = px(x0, y0);
    let p10 = px(x1, y0);
    let p01 = px(x0, y1);
    let p11 = px(x1, y1);
    let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let mut premul = [0.0_f32; 4];
    for c in 0..4 {
        let top = lerp(p00[c], p10[c], tx);
        let bot = lerp(p01[c], p11[c], tx);
        premul[c] = lerp(top, bot, ty);
    }
    if premul[3] <= 1.0e-5 {
        return [0, 0, 0, 0];
    }
    let inv_a = 1.0 / premul[3];
    [
        (premul[0] * inv_a).round().clamp(0.0, 255.0) as u8,
        (premul[1] * inv_a).round().clamp(0.0, 255.0) as u8,
        (premul[2] * inv_a).round().clamp(0.0, 255.0) as u8,
        (premul[3] * opacity * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::LinearColor;

    #[test]
    fn a_covering_opaque_image_closes_every_pixel_below_it() -> Result<(), RasterError> {
        let image = Image::new(1, 1, vec![255; 4])?;
        let area = Rect::new(0.0, 0.0, 100.0, 100.0)?;
        let projection = Projection {
            to_plane: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            depth: [0.0, 0.0, 1.0],
            area,
            tile: area,
            repeating: false,
        };
        let command = Projected {
            rect: area,
            image: &image,
            projection: &projection,
            opacity: 1.0,
            clip: None,
        };
        // A tile starting at the plane's left edge, one well inside the
        // plane, and one the plane's right edge crosses.
        for (left, width) in [(0, 16), (8, 16), (90, 16)] {
            let mut tile = LayerSurface::new(
                PixelBounds::new(left, 8, left + width, 24),
                crate::color::PremulLinearColor::from_straight(LinearColor::WHITE),
            )?;
            let mut occlusion = Occlusion::default();
            let run = [(command, true), (command, true), (command, true)];
            draw_run(
                &mut tile,
                200,
                200,
                &run,
                &mut SrgbBlender::new(),
                &mut occlusion,
            )?;
            match left {
                0 => {
                    // One pixel inside the solved left edge at x = 0.
                    let row = &occlusion.floor[..16];
                    assert_eq!(row[0], 0, "{row:?}");
                    assert!(row[1..].iter().all(|&floor| floor == 2), "{row:?}");
                }
                8 => {
                    assert!(occlusion.row_floor.iter().all(|&floor| floor == 2));
                }
                _ => {
                    // One pixel short of the solved right edge at x = 100.
                    let row = &occlusion.floor[..16];
                    assert!(row[..9].iter().all(|&floor| floor == 2), "{row:?}");
                    assert!(row[9..].iter().all(|&floor| floor == 0), "{row:?}");
                    assert!(occlusion.row_floor.iter().all(|&floor| floor == 0));
                }
            }
        }
        Ok(())
    }
}
