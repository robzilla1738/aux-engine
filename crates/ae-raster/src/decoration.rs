//! Text decoration lines, kept as one description until a tile is drawn.
//!
//! The lines a run takes from its ancestors are the same for every run under the
//! same boxes, however many boxes there are and however many dashes each line
//! breaks into. A [`LineSet`] holds them once, a [`LineSpan`] places them across
//! one run, and [`LineSet::draw`] produces the rectangles and paths of the part a
//! rasterizer is about to draw, which it drops afterwards.
//!
//! Spec: CSS Text Decoration 4 §2 (line, style, color, and thickness of each
//! decorating box) and §5.1 (painting order).

use std::cmp::Ordering;
use std::collections::HashMap;

use crate::RasterError;
use crate::color::LinearColor;
use crate::geometry::{AffineTransform, Point, Rect};
use crate::path::Path;

/// Room left around the visible area, in device pixels, so anti-aliased edges
/// and pixel snapping never depend on geometry that was left out.
const MARGIN: f32 = 2.0;

/// Smallest thickness, in device pixels, that the rasterizer's subpixel grid
/// can cover. A thinner transformed line draws nothing.
const HAIRLINE: f32 = 1.0 / 256.0;

/// Pattern positions are summed one step at a time up to this many steps, and
/// computed from the start beyond it, so reaching the visible part of a line
/// of any length costs no more than this.
const SUMMED_STEPS: u32 = 1 << 16;

/// `text-decoration-style` of one line.
///
/// Spec: CSS Text Decoration 4 §2.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineStyle {
    /// One stroke.
    Solid,
    /// Two strokes of the used thickness separated by a one-pixel gap.
    Double,
    /// Square dots, one dot to one gap.
    Dotted,
    /// Dashes, three to a gap of one.
    Dashed,
    /// A sine ribbon.
    Wavy,
}

/// Where a line lies against the origin of its [`LineSpan`], along the axis
/// across the run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LinePosition {
    /// The line starts this far past the origin.
    At(f32),
    /// The line ends this far short of the origin.
    Before(f32),
}

/// One decoration line, in the local units of the run it crosses.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineStroke {
    /// Where the line lies across the run.
    pub position: LinePosition,
    /// Thickness across the run.
    pub thickness: f32,
    /// Stroke pattern.
    pub style: LineStyle,
    /// Linear-light straight-alpha color.
    pub color: LinearColor,
    /// Whether the second stroke of a `double` line sits above the first
    /// (overlines) rather than below it.
    pub above: bool,
}

/// The geometry one or more lines share.
#[derive(Debug, PartialEq)]
struct Shape {
    position: LinePosition,
    thickness: f32,
    style: LineStyle,
    above: bool,
    /// Indices of the entries that draw this shape, in paint order.
    entries: Vec<usize>,
    /// Where in `entries` the last opaque one is: on whole pixels it hides
    /// those before it.
    opaque_from: usize,
}

/// Consecutive lines of one shape and color.
#[derive(Debug, PartialEq)]
struct Entry {
    shape: usize,
    color: LinearColor,
    count: u32,
}

/// Decoration lines in paint order, immutable and shared by the runs they cross.
#[derive(Debug)]
pub struct LineSet {
    shapes: Vec<Shape>,
    entries: Vec<Entry>,
}

impl PartialEq for LineSet {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other) || (self.shapes == other.shapes && self.entries == other.entries)
    }
}

/// Places a [`LineSet`] across one run.
///
/// Lines run from `x0` to `x1` and are measured across from `origin`, all in the
/// run's local space. `transform` maps that space to the device, after `x` and
/// `y` are exchanged for a vertical run, and `offset` then moves the result.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineSpan {
    /// Near end of the lines along the run.
    pub x0: f32,
    /// Far end of the lines along the run.
    pub x1: f32,
    /// What [`LinePosition`] is measured from.
    pub origin: f32,
    /// Maps local units to device pixels.
    pub transform: AffineTransform,
    /// The run is vertical: its lines run down its column.
    pub vertical: bool,
    /// Device-pixel translation applied to the finished geometry.
    pub offset: (f32, f32),
}

impl LineSpan {
    /// The same lines moved by a device-pixel offset.
    #[must_use]
    pub fn translated(self, dx: f32, dy: f32) -> Self {
        Self {
            offset: (self.offset.0 + dx, self.offset.1 + dy),
            ..self
        }
    }

    pub(crate) fn is_finite(&self) -> bool {
        let t = self.transform;
        [
            self.x0,
            self.x1,
            self.origin,
            t.a,
            t.b,
            t.c,
            t.d,
            t.e,
            t.f,
            self.offset.0,
            self.offset.1,
        ]
        .iter()
        .all(|value| value.is_finite())
    }
}

/// The geometry of one line, or of the part of it that can be seen.
#[derive(Debug, Clone, PartialEq)]
pub enum LineGeometry {
    /// Device rectangles, painted like [`crate::DisplayCommand::SolidRect`].
    Rects(Vec<Rect>),
    /// Device paths, filled like [`crate::DisplayCommand::FillPath`].
    Paths(Vec<Path>),
}

/// A color and how many times running to composite it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LinePaint {
    /// Linear-light straight-alpha color.
    pub color: LinearColor,
    /// Number of identical lines this stands for.
    pub count: u32,
}

/// The positions `start + k * step` along a line. Position `k` is the same
/// however it is reached, so every tile samples the same pattern.
#[derive(Clone, Copy)]
struct Steps {
    start: f32,
    step: f32,
    index: u32,
    at: f32,
}

impl Steps {
    fn new(start: f32, step: f32) -> Self {
        Self {
            start,
            step,
            index: 0,
            at: start,
        }
    }

    fn computed(self, index: u32) -> f32 {
        #[allow(clippy::cast_precision_loss)]
        let steps = index as f32;
        self.start + steps * self.step
    }

    /// The position after this one.
    fn next(self) -> Self {
        let index = self.index.saturating_add(1);
        let at = if index <= SUMMED_STEPS {
            self.at + self.step
        } else {
            self.computed(index)
        };
        Self { index, at, ..self }
    }

    /// A position short of `target`, jumping there when it is far off.
    fn toward(self, target: f32) -> Self {
        let steps = (target - self.start) / self.step;
        #[allow(clippy::cast_precision_loss)]
        let summed = SUMMED_STEPS as f32;
        if steps > summed + 4.0 && steps.is_finite() {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let index = (steps as u32).saturating_sub(2);
            Self {
                index,
                at: self.computed(index),
                ..self
            }
        } else {
            self
        }
    }
}

/// The transforms one span draws with.
#[derive(Clone, Copy)]
struct Frame {
    span: LineSpan,
    /// Local to device, including the exchange of a vertical run.
    transform: AffineTransform,
    /// A vertical run that is only turned, so its solid lines are device rects.
    upright_column: bool,
    /// Lines do not map to device rectangles by scaling and moving.
    quads: bool,
}

impl Frame {
    fn new(span: LineSpan) -> Self {
        // Vertical lines are built as horizontal ones with x and y exchanged.
        const EXCHANGE: AffineTransform = AffineTransform {
            a: 0.0,
            b: 1.0,
            c: 1.0,
            d: 0.0,
            e: 0.0,
            f: 0.0,
        };
        let upright = is_axis_aligned(span.transform);
        let transform = if span.vertical {
            span.transform.multiply(EXCHANGE)
        } else {
            span.transform
        };
        Self {
            span,
            transform,
            upright_column: span.vertical && upright,
            quads: !is_axis_aligned(transform),
        }
    }

    fn local(&self, shape: &Shape) -> Rect {
        let top = match shape.position {
            LinePosition::At(offset) => self.span.origin + offset,
            LinePosition::Before(gap) => self.span.origin - gap - shape.thickness,
        };
        Rect {
            x0: self.span.x0,
            y0: top,
            x1: self.span.x1,
            y1: top + shape.thickness,
        }
    }

    fn moved(&self, rect: Rect) -> Rect {
        let (dx, dy) = self.span.offset;
        Rect {
            x0: rect.x0 + dx,
            y0: rect.y0 + dy,
            x1: rect.x1 + dx,
            y1: rect.y1 + dy,
        }
    }

    /// The device rectangle of a solid stroke, when it is one.
    ///
    /// Spec: CSS Text Decoration 4 §2.4: thickness floors at one device pixel.
    fn solid_rect(&self, part: Rect) -> Option<Rect> {
        let mut device = self.transform.transform_rect_bounds(part);
        let drawn = if self.upright_column {
            device.x1 = device.x1.max(device.x0 + 1.0);
            device.y1 > device.y0
        } else {
            if device.y1 - device.y0 < 1.0 {
                device.y1 = device.y0 + 1.0;
            }
            device.x1 > device.x0
        };
        drawn.then(|| self.moved(device))
    }

    /// Whether solid strokes are rectangles rather than filled quads.
    fn solid_is_rect(&self) -> bool {
        self.upright_column || !self.quads
    }

    fn quad(&self, part: Rect) -> Option<Path> {
        if part.x1 <= part.x0 || part.y1 <= part.y0 {
            return None;
        }
        let corners = [
            (part.x0, part.y0),
            (part.x1, part.y0),
            (part.x1, part.y1),
            (part.x0, part.y1),
        ];
        let mut builder = Path::builder();
        for (index, (x, y)) in corners.into_iter().enumerate() {
            let point = self.transform.transform_point(Point { x, y });
            if index == 0 {
                builder.move_to(point.x, point.y).ok()?;
            } else {
                builder.line_to(point.x, point.y).ok()?;
            }
        }
        builder.close();
        Some(self.moved_path(&builder.finish()))
    }

    fn moved_path(&self, path: &Path) -> Path {
        let (dx, dy) = self.span.offset;
        if dx == 0.0 && dy == 0.0 {
            path.clone()
        } else {
            path.transformed(AffineTransform::translation(dx, dy))
        }
    }

    /// The part of the run, in local units, that can reach `visible`.
    fn local_window(&self, visible: Rect) -> (f32, f32) {
        let everything = (f32::NEG_INFINITY, f32::INFINITY);
        let Some(inverse) = self.transform.inverse() else {
            return everything;
        };
        let (dx, dy) = self.span.offset;
        let window = inverse.transform_rect_bounds(Rect {
            x0: visible.x0 - dx - MARGIN,
            y0: visible.y0 - dy - MARGIN,
            x1: visible.x1 - dx + MARGIN,
            y1: visible.y1 - dy + MARGIN,
        });
        if window.x0.is_finite() && window.x1.is_finite() {
            (window.x0, window.x1)
        } else {
            everything
        }
    }

    fn strokes(shape: &Shape, local: Rect) -> [Option<Rect>; 2] {
        if shape.style == LineStyle::Double {
            // Spec: CSS Text Decoration 4 §2.2: two parallel strokes with a
            // gap. A third of the thickness each would floor to adjacent device
            // rows on thin lines, so both use the used thickness, one pixel
            // clear; an overline's second stroke goes above it.
            let step = (local.y1 - local.y0).max(1.0) + 1.0;
            let step = if shape.above { -step } else { step };
            let second = Rect {
                y0: local.y0 + step,
                y1: local.y1 + step,
                ..local
            };
            [Some(local), Some(second)]
        } else {
            [Some(local), None]
        }
    }

    /// The geometry of `shape` within `visible`.
    fn geometry(&self, shape: &Shape, visible: Rect) -> LineGeometry {
        let local = self.local(shape);
        match shape.style {
            LineStyle::Solid | LineStyle::Double => {
                let parts = Self::strokes(shape, local).into_iter().flatten();
                if self.solid_is_rect() {
                    LineGeometry::Rects(parts.filter_map(|part| self.solid_rect(part)).collect())
                } else {
                    LineGeometry::Paths(parts.filter_map(|part| self.quad(part)).collect())
                }
            }
            // UA-defined patterns: square dots with a 1:1 dot-to-gap ratio,
            // dashes with 3:1.
            LineStyle::Dotted if self.quads => {
                LineGeometry::Paths(self.quad_dashes(local, visible, 1.0))
            }
            LineStyle::Dashed if self.quads => {
                LineGeometry::Paths(self.quad_dashes(local, visible, 3.0))
            }
            LineStyle::Dotted => LineGeometry::Rects(self.rect_dashes(local, visible, 1.0)),
            LineStyle::Dashed => LineGeometry::Rects(self.rect_dashes(local, visible, 3.0)),
            LineStyle::Wavy => LineGeometry::Paths(self.wave(local, visible).into_iter().collect()),
        }
    }

    /// The device line a dash pattern runs along, and its dash and period.
    ///
    /// The device thickness drives the pattern, so dashes stay proportionate at
    /// every text size.
    fn dash_line(&self, local: Rect, dash: f32) -> (Rect, f32, f32) {
        let thickness = (self.transform.a * (local.y1 - local.y0)).max(1.0);
        let dash_px = (dash * thickness).max(1.0);
        let gap_px = thickness.max(0.0);
        let scale = self.transform.a.max(f32::MIN_POSITIVE);
        let mut device = self.transform.transform_rect_bounds(Rect {
            y1: local.y0 + thickness / scale,
            ..local
        });
        if device.y1 - device.y0 < 1.0 {
            device.y1 = device.y0 + 1.0;
        }
        (device, dash_px, dash_px + gap_px)
    }

    /// The visible dashes of a line that scales straight onto the device. The
    /// pattern starts at the start of the line and ends with a clipped dash.
    fn rect_dashes(&self, local: Rect, visible: Rect, dash: f32) -> Vec<Rect> {
        let (device, dash_px, period) = self.dash_line(local, dash);
        let near = visible.x0 - self.span.offset.0 - MARGIN;
        let far = visible.x1 - self.span.offset.0 + MARGIN;
        let mut rects = Vec::new();
        let mut pattern = Steps::new(device.x0, period).toward(near);
        while pattern.at < device.x1 && pattern.at <= far {
            let x = pattern.at;
            let end = (x + dash_px).min(device.x1);
            if end > x && end >= near {
                rects.push(self.moved(Rect {
                    x0: x,
                    y0: device.y0,
                    x1: end,
                    y1: device.y1,
                }));
            }
            let next = pattern.next();
            if next.at <= x || !period.is_finite() {
                break;
            }
            pattern = next;
        }
        rects
    }

    /// The smallest factor the transform stretches a thickness by.
    fn device_thickness(&self, thickness: f32) -> f32 {
        let t = self.transform;
        thickness * t.c.hypot(t.d)
    }

    /// The visible dashes of a transformed line, one quad each.
    fn quad_dashes(&self, local: Rect, visible: Rect, dash: f32) -> Vec<Path> {
        let thickness = local.y1 - local.y0;
        let mut quads = Vec::new();
        if local.x1 <= local.x0 || self.device_thickness(thickness) < HAIRLINE {
            return quads;
        }
        let dash_len = (dash * thickness).max(f32::MIN_POSITIVE);
        let period = dash_len + thickness;
        let (near, far) = self.local_window(visible);
        let mut pattern = Steps::new(local.x0, period).toward(near);
        while pattern.at < local.x1 && pattern.at <= far {
            let x = pattern.at;
            let end = (x + dash_len).min(local.x1);
            if end >= near {
                quads.extend(self.quad(Rect {
                    x0: x,
                    x1: end,
                    ..local
                }));
            }
            let next = pattern.next();
            if next.at <= x || !period.is_finite() {
                break;
            }
            pattern = next;
        }
        quads
    }

    /// The visible stretch of a wavy line as one filled ribbon.
    ///
    /// The wave is UA-defined (CSS Text Decoration 3 §2.4): amplitude one
    /// thickness, wavelength six, sampled every twenty-fourth of a wavelength
    /// from the start of the line, so a stretch of it has the same vertices as
    /// the whole.
    fn wave(&self, local: Rect, visible: Rect) -> Option<Path> {
        let thickness = (local.y1 - local.y0).max(0.0);
        if local.x1 <= local.x0 || self.device_thickness(thickness) < HAIRLINE {
            return None;
        }
        let amplitude = thickness;
        let wavelength = 6.0 * thickness;
        let step = (wavelength / 24.0).max(0.25);
        let center = f32::midpoint(local.y0, local.y1);
        let half = thickness * 0.5;
        let wave = |x: f32| {
            center + amplitude * (2.0 * std::f32::consts::PI * (x - local.x0) / wavelength).sin()
        };
        let (near, far) = self.local_window(visible);
        if far < local.x0 - step || near > local.x1 {
            return None;
        }
        // Out along the top edge from the start of the line, back along the
        // bottom from its end, keeping one vertex past the window on each side.
        let mut builder = Path::builder();
        let mut first = true;
        let mut top = Steps::new(local.x0, step).toward(near);
        while top.at < local.x1 {
            let (x, next) = (top.at, top.next());
            if next.at <= x {
                return None;
            }
            if next.at > near {
                if first {
                    builder.move_to(x, wave(x) - half).ok()?;
                    first = false;
                } else {
                    builder.line_to(x, wave(x) - half).ok()?;
                }
                if x >= far {
                    break;
                }
            }
            top = next;
        }
        let mut bottom = Steps::new(local.x1, -step).toward(far);
        loop {
            let (x, next) = (bottom.at, bottom.next());
            if x > local.x0 && next.at >= x {
                return None;
            }
            if x <= local.x0 || next.at < far {
                if first {
                    builder.move_to(x, wave(x) + half).ok()?;
                    first = false;
                } else {
                    builder.line_to(x, wave(x) + half).ok()?;
                }
                if x <= local.x0 || x <= near {
                    break;
                }
            }
            bottom = next;
        }
        builder.close();
        Some(self.moved_path(&builder.finish().transformed(self.transform)))
    }

    /// Device bounds of everything `shape` can paint, without its pattern.
    fn extent(&self, shape: &Shape) -> Option<Rect> {
        let local = self.local(shape);
        let bounds = match shape.style {
            LineStyle::Solid | LineStyle::Double if self.solid_is_rect() => {
                Self::strokes(shape, local)
                    .into_iter()
                    .flatten()
                    .filter_map(|part| self.solid_rect(part))
                    .filter(|rect| !rect.is_empty())
                    .map(Rect::pixel_snap)
                    .reduce(union)?
            }
            LineStyle::Double => {
                // Rotated or skewed strokes are quads rather than device
                // rectangles; both separated strokes still reach `visible`.
                if local.x1 <= local.x0 {
                    return None;
                }
                Self::strokes(shape, local)
                    .into_iter()
                    .flatten()
                    .filter(|part| part.x1 > part.x0 && part.y1 > part.y0)
                    .map(|part| self.moved(self.transform.transform_rect_bounds(part)))
                    .reduce(union)?
            }
            LineStyle::Dotted | LineStyle::Dashed if !self.quads => {
                let (device, ..) = self.dash_line(local, 1.0);
                if device.x1 <= device.x0 {
                    return None;
                }
                let mut bounds = self.moved(device).pixel_snap();
                // A last dash narrower than a pixel is widened to one.
                bounds.x1 += 1.0;
                bounds
            }
            LineStyle::Solid | LineStyle::Dotted | LineStyle::Dashed => {
                if local.x1 <= local.x0 {
                    return None;
                }
                self.moved(self.transform.transform_rect_bounds(local))
            }
            LineStyle::Wavy => {
                if local.x1 <= local.x0 {
                    return None;
                }
                let step = (shape.thickness / 4.0).max(0.25);
                let reach = shape.thickness * 1.5;
                let center = f32::midpoint(local.y0, local.y1);
                self.moved(self.transform.transform_rect_bounds(Rect {
                    x0: local.x0 - step,
                    y0: center - reach,
                    x1: local.x1,
                    y1: center + reach,
                }))
            }
        };
        [bounds.x0, bounds.y0, bounds.x1, bounds.y1]
            .iter()
            .all(|edge| edge.is_finite())
            .then_some(bounds)
    }
}

impl LineSet {
    /// Gathers `strokes`, given in paint order.
    ///
    /// # Errors
    /// Returns validation errors for a position or thickness that is not finite,
    /// or a negative thickness.
    pub fn new(strokes: impl IntoIterator<Item = LineStroke>) -> Result<Self, RasterError> {
        let mut shapes: Vec<Shape> = Vec::new();
        let mut entries: Vec<Entry> = Vec::new();
        let mut known = HashMap::new();
        for stroke in strokes {
            let (before, position) = match stroke.position {
                LinePosition::At(value) => (false, value),
                LinePosition::Before(value) => (true, value),
            };
            if !position.is_finite() || !stroke.thickness.is_finite() || stroke.thickness < 0.0 {
                return Err(RasterError::Validation(format!(
                    "decoration line geometry is not representable (position {position}, \
                     thickness {})",
                    stroke.thickness
                )));
            }
            let key = (
                before,
                position.to_bits(),
                stroke.thickness.to_bits(),
                stroke.style,
                stroke.above,
            );
            let shape = *known.entry(key).or_insert_with(|| {
                shapes.push(Shape {
                    position: stroke.position,
                    thickness: stroke.thickness,
                    style: stroke.style,
                    above: stroke.above,
                    entries: Vec::new(),
                    opaque_from: 0,
                });
                shapes.len() - 1
            });
            match entries.last_mut() {
                Some(last) if last.shape == shape && last.color == stroke.color => {
                    last.count = last.count.saturating_add(1);
                }
                _ => {
                    if stroke.color.a >= 1.0 {
                        shapes[shape].opaque_from = shapes[shape].entries.len();
                    }
                    shapes[shape].entries.push(entries.len());
                    entries.push(Entry {
                        shape,
                        color: stroke.color,
                        count: 1,
                    });
                }
            }
        }
        Ok(Self { shapes, entries })
    }

    /// Device bounds of everything the lines can paint across `span`.
    #[must_use]
    pub fn bounds(&self, span: &LineSpan) -> Option<Rect> {
        let frame = Frame::new(*span);
        self.shapes
            .iter()
            .filter(|shape| self.shows(shape))
            .filter_map(|shape| frame.extent(shape))
            .reduce(union)
    }

    fn shows(&self, shape: &Shape) -> bool {
        shape
            .entries
            .iter()
            .any(|&entry| self.entries[entry].color.a > 0.0)
    }

    /// The paint of entry `index` of its shape on geometry that covers whole
    /// pixels, or `None` where a later opaque line hides it.
    fn paint(&self, shape: &Shape, index: usize, whole_pixels: bool) -> Option<LinePaint> {
        let entry = &self.entries[shape.entries[index]];
        if entry.color.a <= 0.0 || (whole_pixels && index < shape.opaque_from) {
            return None;
        }
        Some(LinePaint {
            color: entry.color,
            count: if whole_pixels && entry.color.a >= 1.0 {
                1
            } else {
                entry.count
            },
        })
    }

    /// Hands `draw` the geometry of the lines that can reach `visible`, with the
    /// paints to composite over each, in an order that paints exactly what one
    /// command per line would. `clip` is the command's clip.
    ///
    /// The paints apply in turn to all of the geometry: each paint fills every
    /// rectangle or path `count` times before the next one starts. Geometry
    /// whose pieces share no pixel may be painted piece by piece instead.
    ///
    /// # Errors
    /// Returns the first error from `draw`.
    pub fn draw<E>(
        &self,
        span: &LineSpan,
        clip: Option<Rect>,
        visible: Rect,
        mut draw: impl FnMut(&LineGeometry, &[LinePaint]) -> Result<(), E>,
    ) -> Result<(), E> {
        let frame = Frame::new(*span);
        let visible = match clip {
            Some(clip) => match visible.intersection(clip) {
                Some(visible) => visible,
                None => return Ok(()),
            },
            None => visible,
        };
        let reach = Rect {
            x0: visible.x0 - MARGIN,
            y0: visible.y0 - MARGIN,
            x1: visible.x1 + MARGIN,
            y1: visible.y1 + MARGIN,
        };
        let extents: Vec<Option<Rect>> = self
            .shapes
            .iter()
            .map(|shape| {
                frame
                    .extent(shape)
                    .filter(|extent| extent.intersection(reach).is_some())
            })
            .collect();
        let prepare = |index: usize| {
            let shape = &self.shapes[index];
            let geometry = frame.geometry(shape, visible);
            // A clip edge inside a pixel covers it partly, so nothing hides.
            let whole_pixels = matches!(geometry, LineGeometry::Rects(_))
                && clip.is_none_or(|clip| is_whole(clip, extents[index]));
            (geometry, whole_pixels)
        };
        // Lines that share no pixel can be drawn one shape at a time.
        if apart(&extents) {
            for (index, shape) in self.shapes.iter().enumerate() {
                if extents[index].is_none() {
                    continue;
                }
                let (geometry, whole_pixels) = prepare(index);
                // Lines of other shapes no longer come between equal colors.
                let mut paints: Vec<LinePaint> = Vec::new();
                for paint in (0..shape.entries.len())
                    .filter_map(|entry| self.paint(shape, entry, whole_pixels))
                {
                    match paints.last_mut() {
                        Some(last) if last.color == paint.color => {
                            last.count = last.count.saturating_add(paint.count);
                        }
                        _ => paints.push(paint),
                    }
                }
                draw(&geometry, &paints)?;
            }
            return Ok(());
        }
        let mut prepared: Vec<Option<(LineGeometry, bool)>> = Vec::new();
        prepared.resize_with(self.shapes.len(), || None);
        let mut seen = vec![0_usize; self.shapes.len()];
        for entry in &self.entries {
            let index = entry.shape;
            let nth = seen[index];
            seen[index] += 1;
            if extents[index].is_none() {
                continue;
            }
            let (geometry, whole_pixels) = prepared[index].get_or_insert_with(|| prepare(index));
            if let Some(paint) = self.paint(&self.shapes[index], nth, *whole_pixels) {
                draw(geometry, &[paint])?;
            }
        }
        Ok(())
    }
}

/// Whether `clip` covers every pixel of `extent` either wholly or not at all.
fn is_whole(clip: Rect, extent: Option<Rect>) -> bool {
    let whole = |edge: f32| edge.fract() == 0.0;
    (whole(clip.x0) && whole(clip.y0) && whole(clip.x1) && whole(clip.y1))
        || extent.is_some_and(|extent| {
            clip.x0 <= extent.x0
                && clip.y0 <= extent.y0
                && clip.x1 >= extent.x1
                && clip.y1 >= extent.y1
        })
}

/// Whether no two of the boxes share a pixel, judged along one axis.
fn apart(extents: &[Option<Rect>]) -> bool {
    let spans = |axis: fn(Rect) -> (f32, f32)| {
        let mut spans: Vec<(f32, f32)> = extents.iter().flatten().copied().map(axis).collect();
        spans.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(Ordering::Equal));
        spans
            .windows(2)
            .all(|pair| pair[0].1.ceil() <= pair[1].0.floor())
    };
    spans(|rect| (rect.y0, rect.y1)) || spans(|rect| (rect.x0, rect.x1))
}

fn union(a: Rect, b: Rect) -> Rect {
    Rect {
        x0: a.x0.min(b.x0),
        y0: a.y0.min(b.y0),
        x1: a.x1.max(b.x1),
        y1: a.y1.max(b.y1),
    }
}

fn is_axis_aligned(transform: AffineTransform) -> bool {
    transform.b == 0.0 && transform.c == 0.0
}
