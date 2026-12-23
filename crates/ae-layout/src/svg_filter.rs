#![forbid(unsafe_code)]

//! SVG `<filter>` definitions parsed into a resolvable primitive graph.
//!
//! Spec: Filter Effects Module Level 1 §§5, 8–10 and SVG 2 §14. The graph is
//! parsed from a borrowed [`SvgNode`] tree with every length already resolved
//! into CSS-pixel viewport ("device") coordinates, so the painter can
//! evaluate it over a rasterized source without re-reading the document.
//! Rotated or skewed element transforms resolve scalar radii (blur deviation,
//! morphology radius) through the transform's row norms; that is the same
//! filter-space approximation the major engines use.

use std::collections::HashMap;
use std::sync::Arc;

use ae_css::Rgba;
use ae_css::filter::ResolvedFilter;

use crate::SvgDraw;
use crate::svg::SvgNode;

/// One parsed `<filter>` reference, resolved against the filtered element.
#[derive(Debug, Clone, PartialEq)]
pub struct SvgFilterGraph {
    /// Filter region `[x, y, width, height]` in CSS-pixel viewport coordinates.
    pub region: [f64; 4],
    /// Primitives in document order (Filter Effects 1 §9.1).
    pub primitives: Vec<SvgFilterPrimitive>,
    /// Whether primitives operate in linearRGB (`color-interpolation-filters`,
    /// Filter Effects 1 §13).
    pub linear_rgb: bool,
}

/// The draws of one `feImage`, equal only to itself.
#[derive(Debug, Clone)]
pub struct SvgFilterContent(pub Arc<[SvgDraw]>);

impl PartialEq for SvgFilterContent {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Builds what an `feImage` draws into its subregion; `None` when it cannot be
/// reproduced.
pub(crate) type FilterImage<'f> = &'f dyn Fn(&SvgNode<'_>, [f64; 4]) -> Option<SvgFilterContent>;

/// One filter primitive with its resolved subregion and inputs.
#[derive(Debug, Clone, PartialEq)]
pub struct SvgFilterPrimitive {
    /// The primitive operation.
    pub kind: SvgFilterKind,
    /// Optional primitive subregion `[x, y, width, height]` in device space
    /// (Filter Effects 1 §9.4). `None` uses the default for the primitive.
    pub subregion: Option<[f64; 4]>,
    /// First input (`in`).
    pub input: SvgFilterInput,
    /// Second input (`in2`) where the primitive takes one.
    pub input2: SvgFilterInput,
}

impl SvgFilterGraph {
    /// The graph in a coordinate system `scale` times as fine and moved by
    /// `offset`, as when it runs at device resolution. Kernel matrices stay in
    /// pixels; noise keeps its place in the content.
    #[must_use]
    pub fn mapped(&self, scale: f64, offset: [f64; 2]) -> Self {
        let rect = |[x, y, width, height]: [f64; 4]| {
            [
                x * scale + offset[0],
                y * scale + offset[1],
                width * scale,
                height * scale,
            ]
        };
        let point = |[x, y, z]: [f64; 3]| [x * scale + offset[0], y * scale + offset[1], z * scale];
        let primitives = self.primitives.iter().map(|primitive| {
            let mut primitive = primitive.clone();
            primitive.subregion = primitive.subregion.map(rect);
            primitive.kind.scale_by(scale, &point);
            primitive
        });
        Self {
            region: rect(self.region),
            primitives: primitives.collect(),
            linear_rgb: self.linear_rgb,
        }
    }
}

impl SvgFilterKind {
    /// Scales every length, and moves every position with `point`.
    fn scale_by(&mut self, scale: f64, point: &dyn Fn([f64; 3]) -> [f64; 3]) {
        match self {
            Self::GaussianBlur { std_x, std_y } => {
                *std_x *= scale;
                *std_y *= scale;
            }
            Self::Offset { dx, dy } => {
                *dx *= scale;
                *dy *= scale;
            }
            Self::DropShadow {
                dx,
                dy,
                std_x,
                std_y,
                ..
            } => {
                for length in [dx, dy, std_x, std_y] {
                    *length *= scale;
                }
            }
            Self::Morphology {
                radius_x, radius_y, ..
            } => {
                *radius_x *= scale;
                *radius_y *= scale;
            }
            Self::DisplacementMap { scale: reach, .. } => *reach *= scale,
            Self::Turbulence { base_frequency, .. } => {
                *base_frequency = base_frequency.map(|frequency| frequency / scale);
            }
            Self::DiffuseLighting {
                surface_scale,
                light,
                ..
            }
            | Self::SpecularLighting {
                surface_scale,
                light,
                ..
            } => {
                *surface_scale *= scale;
                match light {
                    SvgLightSource::Point { position } => *position = point(*position),
                    SvgLightSource::Spot {
                        position,
                        points_at,
                        ..
                    } => {
                        *position = point(*position);
                        *points_at = point(*points_at);
                    }
                    SvgLightSource::Distant { .. } => {}
                }
            }
            Self::Image { .. }
            | Self::Flood { .. }
            | Self::Merge { .. }
            | Self::Composite { .. }
            | Self::ColorMatrix { .. }
            | Self::Blend { .. }
            | Self::Tile
            | Self::ComponentTransfer { .. }
            | Self::ConvolveMatrix { .. } => {}
        }
    }
}

impl SvgFilterPrimitive {
    /// The inputs this primitive reads.
    #[must_use]
    pub fn inputs(&self) -> Vec<SvgFilterInput> {
        match &self.kind {
            SvgFilterKind::Flood { .. }
            | SvgFilterKind::Image { .. }
            | SvgFilterKind::Turbulence { .. } => Vec::new(),
            SvgFilterKind::Merge { inputs } => inputs.clone(),
            SvgFilterKind::Composite { .. }
            | SvgFilterKind::Blend { .. }
            | SvgFilterKind::DisplacementMap { .. } => vec![self.input, self.input2],
            _ => vec![self.input],
        }
    }
}

/// A primitive input reference (Filter Effects 1 §9.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SvgFilterInput {
    /// The rasterized element.
    SourceGraphic,
    /// The alpha channel of the rasterized element.
    SourceAlpha,
    /// The output of the earlier primitive at this index.
    Primitive(usize),
}

/// A `feComposite` Porter-Duff or arithmetic operator (Filter Effects 1 §9.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SvgCompositeOp {
    /// Source over destination.
    Over,
    /// Source where destination is opaque.
    In,
    /// Source where destination is transparent.
    Out,
    /// Source atop destination.
    Atop,
    /// Exclusive or.
    Xor,
    /// `k1*i1*i2 + k2*i1 + k3*i2 + k4` per channel.
    Arithmetic,
}

/// A `feBlend` mode (Filter Effects 1 §9.7 and CSS Compositing 1 §9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SvgBlendMode {
    /// Default source-over blending.
    Normal,
    /// Multiply.
    Multiply,
    /// Screen.
    Screen,
    /// Darken.
    Darken,
    /// Lighten.
    Lighten,
}

/// One channel transfer function for `feComponentTransfer`
/// (Filter Effects 1 §9.8).
#[derive(Debug, Clone, PartialEq)]
pub enum SvgTransferFn {
    /// Pass the channel through unchanged.
    Identity,
    /// Linear interpolation over `tableValues`.
    Table(Vec<f64>),
    /// Step function over `tableValues`.
    Discrete(Vec<f64>),
    /// `slope * C + intercept`.
    Linear {
        /// Multiplier.
        slope: f64,
        /// Offset.
        intercept: f64,
    },
    /// `amplitude * C^exponent + offset`.
    Gamma {
        /// Scale factor.
        amplitude: f64,
        /// Power.
        exponent: f64,
        /// Offset.
        offset: f64,
    },
}

/// A light source for the lighting primitives (Filter Effects 1 §10).
#[derive(Debug, Clone, PartialEq)]
pub enum SvgLightSource {
    /// `fePointLight` position in device space.
    Point {
        /// Light position `[x, y, z]`.
        position: [f64; 3],
    },
    /// `feDistantLight` direction angles in degrees.
    Distant {
        /// Direction angle in the XY plane.
        azimuth: f64,
        /// Direction angle from the XY plane.
        elevation: f64,
    },
    /// `feSpotLight` position, target, and cone in device space.
    Spot {
        /// Light position `[x, y, z]`.
        position: [f64; 3],
        /// The point the light points at `[x, y, z]`.
        points_at: [f64; 3],
        /// Specular exponent controlling focus.
        exponent: f64,
        /// Optional cone half-angle limit in degrees.
        cone_angle: Option<f64>,
    },
}

/// A primitive operation with resolved device-space parameters.
#[derive(Debug, Clone, PartialEq)]
pub enum SvgFilterKind {
    /// `feImage`: draws of an image or element reference in device
    /// coordinates (Filter Effects 1 §9).
    Image {
        /// What the primitive draws over transparent black.
        content: SvgFilterContent,
    },
    /// `feFlood`: fill the subregion with one color (Filter Effects 1 §9.13).
    Flood {
        /// Flood color with `flood-opacity` premultiplied into alpha.
        color: Rgba,
    },
    /// `feGaussianBlur` (Filter Effects 1 §9.14).
    GaussianBlur {
        /// Horizontal standard deviation in device pixels.
        std_x: f64,
        /// Vertical standard deviation in device pixels.
        std_y: f64,
    },
    /// `feOffset` (Filter Effects 1 §9.15).
    Offset {
        /// Horizontal offset in device pixels.
        dx: f64,
        /// Vertical offset in device pixels.
        dy: f64,
    },
    /// `feMerge` (Filter Effects 1 §9.11).
    Merge {
        /// `feMergeNode` inputs composited bottom to top.
        inputs: Vec<SvgFilterInput>,
    },
    /// `feComposite` (Filter Effects 1 §9.9).
    Composite {
        /// Compositing operator.
        op: SvgCompositeOp,
        /// Arithmetic constants `k1..k4`.
        k: [f64; 4],
    },
    /// `feColorMatrix` (Filter Effects 1 §9.6), as a 5x4 row-major matrix.
    ColorMatrix {
        /// The 20 matrix entries.
        matrix: [f64; 20],
    },
    /// `feBlend` (Filter Effects 1 §9.7).
    Blend {
        /// Blend mode.
        mode: SvgBlendMode,
    },
    /// `feDropShadow` (Filter Effects 1 §9.12).
    DropShadow {
        /// Horizontal offset in device pixels.
        dx: f64,
        /// Vertical offset in device pixels.
        dy: f64,
        /// Horizontal blur deviation in device pixels.
        std_x: f64,
        /// Vertical blur deviation in device pixels.
        std_y: f64,
        /// Shadow color with `flood-opacity` premultiplied.
        color: Rgba,
    },
    /// `feTile` (Filter Effects 1 §9.17).
    Tile,
    /// `feComponentTransfer` (Filter Effects 1 §9.8).
    ComponentTransfer {
        /// Per-channel `[R, G, B, A]` transfer functions.
        functions: Box<[SvgTransferFn; 4]>,
    },
    /// `feMorphology` (Filter Effects 1 §9.16).
    Morphology {
        /// `dilate` when true, `erode` otherwise.
        dilate: bool,
        /// Horizontal radius in device pixels.
        radius_x: f64,
        /// Vertical radius in device pixels.
        radius_y: f64,
    },
    /// `feDiffuseLighting` (Filter Effects 1 §9.10).
    DiffuseLighting {
        /// Height scale applied to the alpha surface.
        surface_scale: f64,
        /// Diffuse reflection constant `kd`.
        diffuse_constant: f64,
        /// `lighting-color`.
        color: Rgba,
        /// The light source.
        light: SvgLightSource,
    },
    /// `feSpecularLighting` (Filter Effects 1 §10.2).
    SpecularLighting {
        /// Height scale applied to the alpha surface.
        surface_scale: f64,
        /// Specular reflection constant `ks`.
        specular_constant: f64,
        /// Specular exponent.
        specular_exponent: f64,
        /// `lighting-color`.
        color: Rgba,
        /// The light source.
        light: SvgLightSource,
    },
    /// `feTurbulence` (Filter Effects 1 §9.18), evaluated in user space.
    Turbulence {
        /// Base frequency on each axis, in device-space cycles.
        base_frequency: [f64; 2],
        /// Octave count.
        octaves: u32,
        /// Random seed.
        seed: i32,
        /// `fractalNoise` when true, `turbulence` otherwise.
        fractal_noise: bool,
    },
    /// `feDisplacementMap` (Filter Effects 1 §9.19).
    DisplacementMap {
        /// Displacement scale in device pixels.
        scale: f64,
        /// Channel index (0=R..3=A) selecting X displacement.
        x_channel: usize,
        /// Channel index (0=R..3=A) selecting Y displacement.
        y_channel: usize,
    },
    /// `feConvolveMatrix` (Filter Effects 1 §9.5).
    ConvolveMatrix {
        /// Kernel columns.
        order_x: usize,
        /// Kernel rows.
        order_y: usize,
        /// Row-major kernel values.
        kernel: Vec<f64>,
        /// Divisor applied to the kernel sum.
        divisor: f64,
        /// Bias added after division.
        bias: f64,
        /// Whether the alpha channel passes through unconvolved.
        preserve_alpha: bool,
    },
}

/// Units context mapping filter attribute values to device space.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FilterUnits {
    /// Device-space bounding box `[x, y, w, h]` of the filtered content.
    pub(crate) bbox: [f64; 4],
    /// Element user-space to device affine.
    pub(crate) tx: [f64; 6],
    /// User-space viewport `(width, height)` for percentages.
    pub(crate) viewport: (f64, f64),
    /// Whether coordinates are fractions of the object bounding box.
    pub(crate) object_bbox: bool,
}

impl FilterUnits {
    /// Device scale factors of the affine's rows.
    fn scales(&self) -> [f64; 2] {
        [self.tx[0].hypot(self.tx[2]), self.tx[1].hypot(self.tx[3])]
    }

    /// Resolves a scalar length (blur deviation, offset) on one axis.
    fn length(&self, value: f64, axis: usize) -> f64 {
        if self.object_bbox {
            value * self.bbox[2 + axis]
        } else {
            value * self.scales()[axis]
        }
    }

    /// Resolves an `[x, y, width, height]` region attribute set.
    fn region(&self, attrs: [Option<f64>; 4], default: [f64; 4]) -> [f64; 4] {
        let mut out = default;
        let scales = self.scales();
        for (index, attr) in attrs.into_iter().enumerate() {
            let Some(value) = attr else { continue };
            let axis = index % 2;
            if self.object_bbox {
                out[index] = if index < 2 {
                    self.bbox[axis] + value * self.bbox[2 + axis]
                } else {
                    value * self.bbox[2 + axis]
                };
            } else if index < 2 {
                let base = crate::svg_path::apply_affine(self.tx, 0.0, 0.0);
                let moved = crate::svg_path::apply_affine(
                    self.tx,
                    if axis == 0 { value } else { 0.0 },
                    if axis == 1 { value } else { 0.0 },
                );
                out[index] = base[axis] + (moved[axis] - base[axis]);
            } else {
                out[index] = value * scales[axis];
            }
        }
        out
    }

    /// Maps a user-space point into device space (for light positions).
    fn point(&self, x: f64, y: f64, z: f64) -> [f64; 3] {
        if self.object_bbox {
            let scales = self.scales();
            [
                self.bbox[0] + x * self.bbox[2],
                self.bbox[1] + y * self.bbox[3],
                z * f64::midpoint(scales[0], scales[1]),
            ]
        } else {
            let p = crate::svg_path::apply_affine(self.tx, x, y);
            let scales = self.scales();
            [p[0], p[1], z * f64::midpoint(scales[0], scales[1])]
        }
    }
}

/// Reads a possibly-percentage attribute value; percentages resolve against
/// the user-space viewport axis (or a bounding-box fraction in
/// `objectBoundingBox` units).
fn coord(node: &SvgNode<'_>, name: &str, units: &FilterUnits, axis: usize) -> Option<f64> {
    let raw = node.attribute(name)?.trim();
    if let Some(pct) = raw.strip_suffix('%') {
        let value = pct.trim().parse::<f64>().ok().filter(|v| v.is_finite())? / 100.0;
        return Some(if units.object_bbox {
            value
        } else {
            value * [units.viewport.0, units.viewport.1][axis]
        });
    }
    raw.trim_end_matches("px")
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
}

fn plain_number(node: &SvgNode<'_>, name: &str) -> Option<f64> {
    node.attribute(name)?
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
}

fn number_pair(node: &SvgNode<'_>, name: &str) -> Option<(f64, f64)> {
    let raw = node.attribute(name)?;
    let mut parts = raw
        .split([' ', ',', '\t', '\n', '\r'])
        .filter(|s| !s.is_empty());
    let first = parts
        .next()?
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())?;
    let second = match parts.next() {
        Some(token) => token.parse::<f64>().ok().filter(|v| v.is_finite())?,
        None => first,
    };
    parts.next().is_none().then_some((first, second))
}

fn number_list(raw: &str) -> Option<Vec<f64>> {
    let mut out = Vec::new();
    for token in raw
        .split([' ', ',', '\t', '\n', '\r'])
        .filter(|s| !s.is_empty())
    {
        out.push(token.parse::<f64>().ok().filter(|v| v.is_finite())?);
    }
    Some(out)
}

/// The primitives before the one being parsed.
struct Earlier<'a> {
    count: usize,
    /// `result` names; a later primitive replaces an earlier one.
    names: HashMap<&'a str, usize>,
}

impl Earlier<'_> {
    /// Spec: Filter Effects 1 §9.3 — a missing `in`, or one naming no earlier
    /// result, is the previous primitive's output, or `SourceGraphic` for the
    /// first primitive. `None` for the inputs this engine does not provide.
    fn input(&self, node: &SvgNode<'_>, name: &str) -> Option<SvgFilterInput> {
        let previous = match self.count.checked_sub(1) {
            Some(index) => SvgFilterInput::Primitive(index),
            None => SvgFilterInput::SourceGraphic,
        };
        Some(match node.attribute(name).map_or("", str::trim) {
            "SourceGraphic" => SvgFilterInput::SourceGraphic,
            "SourceAlpha" => SvgFilterInput::SourceAlpha,
            "BackgroundImage" | "BackgroundAlpha" | "FillPaint" | "StrokePaint" => return None,
            result => self
                .names
                .get(result)
                .map_or(previous, |index| SvgFilterInput::Primitive(*index)),
        })
    }
}

/// Keeps the primitives the last one reads, directly or not. Returns `None`
/// when one of those could not be parsed.
fn keep_read_primitives(
    mut parsed: Vec<Option<SvgFilterPrimitive>>,
) -> Option<Vec<SvgFilterPrimitive>> {
    let mut read = vec![false; parsed.len()];
    if let Some(last) = read.last_mut() {
        *last = true;
    }
    for index in (0..parsed.len()).rev() {
        if !read[index] {
            continue;
        }
        for input in parsed[index].as_ref()?.inputs() {
            if let SvgFilterInput::Primitive(earlier) = input {
                read[earlier] = true;
            }
        }
    }
    let mut moved = vec![0; parsed.len()];
    let mut kept = Vec::new();
    for (index, slot) in parsed.iter_mut().enumerate() {
        if !read[index] {
            continue;
        }
        moved[index] = kept.len();
        let mut primitive = slot.take()?;
        let renumber = |input: &mut SvgFilterInput| {
            if let SvgFilterInput::Primitive(earlier) = input {
                *earlier = moved[*earlier];
            }
        };
        renumber(&mut primitive.input);
        renumber(&mut primitive.input2);
        if let SvgFilterKind::Merge { inputs } = &mut primitive.kind {
            inputs.iter_mut().for_each(renumber);
        }
        kept.push(primitive);
    }
    Some(kept)
}

/// Resolves `color-interpolation-filters` on a node, defaulting to `default`.
fn interpolation(node: &SvgNode<'_>, default: bool) -> bool {
    match crate::svg_path::svg_prop(node, "color-interpolation-filters")
        .map(|v| v.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("linearrgb") => true,
        Some("srgb") => false,
        _ => default,
    }
}

/// Parses one `<filter>` element against the filtered content's geometry.
///
/// Returns `None` when the filter holds a primitive this engine cannot
/// evaluate; per Filter Effects 1 §5 the referencing element is then not
/// rendered, which the caller reports as unsupported instead of approximating.
pub(crate) fn parse_filter_graph(
    filter: &SvgNode<'_>,
    bbox: [f64; 4],
    tx: [f64; 6],
    viewport: (f64, f64),
    current_color: Rgba,
    image: FilterImage<'_>,
) -> Option<SvgFilterGraph> {
    let filter_units = FilterUnits {
        bbox,
        tx,
        viewport,
        object_bbox: filter.attribute("filterUnits").map(str::trim) != Some("userSpaceOnUse"),
    };
    let primitive_units = FilterUnits {
        object_bbox: filter.attribute("primitiveUnits").map(str::trim) == Some("objectBoundingBox"),
        ..filter_units
    };
    let default_region = [
        bbox[0] - 0.1 * bbox[2],
        bbox[1] - 0.1 * bbox[3],
        1.2 * bbox[2],
        1.2 * bbox[3],
    ];
    let region_attrs = region_attr_values(filter, &filter_units);
    let region = filter_units.region(region_attrs, default_region);
    if !(region[2] > 0.0 && region[3] > 0.0) || region.iter().any(|v| !v.is_finite()) {
        return Some(SvgFilterGraph {
            region: [0.0; 4],
            primitives: Vec::new(),
            linear_rgb: true,
        });
    }
    let linear_rgb = interpolation(filter, true);
    let mut parsed = Vec::new();
    let mut earlier = Earlier {
        count: 0,
        names: HashMap::new(),
    };
    for child in filter.children {
        if matches!(
            child.name,
            "animate" | "set" | "desc" | "title" | "metadata"
        ) {
            continue;
        }
        parsed.push(parse_node(
            child,
            &primitive_units,
            current_color,
            region,
            &earlier,
            image,
        ));
        if let Some(name) = child
            .attribute("result")
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            earlier.names.insert(name, earlier.count);
        }
        earlier.count += 1;
    }
    let primitives = keep_read_primitives(parsed)?;
    Some(SvgFilterGraph {
        region,
        primitives,
        linear_rgb,
    })
}

fn region_attr_values(node: &SvgNode<'_>, units: &FilterUnits) -> [Option<f64>; 4] {
    [
        coord(node, "x", units, 0),
        coord(node, "y", units, 1),
        coord(node, "width", units, 0),
        coord(node, "height", units, 1),
    ]
}

/// Parses one primitive element with its subregion and inputs.
fn parse_node(
    node: &SvgNode<'_>,
    units: &FilterUnits,
    current_color: Rgba,
    region: [f64; 4],
    earlier: &Earlier<'_>,
    image: FilterImage<'_>,
) -> Option<SvgFilterPrimitive> {
    let attrs = region_attr_values(node, units);
    let subregion = attrs
        .iter()
        .any(Option::is_some)
        .then(|| units.region(attrs, region));
    let kind = if node.name == "feImage" {
        SvgFilterKind::Image {
            content: image(node, subregion.unwrap_or(region))?,
        }
    } else {
        parse_primitive(node, units, current_color, earlier)?
    };
    Some(SvgFilterPrimitive {
        kind,
        subregion,
        input: earlier.input(node, "in")?,
        input2: earlier.input(node, "in2")?,
    })
}

fn parse_primitive(
    node: &SvgNode<'_>,
    units: &FilterUnits,
    current_color: Rgba,
    earlier: &Earlier<'_>,
) -> Option<SvgFilterKind> {
    match node.name {
        // Spec: Filter Effects 1 §9 — a lighting primitive needs a light source
        // and otherwise outputs transparent black.
        "feDiffuseLighting" | "feSpecularLighting"
            if !node.children.iter().any(|child| {
                matches!(
                    child.name,
                    "fePointLight" | "feDistantLight" | "feSpotLight"
                )
            }) =>
        {
            Some(SvgFilterKind::Flood {
                color: Rgba::new(0.0, 0.0, 0.0, 0.0),
            })
        }
        "feFlood" => Some(SvgFilterKind::Flood {
            color: flood_color(node, current_color),
        }),
        "feGaussianBlur" => {
            let (sx, sy) = number_pair(node, "stdDeviation").unwrap_or((0.0, 0.0));
            (sx >= 0.0 && sy >= 0.0).then(|| SvgFilterKind::GaussianBlur {
                std_x: units.length(sx, 0),
                std_y: units.length(sy, 1),
            })
        }
        "feOffset" => Some(SvgFilterKind::Offset {
            dx: units.length(plain_number(node, "dx").unwrap_or(0.0), 0),
            dy: units.length(plain_number(node, "dy").unwrap_or(0.0), 1),
        }),
        "feMerge" => Some(SvgFilterKind::Merge {
            inputs: node
                .children
                .iter()
                .filter(|child| child.name == "feMergeNode")
                .map(|child| earlier.input(child, "in"))
                .collect::<Option<_>>()?,
        }),
        "feComposite" => Some(parse_composite(node)),
        "feColorMatrix" => parse_color_matrix(node),
        "feBlend" => parse_blend(node),
        "feDropShadow" => {
            let (sx, sy) = number_pair(node, "stdDeviation").unwrap_or((2.0, 2.0));
            (sx >= 0.0 && sy >= 0.0).then(|| SvgFilterKind::DropShadow {
                dx: units.length(plain_number(node, "dx").unwrap_or(2.0), 0),
                dy: units.length(plain_number(node, "dy").unwrap_or(2.0), 1),
                std_x: units.length(sx, 0),
                std_y: units.length(sy, 1),
                color: flood_color(node, current_color),
            })
        }
        "feTile" => Some(SvgFilterKind::Tile),
        "feComponentTransfer" => Some(parse_component_transfer(node)),
        "feMorphology" => {
            let (rx, ry) = number_pair(node, "radius").unwrap_or((0.0, 0.0));
            (rx >= 0.0 && ry >= 0.0).then(|| SvgFilterKind::Morphology {
                dilate: node.attribute("operator").map(str::trim) == Some("dilate"),
                radius_x: units.length(rx, 0),
                radius_y: units.length(ry, 1),
            })
        }
        "feDiffuseLighting" => {
            let light = parse_light(node, units)?;
            let diffuse_constant = plain_number(node, "diffuseConstant")
                .filter(|v| *v >= 0.0)
                .unwrap_or(1.0);
            Some(SvgFilterKind::DiffuseLighting {
                surface_scale: plain_number(node, "surfaceScale").unwrap_or(1.0),
                diffuse_constant,
                color: lighting_color(node, current_color),
                light,
            })
        }
        "feSpecularLighting" => {
            let light = parse_light(node, units)?;
            Some(SvgFilterKind::SpecularLighting {
                surface_scale: plain_number(node, "surfaceScale").unwrap_or(1.0),
                specular_constant: plain_number(node, "specularConstant")
                    .filter(|v| *v >= 0.0)
                    .unwrap_or(1.0),
                specular_exponent: plain_number(node, "specularExponent")
                    .map_or(1.0, |v| v.clamp(1.0, 128.0)),
                color: lighting_color(node, current_color),
                light,
            })
        }
        "feTurbulence" => parse_turbulence(node, units),
        "feDisplacementMap" => Some(SvgFilterKind::DisplacementMap {
            scale: units.length(plain_number(node, "scale").unwrap_or(0.0), 0),
            x_channel: channel_index(node.attribute("xChannelSelector")),
            y_channel: channel_index(node.attribute("yChannelSelector")),
        }),
        "feConvolveMatrix" => parse_convolve(node),
        _ => None,
    }
}

fn parse_composite(node: &SvgNode<'_>) -> SvgFilterKind {
    let op = match node.attribute("operator").map(str::trim) {
        Some("in") => SvgCompositeOp::In,
        Some("out") => SvgCompositeOp::Out,
        Some("atop") => SvgCompositeOp::Atop,
        Some("xor") => SvgCompositeOp::Xor,
        Some("arithmetic") => SvgCompositeOp::Arithmetic,
        _ => SvgCompositeOp::Over,
    };
    SvgFilterKind::Composite {
        op,
        k: [
            plain_number(node, "k1").unwrap_or(0.0),
            plain_number(node, "k2").unwrap_or(0.0),
            plain_number(node, "k3").unwrap_or(0.0),
            plain_number(node, "k4").unwrap_or(0.0),
        ],
    }
}

fn parse_blend(node: &SvgNode<'_>) -> Option<SvgFilterKind> {
    let mode = match node.attribute("mode").map(str::trim) {
        None | Some("normal") => SvgBlendMode::Normal,
        Some("multiply") => SvgBlendMode::Multiply,
        Some("screen") => SvgBlendMode::Screen,
        Some("darken") => SvgBlendMode::Darken,
        Some("lighten") => SvgBlendMode::Lighten,
        Some(_) => return None,
    };
    Some(SvgFilterKind::Blend { mode })
}

fn parse_color_matrix(node: &SvgNode<'_>) -> Option<SvgFilterKind> {
    let kind = node.attribute("type").map_or("matrix", str::trim);
    let values = node.attribute("values");
    let matrix = match kind {
        "matrix" => {
            let list = match values {
                Some(raw) => number_list(raw)?,
                None => {
                    return Some(SvgFilterKind::ColorMatrix {
                        matrix: identity_matrix(),
                    });
                }
            };
            let as_array: [f64; 20] = list.try_into().ok()?;
            as_array
        }
        "saturate" => saturate_matrix(
            values
                .and_then(|raw| raw.trim().parse::<f64>().ok())
                .unwrap_or(1.0),
        ),
        "hueRotate" => hue_rotate_matrix(
            values
                .and_then(|raw| raw.trim().parse::<f64>().ok())
                .unwrap_or(0.0),
        ),
        "luminanceToAlpha" => {
            let mut m = [0.0; 20];
            m[15] = 0.2126;
            m[16] = 0.7152;
            m[17] = 0.0722;
            m
        }
        _ => return None,
    };
    Some(SvgFilterKind::ColorMatrix { matrix })
}

fn identity_matrix() -> [f64; 20] {
    let mut m = [0.0; 20];
    m[0] = 1.0;
    m[6] = 1.0;
    m[12] = 1.0;
    m[18] = 1.0;
    m
}

/// Spec: Filter Effects 1 §9.6 — the saturate matrix.
fn saturate_matrix(s: f64) -> [f64; 20] {
    [
        0.213 + 0.787 * s,
        0.715 - 0.715 * s,
        0.072 - 0.072 * s,
        0.0,
        0.0,
        0.213 - 0.213 * s,
        0.715 + 0.285 * s,
        0.072 - 0.072 * s,
        0.0,
        0.0,
        0.213 - 0.213 * s,
        0.715 - 0.715 * s,
        0.072 + 0.928 * s,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        1.0,
        0.0,
    ]
}

/// Spec: Filter Effects 1 §9.6 — the hueRotate matrix for `degrees`.
fn hue_rotate_matrix(degrees: f64) -> [f64; 20] {
    let (sin, cos) = degrees.to_radians().sin_cos();
    [
        0.213 + cos * 0.787 - sin * 0.213,
        0.715 - cos * 0.715 - sin * 0.715,
        0.072 - cos * 0.072 + sin * 0.928,
        0.0,
        0.0,
        0.213 - cos * 0.213 + sin * 0.143,
        0.715 + cos * 0.285 + sin * 0.140,
        0.072 - cos * 0.072 - sin * 0.283,
        0.0,
        0.0,
        0.213 - cos * 0.213 - sin * 0.787,
        0.715 - cos * 0.715 + sin * 0.715,
        0.072 + cos * 0.928 + sin * 0.072,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        1.0,
        0.0,
    ]
}

fn parse_component_transfer(node: &SvgNode<'_>) -> SvgFilterKind {
    let mut functions = Box::new([
        SvgTransferFn::Identity,
        SvgTransferFn::Identity,
        SvgTransferFn::Identity,
        SvgTransferFn::Identity,
    ]);
    for child in node.children {
        let slot = match child.name {
            "feFuncR" => 0,
            "feFuncG" => 1,
            "feFuncB" => 2,
            "feFuncA" => 3,
            _ => continue,
        };
        functions[slot] = parse_transfer_fn(child);
    }
    SvgFilterKind::ComponentTransfer { functions }
}

fn parse_transfer_fn(node: &SvgNode<'_>) -> SvgTransferFn {
    let table = || {
        node.attribute("tableValues")
            .and_then(number_list)
            .unwrap_or_default()
    };
    match node.attribute("type").map(str::trim) {
        Some("table") => SvgTransferFn::Table(table()),
        Some("discrete") => SvgTransferFn::Discrete(table()),
        Some("linear") => SvgTransferFn::Linear {
            slope: plain_number(node, "slope").unwrap_or(1.0),
            intercept: plain_number(node, "intercept").unwrap_or(0.0),
        },
        Some("gamma") => SvgTransferFn::Gamma {
            amplitude: plain_number(node, "amplitude").unwrap_or(1.0),
            exponent: plain_number(node, "exponent").unwrap_or(1.0),
            offset: plain_number(node, "offset").unwrap_or(0.0),
        },
        _ => SvgTransferFn::Identity,
    }
}

fn parse_turbulence(node: &SvgNode<'_>, units: &FilterUnits) -> Option<SvgFilterKind> {
    let (fx, fy) = number_pair(node, "baseFrequency").unwrap_or((0.0, 0.0));
    if fx < 0.0 || fy < 0.0 {
        return None;
    }
    let scales = units.scales();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let octaves = plain_number(node, "numOctaves")
        .unwrap_or(1.0)
        .clamp(0.0, 10.0) as u32;
    #[allow(clippy::cast_possible_truncation)]
    let seed = plain_number(node, "seed").unwrap_or(0.0).trunc() as i32;
    Some(SvgFilterKind::Turbulence {
        base_frequency: [fx / scales[0].max(1e-9), fy / scales[1].max(1e-9)],
        octaves,
        seed,
        fractal_noise: node.attribute("type").map(str::trim) == Some("fractalNoise"),
    })
}

fn parse_convolve(node: &SvgNode<'_>) -> Option<SvgFilterKind> {
    let (ox, oy) = number_pair(node, "order").unwrap_or((3.0, 3.0));
    if !(ox >= 1.0 && oy >= 1.0 && ox <= 64.0 && oy <= 64.0) {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (order_x, order_y) = (ox.trunc() as usize, oy.trunc() as usize);
    let kernel = node
        .attribute("kernelMatrix")
        .and_then(number_list)
        .filter(|list| list.len() == order_x * order_y)?;
    let sum: f64 = kernel.iter().sum();
    let divisor = plain_number(node, "divisor")
        .filter(|v| *v != 0.0)
        .unwrap_or(if sum == 0.0 { 1.0 } else { sum });
    Some(SvgFilterKind::ConvolveMatrix {
        order_x,
        order_y,
        kernel,
        divisor,
        bias: plain_number(node, "bias").unwrap_or(0.0),
        preserve_alpha: node.attribute("preserveAlpha").map(str::trim) == Some("true"),
    })
}

fn channel_index(raw: Option<&str>) -> usize {
    match raw.map(str::trim) {
        Some("R") => 0,
        Some("G") => 1,
        Some("B") => 2,
        _ => 3,
    }
}

fn parse_light(node: &SvgNode<'_>, units: &FilterUnits) -> Option<SvgLightSource> {
    if !matches!(
        node.attribute("in").map(str::trim),
        None | Some("SourceGraphic" | "SourceAlpha")
    ) {
        return None;
    }
    let mut light = None;
    for child in node.children {
        let parsed = match child.name {
            "fePointLight" => SvgLightSource::Point {
                position: units.point(
                    plain_number(child, "x").unwrap_or(0.0),
                    plain_number(child, "y").unwrap_or(0.0),
                    plain_number(child, "z").unwrap_or(0.0),
                ),
            },
            "feDistantLight" => SvgLightSource::Distant {
                azimuth: plain_number(child, "azimuth").unwrap_or(0.0),
                elevation: plain_number(child, "elevation").unwrap_or(0.0),
            },
            "feSpotLight" => SvgLightSource::Spot {
                position: units.point(
                    plain_number(child, "x").unwrap_or(0.0),
                    plain_number(child, "y").unwrap_or(0.0),
                    plain_number(child, "z").unwrap_or(0.0),
                ),
                points_at: units.point(
                    plain_number(child, "pointsAtX").unwrap_or(0.0),
                    plain_number(child, "pointsAtY").unwrap_or(0.0),
                    plain_number(child, "pointsAtZ").unwrap_or(0.0),
                ),
                exponent: plain_number(child, "specularExponent").unwrap_or(1.0),
                cone_angle: plain_number(child, "limitingConeAngle"),
            },
            _ => continue,
        };
        if light.is_some() {
            return None;
        }
        light = Some(parsed);
    }
    light
}

fn flood_color(node: &SvgNode<'_>, current_color: Rgba) -> Rgba {
    let mut color = crate::svg_path::svg_prop(node, "flood-color")
        .and_then(|raw| crate::svg_path::parse_svg_color(raw, current_color))
        .unwrap_or(Rgba::BLACK);
    let opacity = crate::svg_path::svg_prop(node, "flood-opacity")
        .and_then(parse_opacity)
        .unwrap_or(1.0);
    #[allow(clippy::cast_possible_truncation)]
    {
        color.a *= opacity as f32;
    }
    color
}

fn lighting_color(node: &SvgNode<'_>, current_color: Rgba) -> Rgba {
    crate::svg_path::svg_prop(node, "lighting-color")
        .and_then(|raw| crate::svg_path::parse_svg_color(raw, current_color))
        .unwrap_or(Rgba::WHITE)
}

fn parse_opacity(raw: &str) -> Option<f64> {
    let raw = raw.trim();
    let value = if let Some(pct) = raw.strip_suffix('%') {
        pct.trim().parse::<f64>().ok()? / 100.0
    } else {
        raw.parse::<f64>().ok()?
    };
    value.is_finite().then_some(value.clamp(0.0, 1.0))
}

/// The graph that turns rendered mask content into coverage: its alpha becomes
/// the luminance of the content over black, over `region`.
///
/// Spec: CSS Masking 1 §7.1 — luminance times alpha, in sRGB.
pub(crate) fn luminance_mask_graph(region: [f64; 4]) -> SvgFilterGraph {
    let primitive = |kind, input| SvgFilterPrimitive {
        kind,
        subregion: None,
        input,
        input2: SvgFilterInput::SourceGraphic,
    };
    let mut matrix = [0.0; 20];
    for channel in 0..3 {
        matrix[channel * 5 + 4] = 1.0;
    }
    matrix[15..18].copy_from_slice(&[0.2126, 0.7152, 0.0722]);
    SvgFilterGraph {
        region,
        primitives: vec![
            primitive(
                SvgFilterKind::Flood { color: Rgba::BLACK },
                SvgFilterInput::SourceGraphic,
            ),
            primitive(
                SvgFilterKind::Merge {
                    inputs: vec![SvgFilterInput::Primitive(0), SvgFilterInput::SourceGraphic],
                },
                SvgFilterInput::SourceGraphic,
            ),
            primitive(
                SvgFilterKind::ColorMatrix { matrix },
                SvgFilterInput::Primitive(1),
            ),
        ],
        linear_rgb: false,
    }
}

/// Builds the graph one CSS filter function stands for, applied to content
/// painting inside `source` (`[x, y, width, height]` in device space).
///
/// Spec: Filter Effects 1 §13. The shorthands run in sRGB, and their region is
/// large enough to hold all of the output.
pub(crate) fn filter_function_graph(
    function: &ResolvedFilter,
    source: [f64; 4],
    tx: [f64; 6],
) -> SvgFilterGraph {
    let units = FilterUnits {
        bbox: source,
        tx,
        viewport: (0.0, 0.0),
        object_bbox: false,
    };
    let rgb = |function: SvgTransferFn| SvgFilterKind::ComponentTransfer {
        functions: Box::new([
            function.clone(),
            function.clone(),
            function,
            SvgTransferFn::Identity,
        ]),
    };
    let linear = |slope, intercept| SvgTransferFn::Linear { slope, intercept };
    let mut region = source;
    // Three box passes reach just under three deviations (§9.11).
    let mut grow = |dx: f64, dy: f64, std_x: f64, std_y: f64| {
        let (reach_x, reach_y) = (3.0 * std_x + 1.0, 3.0 * std_y + 1.0);
        region[0] += (dx - reach_x).min(0.0);
        region[1] += (dy - reach_y).min(0.0);
        region[2] += (dx - reach_x).min(0.0).abs() + (dx + reach_x).max(0.0);
        region[3] += (dy - reach_y).min(0.0).abs() + (dy + reach_y).max(0.0);
    };
    let kind = match *function {
        ResolvedFilter::Blur(radius) => {
            let (std_x, std_y) = (units.length(radius, 0), units.length(radius, 1));
            grow(0.0, 0.0, std_x, std_y);
            SvgFilterKind::GaussianBlur { std_x, std_y }
        }
        ResolvedFilter::DropShadow {
            dx,
            dy,
            blur,
            color,
        } => {
            let (dx, dy) = (units.length(dx, 0), units.length(dy, 1));
            let (std_x, std_y) = (units.length(blur, 0), units.length(blur, 1));
            grow(dx, dy, std_x, std_y);
            SvgFilterKind::DropShadow {
                dx,
                dy,
                std_x,
                std_y,
                color,
            }
        }
        ResolvedFilter::Brightness(amount) => rgb(linear(amount, 0.0)),
        ResolvedFilter::Contrast(amount) => rgb(linear(amount, 0.5 - 0.5 * amount)),
        ResolvedFilter::Invert(amount) => rgb(SvgTransferFn::Table(vec![amount, 1.0 - amount])),
        ResolvedFilter::Opacity(amount) => SvgFilterKind::ComponentTransfer {
            functions: Box::new([
                SvgTransferFn::Identity,
                SvgTransferFn::Identity,
                SvgTransferFn::Identity,
                linear(amount, 0.0),
            ]),
        },
        ResolvedFilter::Grayscale(amount) => SvgFilterKind::ColorMatrix {
            matrix: blend_to_identity(
                [
                    [0.2126, 0.7152, 0.0722],
                    [0.2126, 0.7152, 0.0722],
                    [0.2126, 0.7152, 0.0722],
                ],
                amount,
            ),
        },
        ResolvedFilter::Sepia(amount) => SvgFilterKind::ColorMatrix {
            matrix: blend_to_identity(
                [
                    [0.393, 0.769, 0.189],
                    [0.349, 0.686, 0.168],
                    [0.272, 0.534, 0.131],
                ],
                amount,
            ),
        },
        ResolvedFilter::Saturate(amount) => SvgFilterKind::ColorMatrix {
            matrix: saturate_matrix(amount),
        },
        ResolvedFilter::HueRotate(degrees) => SvgFilterKind::ColorMatrix {
            matrix: hue_rotate_matrix(degrees),
        },
        ResolvedFilter::Url(_) => SvgFilterKind::Offset { dx: 0.0, dy: 0.0 },
    };
    SvgFilterGraph {
        region,
        primitives: vec![SvgFilterPrimitive {
            kind,
            subregion: None,
            input: SvgFilterInput::SourceGraphic,
            input2: SvgFilterInput::SourceGraphic,
        }],
        linear_rgb: false,
    }
}

/// Interpolates from the identity matrix to the RGB matrix `full`.
fn blend_to_identity(full: [[f64; 3]; 3], amount: f64) -> [f64; 20] {
    let mut matrix = identity_matrix();
    for (row, values) in full.iter().enumerate() {
        for (column, value) in values.iter().enumerate() {
            let cell = &mut matrix[row * 5 + column];
            *cell += (value - *cell) * amount;
        }
    }
    matrix
}
