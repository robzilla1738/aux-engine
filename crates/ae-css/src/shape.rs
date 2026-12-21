#![allow(clippy::too_many_lines, clippy::question_mark, clippy::similar_names)]

//! CSS Shapes Level 1 value parsing: `<shape-outside>`, `<basic-shape>`
//! (`circle()`, `ellipse()`, `inset()`, `polygon()`, `rect()`, `xywh()`),
//! `<shape-box>`, and `shape-margin`.
//!
//! Spec: CSS Shapes Module Level 1 §§3–6 (basic shapes, shape boxes,
//! `shape-outside`, `shape-margin`). Shape images (`url()`, linear and
//! repeating-linear gradients) are accepted structurally and resolved by the
//! layout engine; unimplemented image functions and basic-shape syntax are
//! rejected instead of being approximated.

use crate::parser::ComponentValue;
use crate::tokenizer::Token;
use crate::values::{LengthPercentage, LengthUnit};

/// A `<shape-box>` keyword. Spec: CSS Shapes 1 §5.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeBox {
    MarginBox,
    BorderBox,
    PaddingBox,
    ContentBox,
    /// Tentative `half-border-box` value: the box midway between the padding
    /// box and the border box (WPT css-shapes tentative tests).
    HalfBorderBox,
}

impl ShapeBox {
    /// Parses a shape-box keyword case-insensitively.
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "margin-box" => Some(Self::MarginBox),
            "border-box" => Some(Self::BorderBox),
            "padding-box" => Some(Self::PaddingBox),
            "content-box" => Some(Self::ContentBox),
            "half-border-box" => Some(Self::HalfBorderBox),
            _ => None,
        }
    }

    /// Canonical serialization keyword.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MarginBox => "margin-box",
            Self::BorderBox => "border-box",
            Self::PaddingBox => "padding-box",
            Self::ContentBox => "content-box",
            Self::HalfBorderBox => "half-border-box",
        }
    }
}

/// A resolved `shape-outside` value.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum ShapeOutside {
    None,
    /// A `<shape-box>` keyword alone: the shape follows that box's edges and
    /// border-radius curvature (CSS Shapes 1 §5).
    Box(ShapeBox),
    /// A basic shape resolved against its reference box (default margin-box).
    Shape {
        basic: BasicShape,
        reference: ShapeBox,
    },
    /// An `<image>` float area: the alpha channel above
    /// `shape-image-threshold` defines the shape (CSS Shapes 1 §4, §6.1).
    Image,
}

/// SVG fill rule accepted by `polygon()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillRule {
    NonZero,
    EvenOdd,
}

impl FillRule {
    fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "nonzero" => Some(Self::NonZero),
            "evenodd" => Some(Self::EvenOdd),
            _ => None,
        }
    }
}

/// `<radial-extent>` keyword accepted by `circle()`/`ellipse()` radii.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RadialExtent {
    ClosestSide,
    FarthestSide,
    ClosestCorner,
    FarthestCorner,
}

impl RadialExtent {
    fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "closest-side" => Some(Self::ClosestSide),
            "farthest-side" => Some(Self::FarthestSide),
            "closest-corner" => Some(Self::ClosestCorner),
            "farthest-corner" => Some(Self::FarthestCorner),
            _ => None,
        }
    }
}

/// One `circle()`/`ellipse()` radius.
#[derive(Debug, Clone, PartialEq)]
pub enum ShapeRadius {
    LengthPercentage(LengthPercentage),
    Extent(RadialExtent),
}

/// One axis of a `<position>` value.
#[derive(Debug, Clone, PartialEq)]
pub struct PositionAxis {
    /// Offset is measured from the end edge (`right`/`bottom`) rather than the
    /// start edge (`left`/`top`).
    pub from_end: bool,
    /// Offset from the selected edge; `center` is 50% from the start.
    pub offset: LengthPercentage,
}

/// A `<position>` value (CSS Values 4 §3.1).
#[derive(Debug, Clone, PartialEq)]
pub struct ShapePosition {
    pub x: PositionAxis,
    pub y: PositionAxis,
}

/// A `<border-radius>` shorthand resolved to four corner radii.
/// Corner order is top-left, top-right, bottom-right, bottom-left.
#[derive(Debug, Clone, PartialEq)]
pub struct BorderRadius {
    pub horizontal: [LengthPercentage; 4],
    pub vertical: [LengthPercentage; 4],
}

/// One `rect()` edge (`<length-percentage> | auto`).
#[derive(Debug, Clone, PartialEq)]
pub enum RectEdge {
    Auto,
    LengthPercentage(LengthPercentage),
}

/// One command of a flattened `path()` or `shape()` shape. Commands carry
/// CSS length-percentage coordinates so layout resolves percentages against
/// the reference box before flattening curves and arcs to a polygon.
///
/// Spec: SVG 1.1 §8.3 (path data) and CSS Shapes 2 §2 (`shape()`).
#[derive(Debug, Clone, PartialEq)]
pub enum PathCommand {
    /// Move current point (and start of subpath).
    MoveTo {
        x: LengthPercentage,
        y: LengthPercentage,
        relative: bool,
    },
    /// Line to point.
    LineTo {
        x: LengthPercentage,
        y: LengthPercentage,
        relative: bool,
    },
    /// Horizontal line to x coordinate.
    HLineTo { x: LengthPercentage, relative: bool },
    /// Vertical line to y coordinate.
    VLineTo { y: LengthPercentage, relative: bool },
    /// Cubic Bézier curve.
    CubicTo {
        c1: (LengthPercentage, LengthPercentage),
        c2: (LengthPercentage, LengthPercentage),
        x: LengthPercentage,
        y: LengthPercentage,
        relative: bool,
    },
    /// Quadratic Bézier curve.
    QuadTo {
        c: (LengthPercentage, LengthPercentage),
        x: LengthPercentage,
        y: LengthPercentage,
        relative: bool,
    },
    /// Elliptical arc.
    ArcTo {
        rx: LengthPercentage,
        ry: LengthPercentage,
        rotation_deg: f64,
        large: bool,
        sweep: bool,
        x: LengthPercentage,
        y: LengthPercentage,
        relative: bool,
    },
    /// Close the current subpath back to its initial point.
    Close,
}

/// A `<basic-shape>` (CSS Shapes 1 §3.1).
#[derive(Debug, Clone, PartialEq)]
pub enum BasicShape {
    Inset {
        top: LengthPercentage,
        right: LengthPercentage,
        bottom: LengthPercentage,
        left: LengthPercentage,
        radius: Option<BorderRadius>,
    },
    Circle {
        radius: ShapeRadius,
        center: ShapePosition,
    },
    Ellipse {
        rx: ShapeRadius,
        ry: ShapeRadius,
        center: ShapePosition,
    },
    Polygon {
        fill_rule: FillRule,
        vertices: Vec<(LengthPercentage, LengthPercentage)>,
    },
    /// `rect(top right bottom left [round radius])`; each side is a coordinate
    /// from the top/left edge of the reference box.
    Rect {
        top: RectEdge,
        right: RectEdge,
        bottom: RectEdge,
        left: RectEdge,
        radius: Option<BorderRadius>,
    },
    /// `xywh(x y width height [round radius])`.
    Xywh {
        x: LengthPercentage,
        y: LengthPercentage,
        width: LengthPercentage,
        height: LengthPercentage,
        radius: Option<BorderRadius>,
    },
    /// `path(...)` or `shape(...)`; flattened to a polygon at used-value time.
    Path {
        fill_rule: FillRule,
        commands: Vec<PathCommand>,
    },
}

fn zero_lp() -> LengthPercentage {
    LengthPercentage::Length(0.0, LengthUnit::Px)
}

fn items(values: &[ComponentValue]) -> Vec<&ComponentValue> {
    values
        .iter()
        .filter(|value| !matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect()
}

fn ident(cv: &ComponentValue) -> Option<&str> {
    match cv {
        ComponentValue::PreservedToken(Token::Ident(name)) => Some(name.as_str()),
        _ => None,
    }
}

fn is_ident(cv: &ComponentValue, keyword: &str) -> bool {
    ident(cv).is_some_and(|name| name.eq_ignore_ascii_case(keyword))
}

fn parse_lp(cv: &ComponentValue) -> Option<LengthPercentage> {
    LengthPercentage::parse(std::slice::from_ref(cv)).ok()
}

fn lp_non_negative(lp: &LengthPercentage) -> bool {
    match lp {
        LengthPercentage::Length(value, _) | LengthPercentage::Percentage(value) => {
            value.is_finite() && *value >= 0.0
        }
        LengthPercentage::Calc(_) => true,
    }
}

fn parse_radius_item(cv: &ComponentValue) -> Option<ShapeRadius> {
    if let Some(name) = ident(cv) {
        return RadialExtent::from_ident(name).map(ShapeRadius::Extent);
    }
    let lp = parse_lp(cv)?;
    lp_non_negative(&lp).then_some(ShapeRadius::LengthPercentage(lp))
}

fn is_vertical_keyword(cv: &ComponentValue) -> bool {
    is_ident(cv, "top") || is_ident(cv, "bottom")
}

fn is_horizontal_keyword(cv: &ComponentValue) -> bool {
    is_ident(cv, "left") || is_ident(cv, "right")
}

fn parse_axis(cv: &ComponentValue, is_x: bool) -> Option<PositionAxis> {
    if let Some(name) = ident(cv) {
        let lower = name.to_ascii_lowercase();
        return match (is_x, lower.as_str()) {
            (_, "center") => Some(PositionAxis {
                from_end: false,
                offset: LengthPercentage::Percentage(50.0),
            }),
            (true, "left") | (false, "top") => Some(PositionAxis {
                from_end: false,
                offset: zero_lp(),
            }),
            (true, "right") | (false, "bottom") => Some(PositionAxis {
                from_end: true,
                offset: zero_lp(),
            }),
            _ => None,
        };
    }
    Some(PositionAxis {
        from_end: false,
        offset: parse_lp(cv)?,
    })
}

fn parse_position(items: &[&ComponentValue]) -> Option<ShapePosition> {
    match items {
        [only] => {
            if is_vertical_keyword(only) {
                Some(ShapePosition {
                    x: PositionAxis {
                        from_end: false,
                        offset: LengthPercentage::Percentage(50.0),
                    },
                    y: parse_axis(only, false)?,
                })
            } else {
                Some(ShapePosition {
                    x: parse_axis(only, true)?,
                    y: PositionAxis {
                        from_end: false,
                        offset: LengthPercentage::Percentage(50.0),
                    },
                })
            }
        }
        [first, second] => {
            let swap = is_vertical_keyword(first) || is_horizontal_keyword(second);
            let (x_item, y_item) = if swap {
                (*second, *first)
            } else {
                (*first, *second)
            };
            Some(ShapePosition {
                x: parse_axis(x_item, true)?,
                y: parse_axis(y_item, false)?,
            })
        }
        // CSS Values 4 §3.1: the three-value position syntax is not part of
        // the current <position> grammar; four values pair each edge keyword
        // with its offset.
        [first_edge, first_offset, second_edge, second_offset] => {
            let mut position = ShapePosition {
                x: PositionAxis {
                    from_end: false,
                    offset: LengthPercentage::Percentage(50.0),
                },
                y: PositionAxis {
                    from_end: false,
                    offset: LengthPercentage::Percentage(50.0),
                },
            };
            let mut saw_x = false;
            let mut saw_y = false;
            for (edge, offset) in [(first_edge, first_offset), (second_edge, second_offset)] {
                let name = ident(edge)?;
                if is_ident(edge, "center") {
                    return None;
                }
                let offset = parse_lp(offset)?;
                let is_x = name.eq_ignore_ascii_case("left") || name.eq_ignore_ascii_case("right");
                let is_y = name.eq_ignore_ascii_case("top") || name.eq_ignore_ascii_case("bottom");
                if !is_x && !is_y {
                    return None;
                }
                let axis = PositionAxis {
                    from_end: name.eq_ignore_ascii_case("right")
                        || name.eq_ignore_ascii_case("bottom"),
                    offset,
                };
                if is_x {
                    if saw_x {
                        return None;
                    }
                    saw_x = true;
                    position.x = axis;
                } else {
                    if saw_y {
                        return None;
                    }
                    saw_y = true;
                    position.y = axis;
                }
            }
            (saw_x && saw_y).then_some(position)
        }
        _ => None,
    }
}

fn expand_four(values: &[LengthPercentage]) -> Option<[LengthPercentage; 4]> {
    match values {
        [a] => Some([a.clone(), a.clone(), a.clone(), a.clone()]),
        [a, b] => Some([a.clone(), b.clone(), a.clone(), b.clone()]),
        [a, b, c] => Some([a.clone(), b.clone(), c.clone(), b.clone()]),
        [a, b, c, d] => Some([a.clone(), b.clone(), c.clone(), d.clone()]),
        _ => None,
    }
}

fn parse_radius_list(items: &[&ComponentValue]) -> Option<[LengthPercentage; 4]> {
    if items.is_empty() || items.len() > 4 {
        return None;
    }
    let mut values = Vec::with_capacity(items.len());
    for item in items {
        let lp = parse_lp(item)?;
        if !lp_non_negative(&lp) {
            return None;
        }
        values.push(lp);
    }
    expand_four(&values)
}

/// Parses an optional `round <border-radius>` suffix from the start of
/// `items`. Returns the parsed radius and the number of consumed items.
fn parse_round_prefix(items: &[&ComponentValue]) -> Option<(Option<BorderRadius>, usize)> {
    let Some(first) = items.first() else {
        return Some((None, 0));
    };
    if !is_ident(first, "round") {
        return Some((None, 0));
    }
    let rest = &items[1..];
    if rest.is_empty() {
        return None;
    }
    let mut slash = None;
    for (index, item) in rest.iter().enumerate() {
        if matches!(item, ComponentValue::PreservedToken(Token::Delim('/'))) {
            if slash.is_some() {
                return None;
            }
            slash = Some(index);
        }
    }
    let (horizontal_items, vertical_items) = match slash {
        Some(index) => (&rest[..index], &rest[index + 1..]),
        None => (rest, rest),
    };
    let horizontal = parse_radius_list(horizontal_items)?;
    let vertical = parse_radius_list(vertical_items)?;
    Some((
        Some(BorderRadius {
            horizontal,
            vertical,
        }),
        items.len(),
    ))
}

fn parse_circle(args: &[&ComponentValue]) -> Option<BasicShape> {
    let at = args.iter().position(|item| is_ident(item, "at"));
    let (radius_items, position_items) = match at {
        Some(index) => (&args[..index], Some(&args[index + 1..])),
        None => (args, None),
    };
    let radius = match radius_items {
        [] => ShapeRadius::Extent(RadialExtent::ClosestSide),
        [only] => parse_radius_item(only)?,
        _ => return None,
    };
    let center = parse_center(position_items)?;
    Some(BasicShape::Circle { radius, center })
}

fn parse_ellipse(args: &[&ComponentValue]) -> Option<BasicShape> {
    let at = args.iter().position(|item| is_ident(item, "at"));
    let (radius_items, position_items) = match at {
        Some(index) => (&args[..index], Some(&args[index + 1..])),
        None => (args, None),
    };
    let (rx, ry) = match radius_items {
        [] => (
            ShapeRadius::Extent(RadialExtent::ClosestSide),
            ShapeRadius::Extent(RadialExtent::ClosestSide),
        ),
        [x, y] => (parse_radius_item(x)?, parse_radius_item(y)?),
        _ => return None,
    };
    let center = parse_center(position_items)?;
    Some(BasicShape::Ellipse { rx, ry, center })
}

fn parse_center(position_items: Option<&[&ComponentValue]>) -> Option<ShapePosition> {
    let center = match position_items {
        None => ShapePosition {
            x: PositionAxis {
                from_end: false,
                offset: LengthPercentage::Percentage(50.0),
            },
            y: PositionAxis {
                from_end: false,
                offset: LengthPercentage::Percentage(50.0),
            },
        },
        Some([]) => return None,
        Some(items) => parse_position(items)?,
    };
    Some(center)
}

fn parse_inset(args: &[&ComponentValue]) -> Option<BasicShape> {
    let round = args.iter().position(|item| is_ident(item, "round"));
    let (offset_items, radius_items) = match round {
        Some(index) => (&args[..index], Some(&args[index..])),
        None => (args, None),
    };
    if offset_items.is_empty() || offset_items.len() > 4 {
        return None;
    }
    let mut offsets = Vec::with_capacity(offset_items.len());
    for item in offset_items {
        offsets.push(parse_lp(item)?);
    }
    let offsets = expand_four(&offsets)?;
    let radius = match radius_items {
        None => None,
        Some(items) => parse_round_prefix(items)?.0,
    };
    Some(BasicShape::Inset {
        top: offsets[0].clone(),
        right: offsets[1].clone(),
        bottom: offsets[2].clone(),
        left: offsets[3].clone(),
        radius,
    })
}

fn parse_rect(args: &[&ComponentValue]) -> Option<BasicShape> {
    let round = args.iter().position(|item| is_ident(item, "round"));
    let (edge_items, radius_items) = match round {
        Some(index) => (&args[..index], Some(&args[index..])),
        None => (args, None),
    };
    let [top, right, bottom, left] = edge_items else {
        return None;
    };
    let parse_edge = |item: &ComponentValue| -> Option<RectEdge> {
        if is_ident(item, "auto") {
            return Some(RectEdge::Auto);
        }
        Some(RectEdge::LengthPercentage(parse_lp(item)?))
    };
    let radius = match radius_items {
        None => None,
        Some(items) => parse_round_prefix(items)?.0,
    };
    Some(BasicShape::Rect {
        top: parse_edge(top)?,
        right: parse_edge(right)?,
        bottom: parse_edge(bottom)?,
        left: parse_edge(left)?,
        radius,
    })
}

fn parse_xywh(args: &[&ComponentValue]) -> Option<BasicShape> {
    let round = args.iter().position(|item| is_ident(item, "round"));
    let (edge_items, radius_items) = match round {
        Some(index) => (&args[..index], Some(&args[index..])),
        None => (args, None),
    };
    let [x, y, width, height] = edge_items else {
        return None;
    };
    let x = parse_lp(x)?;
    let y = parse_lp(y)?;
    let width = parse_lp(width)?;
    let height = parse_lp(height)?;
    if !lp_non_negative(&width) || !lp_non_negative(&height) {
        return None;
    }
    let radius = match radius_items {
        None => None,
        Some(items) => parse_round_prefix(items)?.0,
    };
    Some(BasicShape::Xywh {
        x,
        y,
        width,
        height,
        radius,
    })
}

fn parse_polygon(args: &[&ComponentValue]) -> Option<BasicShape> {
    // Rebuild the argument slice with commas; split_top_level_commas expects
    // component values, so operate on the original function body instead from
    // the flattened item list below when no nested components intervene.
    // `args` contains top-level Commas, which are not whitespace-filtered here.
    let mut groups: Vec<Vec<&ComponentValue>> = vec![Vec::new()];
    for item in args {
        if matches!(item, ComponentValue::PreservedToken(Token::Comma)) {
            groups.push(Vec::new());
        } else if let Some(group) = groups.last_mut() {
            group.push(*item);
        }
    }
    if groups.iter().any(Vec::is_empty) {
        return None;
    }
    let mut fill_rule = FillRule::NonZero;
    let mut start = 0usize;
    if groups[0].len() == 1
        && let Some(rule) = ident(groups[0][0]).and_then(FillRule::from_ident)
    {
        fill_rule = rule;
        start = 1;
    }
    if start >= groups.len() {
        return None;
    }
    let mut vertices = Vec::with_capacity(groups.len() - start);
    for group in &groups[start..] {
        if group.len() != 2 {
            return None;
        }
        let x = parse_lp(group[0])?;
        let y = parse_lp(group[1])?;
        vertices.push((x, y));
    }
    (!vertices.is_empty()).then_some(BasicShape::Polygon {
        fill_rule,
        vertices,
    })
}

fn parse_basic_shape(cv: &ComponentValue) -> Option<BasicShape> {
    let ComponentValue::Function { name, value } = cv else {
        return None;
    };
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "circle" | "ellipse" | "inset" | "polygon" | "rect" | "xywh" | "path" | "shape" => {
            let args_items = items(value);
            // polygon(), path(), and shape() need top-level commas preserved.
            let args: Vec<&ComponentValue> =
                if matches!(lower.as_str(), "polygon" | "path" | "shape") {
                    value
                        .iter()
                        .filter(|value| {
                            !matches!(value, ComponentValue::PreservedToken(Token::Whitespace))
                        })
                        .collect()
                } else {
                    args_items
                };
            match lower.as_str() {
                "circle" => parse_circle(&args),
                "ellipse" => parse_ellipse(&args),
                "inset" => parse_inset(&args),
                "polygon" => parse_polygon(&args),
                "rect" => parse_rect(&args),
                "xywh" => parse_xywh(&args),
                "path" => parse_path_function(&args),
                "shape" => parse_shape_function(&args),
                _ => None,
            }
        }
        _ => None,
    }
}

fn px_lp(value: f64) -> LengthPercentage {
    LengthPercentage::Length(value, LengthUnit::Px)
}

fn position_axis_lp(axis: &PositionAxis) -> LengthPercentage {
    if axis.from_end {
        complement_lp(&axis.offset)
    } else {
        axis.offset.clone()
    }
}

fn parse_shape_position(items: &[&ComponentValue]) -> Option<(LengthPercentage, LengthPercentage)> {
    let position = parse_position(items)?;
    Some((position_axis_lp(&position.x), position_axis_lp(&position.y)))
}

fn parse_path_function(args: &[&ComponentValue]) -> Option<BasicShape> {
    // path( <'fill-rule'>? , <string> )
    let mut fill_rule = FillRule::NonZero;
    let mut index = 0usize;
    let first = *args.first()?;
    if let Some(ident) = ident(first) {
        fill_rule = FillRule::from_ident(ident)?;
        index += 1;
        if !matches!(
            args.get(index),
            Some(ComponentValue::PreservedToken(Token::Comma))
        ) {
            return None;
        }
        index += 1;
    }
    let Some(ComponentValue::PreservedToken(Token::String(data))) = args.get(index) else {
        return None;
    };
    index += 1;
    if index != args.len() {
        return None;
    }
    let commands = parse_path_data(data)?;
    Some(BasicShape::Path {
        fill_rule,
        commands,
    })
}

struct PathDataScanner<'a> {
    bytes: &'a [u8],
    index: usize,
}

impl PathDataScanner<'_> {
    fn skip_separators(&mut self) {
        while self.index < self.bytes.len() {
            let byte = self.bytes[self.index];
            if byte.is_ascii_whitespace() || byte == b',' {
                self.index += 1;
            } else {
                break;
            }
        }
    }

    fn starts_number(&mut self) -> bool {
        self.skip_separators();
        matches!(
            self.bytes.get(self.index),
            Some(b'0'..=b'9' | b'+' | b'-' | b'.')
        )
    }

    fn parse_number(&mut self) -> Option<f64> {
        self.skip_separators();
        let start = self.index;
        let len = self.bytes.len();
        let mut index = self.index;
        if index < len && matches!(self.bytes[index], b'+' | b'-') {
            index += 1;
        }
        let mut saw_digit = false;
        while index < len && self.bytes[index].is_ascii_digit() {
            saw_digit = true;
            index += 1;
        }
        if index < len && self.bytes[index] == b'.' {
            index += 1;
            while index < len && self.bytes[index].is_ascii_digit() {
                saw_digit = true;
                index += 1;
            }
        }
        if !saw_digit {
            self.index = start;
            return None;
        }
        if index < len && matches!(self.bytes[index], b'e' | b'E') {
            let exp_start = index;
            index += 1;
            if index < len && matches!(self.bytes[index], b'+' | b'-') {
                index += 1;
            }
            let digit_start = index;
            while index < len && self.bytes[index].is_ascii_digit() {
                index += 1;
            }
            if digit_start == index {
                index = exp_start;
            }
        }
        let text = std::str::from_utf8(&self.bytes[start..index]).ok()?;
        let value = text.parse::<f64>().ok()?;
        if !value.is_finite() {
            return None;
        }
        self.index = index;
        Some(value)
    }

    fn parse_flag(&mut self) -> Option<bool> {
        self.skip_separators();
        let byte = *self.bytes.get(self.index)?;
        match byte {
            b'0' => {
                self.index += 1;
                Some(false)
            }
            b'1' => {
                self.index += 1;
                Some(true)
            }
            _ => None,
        }
    }
}

fn parse_path_data(data: &str) -> Option<Vec<PathCommand>> {
    let mut scanner = PathDataScanner {
        bytes: data.as_bytes(),
        index: 0,
    };
    // Reject leading garbage before a command.
    scanner.skip_separators();
    let mut commands: Vec<PathCommand> = Vec::new();
    let mut current = (0.0_f64, 0.0_f64);
    let mut start = (0.0_f64, 0.0_f64);
    let mut previous_cubic: Option<(f64, f64)> = None;
    let mut previous_quad: Option<(f64, f64)> = None;
    let mut saw_move = false;
    let mut last_command: Option<u8> = None;
    loop {
        scanner.skip_separators();
        if scanner.index >= scanner.bytes.len() {
            break;
        }
        let byte = scanner.bytes[scanner.index];
        let letter = if byte.is_ascii_alphabetic() {
            scanner.index += 1;
            last_command = Some(byte);
            byte
        } else {
            match last_command {
                Some(b'M') => b'L',
                Some(b'm') => b'l',
                Some(b'Z' | b'z') | None => return None,
                Some(other) => other,
            }
        };
        let active = letter;
        if !active.eq_ignore_ascii_case(&b'Z') && !scanner.starts_number() {
            return None;
        }
        if commands.is_empty() && !matches!(active, b'M' | b'm') {
            return None;
        }
        match active.to_ascii_uppercase() {
            b'M' => {
                let mut first_pair = true;
                while scanner.starts_number() {
                    let x = scanner.parse_number()?;
                    let y = scanner.parse_number()?;
                    let (px, py) = if active == b'm' {
                        (current.0 + x, current.1 + y)
                    } else {
                        (x, y)
                    };
                    if first_pair {
                        commands.push(PathCommand::MoveTo {
                            x: px_lp(px),
                            y: px_lp(py),
                            relative: false,
                        });
                        start = (px, py);
                        saw_move = true;
                        first_pair = false;
                    } else {
                        commands.push(PathCommand::LineTo {
                            x: px_lp(px),
                            y: px_lp(py),
                            relative: false,
                        });
                    }
                    current = (px, py);
                }
                if !saw_move {
                    return None;
                }
                previous_cubic = None;
                previous_quad = None;
            }
            b'L' => {
                while scanner.starts_number() {
                    let x = scanner.parse_number()?;
                    let y = scanner.parse_number()?;
                    let (px, py) = if active == b'l' {
                        (current.0 + x, current.1 + y)
                    } else {
                        (x, y)
                    };
                    commands.push(PathCommand::LineTo {
                        x: px_lp(px),
                        y: px_lp(py),
                        relative: false,
                    });
                    current = (px, py);
                }
                previous_cubic = None;
                previous_quad = None;
            }
            b'H' => {
                while scanner.starts_number() {
                    let x = scanner.parse_number()?;
                    let px = if active == b'h' { current.0 + x } else { x };
                    commands.push(PathCommand::LineTo {
                        x: px_lp(px),
                        y: px_lp(current.1),
                        relative: false,
                    });
                    current.0 = px;
                }
                previous_cubic = None;
                previous_quad = None;
            }
            b'V' => {
                while scanner.starts_number() {
                    let y = scanner.parse_number()?;
                    let py = if active == b'v' { current.1 + y } else { y };
                    commands.push(PathCommand::LineTo {
                        x: px_lp(current.0),
                        y: px_lp(py),
                        relative: false,
                    });
                    current.1 = py;
                }
                previous_cubic = None;
                previous_quad = None;
            }
            b'C' => {
                while scanner.starts_number() {
                    let mut nums = [0.0_f64; 6];
                    for value in &mut nums {
                        *value = scanner.parse_number()?;
                    }
                    let (bx, by) = if active == b'c' { current } else { (0.0, 0.0) };
                    let c1 = (bx + nums[0], by + nums[1]);
                    let c2 = (bx + nums[2], by + nums[3]);
                    let end = (bx + nums[4], by + nums[5]);
                    commands.push(PathCommand::CubicTo {
                        c1: (px_lp(c1.0), px_lp(c1.1)),
                        c2: (px_lp(c2.0), px_lp(c2.1)),
                        x: px_lp(end.0),
                        y: px_lp(end.1),
                        relative: false,
                    });
                    previous_cubic = Some(c2);
                    previous_quad = None;
                    current = end;
                }
            }
            b'S' => {
                while scanner.starts_number() {
                    let mut nums = [0.0_f64; 4];
                    for value in &mut nums {
                        *value = scanner.parse_number()?;
                    }
                    let (bx, by) = if active == b's' { current } else { (0.0, 0.0) };
                    let c1 = match previous_cubic {
                        Some(prev) => (2.0 * current.0 - prev.0, 2.0 * current.1 - prev.1),
                        None => current,
                    };
                    let c2 = (bx + nums[0], by + nums[1]);
                    let end = (bx + nums[2], by + nums[3]);
                    commands.push(PathCommand::CubicTo {
                        c1: (px_lp(c1.0), px_lp(c1.1)),
                        c2: (px_lp(c2.0), px_lp(c2.1)),
                        x: px_lp(end.0),
                        y: px_lp(end.1),
                        relative: false,
                    });
                    previous_cubic = Some(c2);
                    previous_quad = None;
                    current = end;
                }
            }
            b'Q' => {
                while scanner.starts_number() {
                    let mut nums = [0.0_f64; 4];
                    for value in &mut nums {
                        *value = scanner.parse_number()?;
                    }
                    let (bx, by) = if active == b'q' { current } else { (0.0, 0.0) };
                    let control = (bx + nums[0], by + nums[1]);
                    let end = (bx + nums[2], by + nums[3]);
                    commands.push(PathCommand::QuadTo {
                        c: (px_lp(control.0), px_lp(control.1)),
                        x: px_lp(end.0),
                        y: px_lp(end.1),
                        relative: false,
                    });
                    previous_quad = Some(control);
                    previous_cubic = None;
                    current = end;
                }
            }
            b'T' => {
                while scanner.starts_number() {
                    let x = scanner.parse_number()?;
                    let y = scanner.parse_number()?;
                    let (bx, by) = if active == b't' { current } else { (0.0, 0.0) };
                    let control = match previous_quad {
                        Some(prev) => (2.0 * current.0 - prev.0, 2.0 * current.1 - prev.1),
                        None => current,
                    };
                    let end = (bx + x, by + y);
                    commands.push(PathCommand::QuadTo {
                        c: (px_lp(control.0), px_lp(control.1)),
                        x: px_lp(end.0),
                        y: px_lp(end.1),
                        relative: false,
                    });
                    previous_quad = Some(control);
                    previous_cubic = None;
                    current = end;
                }
            }
            b'A' => {
                while scanner.starts_number() {
                    let rx = scanner.parse_number()?;
                    let ry = scanner.parse_number()?;
                    let rotation = scanner.parse_number()?;
                    let large = scanner.parse_flag()?;
                    let sweep = scanner.parse_flag()?;
                    let x = scanner.parse_number()?;
                    let y = scanner.parse_number()?;
                    let end = if active == b'a' {
                        (current.0 + x, current.1 + y)
                    } else {
                        (x, y)
                    };
                    commands.push(PathCommand::ArcTo {
                        rx: px_lp(rx),
                        ry: px_lp(ry),
                        rotation_deg: rotation,
                        large,
                        sweep,
                        x: px_lp(end.0),
                        y: px_lp(end.1),
                        relative: false,
                    });
                    current = end;
                    previous_cubic = None;
                    previous_quad = None;
                }
            }
            b'Z' => {
                commands.push(PathCommand::Close);
                current = start;
                previous_cubic = None;
                previous_quad = None;
            }
            _ => return None,
        }
        // Next loop token must be a new command or numeric repeat. Explicit
        // command letters were already consumed above; ensure progress.
    }
    if commands.is_empty() || !saw_move {
        return None;
    }
    Some(commands)
}

fn split_shape_groups<'a>(args: &'a [&'a ComponentValue]) -> Option<Vec<Vec<&'a ComponentValue>>> {
    let mut groups: Vec<Vec<&ComponentValue>> = vec![Vec::new()];
    for item in args {
        if matches!(item, ComponentValue::PreservedToken(Token::Comma)) {
            groups.push(Vec::new());
        } else {
            groups.last_mut()?.push(*item);
        }
    }
    if groups.iter().any(Vec::is_empty) {
        return None;
    }
    Some(groups)
}

fn parse_shape_function(args: &[&ComponentValue]) -> Option<BasicShape> {
    let groups = split_shape_groups(args)?;
    let first = groups.first()?;
    let from = first.first().and_then(|value| ident(value))?;
    if !from.eq_ignore_ascii_case("from") {
        return None;
    }
    let start = parse_shape_position(&first[1..])?;
    let mut commands = vec![PathCommand::MoveTo {
        x: start.0,
        y: start.1,
        relative: false,
    }];
    for group in &groups[1..] {
        let command = group
            .first()
            .and_then(|value| ident(value))?
            .to_ascii_lowercase();
        match command.as_str() {
            "move" | "line" => {
                if group.len() < 4 {
                    return None;
                }
                let direction = ident(group[1])?.to_ascii_lowercase();
                let relative = match direction.as_str() {
                    "to" => false,
                    "by" => true,
                    _ => return None,
                };
                let (x, y) = parse_shape_position(&group[2..])?;
                if command == "move" {
                    commands.push(PathCommand::MoveTo { x, y, relative });
                } else {
                    commands.push(PathCommand::LineTo { x, y, relative });
                }
            }
            "hline" => {
                if group.len() != 3 {
                    return None;
                }
                let relative = match ident(group[1])?.to_ascii_lowercase().as_str() {
                    "to" => false,
                    "by" => true,
                    _ => return None,
                };
                let coord = match ident(group[2]) {
                    Some("left" | "x-start") => LengthPercentage::Percentage(0.0),
                    Some("center") => LengthPercentage::Percentage(50.0),
                    Some("right" | "x-end") => LengthPercentage::Percentage(100.0),
                    _ => parse_lp(group[2])?,
                };
                commands.push(PathCommand::HLineTo { x: coord, relative });
            }
            "vline" => {
                if group.len() != 3 {
                    return None;
                }
                let relative = match ident(group[1])?.to_ascii_lowercase().as_str() {
                    "to" => false,
                    "by" => true,
                    _ => return None,
                };
                let item = group[2];
                let coord = match ident(item) {
                    Some("top" | "y-start") => LengthPercentage::Percentage(0.0),
                    Some("center") => LengthPercentage::Percentage(50.0),
                    Some("bottom" | "y-end") => LengthPercentage::Percentage(100.0),
                    _ => parse_lp(item)?,
                };
                commands.push(PathCommand::VLineTo { y: coord, relative });
            }
            "curve" => {
                if group.len() < 5 {
                    return None;
                }
                let relative = match ident(group[1])?.to_ascii_lowercase().as_str() {
                    "to" => false,
                    "by" => true,
                    _ => return None,
                };
                let with_index = group.iter().position(|item| {
                    ident(item).is_some_and(|id| id.eq_ignore_ascii_case("with"))
                })?;
                let (x, y) = parse_shape_position(&group[2..with_index])?;
                let mut split = Vec::new();
                let mut current_group: Vec<&ComponentValue> = Vec::new();
                for &item in &group[with_index + 1..] {
                    if matches!(item, ComponentValue::PreservedToken(Token::Delim('/'))) {
                        if current_group.is_empty() {
                            return None;
                        }
                        split.push(std::mem::take(&mut current_group));
                    } else {
                        current_group.push(item);
                    }
                }
                if current_group.is_empty() {
                    return None;
                }
                split.push(current_group);
                match split.as_slice() {
                    [quad] => {
                        let (cx, cy) = parse_shape_position(quad)?;
                        commands.push(PathCommand::QuadTo {
                            c: (cx, cy),
                            x,
                            y,
                            relative,
                        });
                    }
                    [one, two] => {
                        let (c1x, c1y) = parse_shape_position(one)?;
                        let (c2x, c2y) = parse_shape_position(two)?;
                        commands.push(PathCommand::CubicTo {
                            c1: (c1x, c1y),
                            c2: (c2x, c2y),
                            x,
                            y,
                            relative,
                        });
                    }
                    _ => return None,
                }
            }
            "close" => {
                if group.len() != 1 {
                    return None;
                }
                commands.push(PathCommand::Close);
            }
            _ => return None,
        }
    }
    if commands.len() < 2 {
        return None;
    }
    Some(BasicShape::Path {
        fill_rule: FillRule::NonZero,
        commands,
    })
}

/// Structural `<image>` matcher for shape-outside values.
///
/// Spec: CSS Shapes 1 §6.1 and CSS Images 3 §2. The layout engine resolves
/// URL bitmaps and linear/repeating-linear gradients; unimplemented image
/// functions are rejected so they never silently degrade to `none`.
fn parse_shape_image(item: &ComponentValue) -> Option<ShapeOutside> {
    match item {
        ComponentValue::PreservedToken(Token::Url(_)) => Some(ShapeOutside::Image),
        ComponentValue::Function { name, value } => {
            let lower = name.to_ascii_lowercase();
            let valid = match lower.as_str() {
                "url" => value
                    .iter()
                    .any(|part| matches!(part, ComponentValue::PreservedToken(Token::String(_)))),
                "linear-gradient" | "repeating-linear-gradient" => {
                    crate::parser::split_top_level_commas(value).len() >= 2
                }
                _ => false,
            };
            valid.then_some(ShapeOutside::Image)
        }
        _ => None,
    }
}

/// Parses a `shape-outside` value.
///
/// Spec: CSS Shapes 1 §6.1 (`none | [ <basic-shape> || <shape-box> ] | <image>`).
/// Shape images (`url()`, gradients) are rejected until alpha-shape extraction
/// exists; unsupported basic shape syntax also fails rather than approximating.
#[must_use]
pub fn parse_shape_outside(values: &[ComponentValue]) -> Option<ShapeOutside> {
    let values = items(values);
    if values.is_empty() {
        return None;
    }
    if let [only] = values.as_slice() {
        if is_ident(only, "none") {
            return Some(ShapeOutside::None);
        }
        if let Some(name) = ident(only) {
            return ShapeBox::from_ident(name).map(ShapeOutside::Box);
        }
        if let Some(basic) = parse_basic_shape(only) {
            return Some(ShapeOutside::Shape {
                basic,
                reference: ShapeBox::MarginBox,
            });
        }
        return parse_shape_image(only);
    }
    if values.len() == 2 {
        let (shape_item, reference) = if let Some(name) = ident(values[0]) {
            let reference = ShapeBox::from_ident(name)?;
            (values[1], reference)
        } else {
            let name = ident(values[1])?;
            let reference = ShapeBox::from_ident(name)?;
            (values[0], reference)
        };
        if ident(shape_item).is_some() {
            return None;
        }
        let basic = parse_basic_shape(shape_item)?;
        return Some(ShapeOutside::Shape { basic, reference });
    }
    None
}

/// Parses a `shape-margin` value.
///
/// Spec: CSS Shapes 1 §6.3 (`<length-percentage [0,∞]>`).
#[must_use]
pub fn parse_shape_margin(values: &[ComponentValue]) -> Option<LengthPercentage> {
    let values = items(values);
    if values.len() != 1 {
        return None;
    }
    let lp = parse_lp(values[0])?;
    lp_non_negative(&lp).then_some(lp)
}

fn format_number(value: f64) -> String {
    if value == 0.0 {
        "0".to_owned()
    } else if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{value:.0}")
    } else {
        format!("{value}")
    }
}

fn serialize_lp(lp: &LengthPercentage) -> String {
    match lp {
        LengthPercentage::Length(value, unit) => {
            format!("{}{}", format_number(*value), unit.as_str())
        }
        LengthPercentage::Percentage(value) => format!("{}%", format_number(*value)),
        LengthPercentage::Calc(expr) => expr.serialize_canonical(),
    }
}

fn parse_lp_text(text: &str) -> Option<LengthPercentage> {
    let values = crate::parser::parse_component_values_str(text);
    LengthPercentage::parse(&values).ok()
}

fn complement_lp(lp: &LengthPercentage) -> LengthPercentage {
    match lp {
        LengthPercentage::Percentage(value) => LengthPercentage::Percentage(100.0 - value),
        other => parse_lp_text(&format!("calc(100% - {})", serialize_lp(other)))
            .unwrap_or_else(|| other.clone()),
    }
}

fn add_lp(a: &LengthPercentage, b: &LengthPercentage) -> Option<LengthPercentage> {
    parse_lp_text(&format!("calc({} + {})", serialize_lp(a), serialize_lp(b)))
}

fn reflect_lp(lp: &LengthPercentage, reflect: bool) -> LengthPercentage {
    if reflect {
        complement_lp(lp)
    } else {
        lp.clone()
    }
}

fn serialize_extent(extent: RadialExtent) -> &'static str {
    match extent {
        RadialExtent::ClosestSide => "closest-side",
        RadialExtent::FarthestSide => "farthest-side",
        RadialExtent::ClosestCorner => "closest-corner",
        RadialExtent::FarthestCorner => "farthest-corner",
    }
}

fn serialize_radius(radius: &ShapeRadius) -> String {
    match radius {
        ShapeRadius::LengthPercentage(lp) => serialize_lp(lp),
        ShapeRadius::Extent(extent) => serialize_extent(*extent).to_owned(),
    }
}

fn serialize_radius_list(values: &[LengthPercentage; 4]) -> String {
    values
        .iter()
        .map(serialize_lp)
        .collect::<Vec<_>>()
        .join(" ")
}

fn serialize_border_radius(radius: &BorderRadius) -> String {
    format!(
        "round {} / {}",
        serialize_radius_list(&radius.horizontal),
        serialize_radius_list(&radius.vertical)
    )
}

fn serialize_position(position: &ShapePosition) -> String {
    let x = if position.x.from_end { "right" } else { "left" };
    let y = if position.y.from_end { "bottom" } else { "top" };
    format!(
        "{x} {} {y} {}",
        serialize_lp(&position.x.offset),
        serialize_lp(&position.y.offset)
    )
}

fn serialize_rect_edge(edge: &RectEdge) -> String {
    match edge {
        RectEdge::Auto => "auto".to_owned(),
        RectEdge::LengthPercentage(lp) => serialize_lp(lp),
    }
}

fn serialize_basic_shape(basic: &BasicShape) -> String {
    match basic {
        BasicShape::Inset {
            top,
            right,
            bottom,
            left,
            radius,
        } => {
            let offsets = format!(
                "{} {} {} {}",
                serialize_lp(top),
                serialize_lp(right),
                serialize_lp(bottom),
                serialize_lp(left)
            );
            match radius {
                Some(radius) => format!("inset({offsets} {})", serialize_border_radius(radius)),
                None => format!("inset({offsets})"),
            }
        }
        BasicShape::Circle { radius, center } => format!(
            "circle({} at {})",
            serialize_radius(radius),
            serialize_position(center)
        ),
        BasicShape::Ellipse { rx, ry, center } => format!(
            "ellipse({} {} at {})",
            serialize_radius(rx),
            serialize_radius(ry),
            serialize_position(center)
        ),
        BasicShape::Polygon {
            fill_rule,
            vertices,
        } => {
            let mut out = String::from("polygon(");
            if *fill_rule == FillRule::EvenOdd {
                out.push_str("evenodd, ");
            }
            for (index, (x, y)) in vertices.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                out.push_str(&serialize_lp(x));
                out.push(' ');
                out.push_str(&serialize_lp(y));
            }
            out.push(')');
            out
        }
        BasicShape::Rect {
            top,
            right,
            bottom,
            left,
            radius,
        } => {
            let edges = format!(
                "{} {} {} {}",
                serialize_rect_edge(top),
                serialize_rect_edge(right),
                serialize_rect_edge(bottom),
                serialize_rect_edge(left)
            );
            match radius {
                Some(radius) => format!("rect({edges} {})", serialize_border_radius(radius)),
                None => format!("rect({edges})"),
            }
        }
        BasicShape::Xywh {
            x,
            y,
            width,
            height,
            radius,
        } => {
            let edges = format!(
                "{} {} {} {}",
                serialize_lp(x),
                serialize_lp(y),
                serialize_lp(width),
                serialize_lp(height)
            );
            match radius {
                Some(radius) => format!("xywh({edges} {})", serialize_border_radius(radius)),
                None => format!("xywh({edges})"),
            }
        }
        BasicShape::Path { commands, .. } => serialize_shape_commands(commands),
    }
}

fn serialize_shape_commands(commands: &[PathCommand]) -> String {
    let mut parts = Vec::new();
    let mut has_from = false;
    for (index, command) in commands.iter().enumerate() {
        if index == 0
            && let PathCommand::MoveTo {
                x,
                y,
                relative: false,
            } = command
        {
            parts.push(format!("from {} {}", serialize_lp(x), serialize_lp(y)));
            has_from = true;
            continue;
        }
        match command {
            PathCommand::MoveTo { x, y, relative } => parts.push(format!(
                "move {} {} {}",
                if *relative { "by" } else { "to" },
                serialize_lp(x),
                serialize_lp(y)
            )),
            PathCommand::LineTo { x, y, relative } => parts.push(format!(
                "line {} {} {}",
                if *relative { "by" } else { "to" },
                serialize_lp(x),
                serialize_lp(y)
            )),
            PathCommand::HLineTo { x, relative } => parts.push(format!(
                "hline {} {}",
                if *relative { "by" } else { "to" },
                serialize_lp(x)
            )),
            PathCommand::VLineTo { y, relative } => parts.push(format!(
                "vline {} {}",
                if *relative { "by" } else { "to" },
                serialize_lp(y)
            )),
            PathCommand::CubicTo {
                c1,
                c2,
                x,
                y,
                relative,
            } => parts.push(format!(
                "curve {} {} {} with {} {} / {} {}",
                if *relative { "by" } else { "to" },
                serialize_lp(x),
                serialize_lp(y),
                serialize_lp(&c1.0),
                serialize_lp(&c1.1),
                serialize_lp(&c2.0),
                serialize_lp(&c2.1)
            )),
            PathCommand::QuadTo { c, x, y, relative } => parts.push(format!(
                "curve {} {} {} with {} {}",
                if *relative { "by" } else { "to" },
                serialize_lp(x),
                serialize_lp(y),
                serialize_lp(&c.0),
                serialize_lp(&c.1)
            )),
            PathCommand::ArcTo {
                rx,
                ry,
                rotation_deg,
                large,
                sweep,
                x,
                y,
                relative,
            } => {
                let mut flags = String::new();
                if *sweep {
                    flags.push_str(" cw");
                }
                if *large {
                    flags.push_str(" large");
                }
                let rotation = if rotation_deg.abs() <= f64::EPSILON {
                    String::new()
                } else {
                    format!(" rotate {}deg", format_number(*rotation_deg))
                };
                parts.push(format!(
                    "arc {} {} {} of {} {}{}{}",
                    if *relative { "by" } else { "to" },
                    serialize_lp(x),
                    serialize_lp(y),
                    serialize_lp(rx),
                    serialize_lp(ry),
                    flags,
                    rotation
                ));
            }
            PathCommand::Close => parts.push("close".to_owned()),
        }
    }
    if !has_from {
        parts.insert(0, "from 0px 0px".to_owned());
    }
    format!("shape({})", parts.join(", "))
}

fn serialize_shape_outside(shape: &ShapeOutside) -> String {
    match shape {
        // Image tokens are not spatially transposed; this serializer is only
        // used by the vertical writing-mode shape transposition path.
        ShapeOutside::None | ShapeOutside::Image => "none".to_owned(),
        ShapeOutside::Box(shape_box) => shape_box.as_str().to_owned(),
        ShapeOutside::Shape { basic, reference } => {
            let basic_text = serialize_basic_shape(basic);
            if *reference == ShapeBox::MarginBox {
                basic_text
            } else {
                format!("{basic_text} {}", reference.as_str())
            }
        }
    }
}

fn transpose_axis(axis: &PositionAxis, reflect: bool) -> PositionAxis {
    PositionAxis {
        from_end: axis.from_end ^ reflect,
        offset: axis.offset.clone(),
    }
}

fn transpose_position(position: &ShapePosition, reflect_x: bool, reflect_y: bool) -> ShapePosition {
    ShapePosition {
        x: transpose_axis(&position.y, reflect_y),
        y: transpose_axis(&position.x, reflect_x),
    }
}

fn corner_index(top: bool, right: bool) -> usize {
    match (top, right) {
        (true, false) => 0,
        (true, true) => 1,
        (false, true) => 2,
        (false, false) => 3,
    }
}

fn transpose_border_radius(
    radius: &BorderRadius,
    reflect_x: bool,
    reflect_y: bool,
) -> BorderRadius {
    let names = [(true, false), (true, true), (false, true), (false, false)];
    let mut horizontal = [
        radius.horizontal[0].clone(),
        radius.horizontal[1].clone(),
        radius.horizontal[2].clone(),
        radius.horizontal[3].clone(),
    ];
    let mut vertical = [
        radius.vertical[0].clone(),
        radius.vertical[1].clone(),
        radius.vertical[2].clone(),
        radius.vertical[3].clone(),
    ];
    for (index, &(internal_top, internal_right)) in names.iter().enumerate() {
        // Spec: CSS Shapes 1 §3.1 and CSS Writing Modes 4 §6.1 — transposing a
        // physical corner into the logical box swaps both axes, so a corner's
        // physical horizontal side is the logical inline side reflected by the
        // inline direction, and its physical vertical side is the logical
        // block side reflected by the block flow. The XNOR captures the swap
        // of top/bottom with left/right as well as each axis reflection.
        let physical_top = !(reflect_y ^ internal_right);
        let physical_right = !(reflect_x ^ internal_top);
        let source = corner_index(physical_top, physical_right);
        horizontal[index] = radius.vertical[source].clone();
        vertical[index] = radius.horizontal[source].clone();
    }
    BorderRadius {
        horizontal,
        vertical,
    }
}

fn transpose_rect_edge(edge: &RectEdge, auto_default: LengthPercentage) -> LengthPercentage {
    match edge {
        RectEdge::Auto => auto_default,
        RectEdge::LengthPercentage(lp) => lp.clone(),
    }
}

fn transpose_basic_shape(
    basic: &BasicShape,
    reflect_x: bool,
    reflect_y: bool,
) -> Option<BasicShape> {
    if matches!(basic, BasicShape::Path { .. }) {
        return None;
    }
    Some(match basic {
        BasicShape::Inset {
            top,
            right,
            bottom,
            left,
            radius,
        } => {
            let new_top = if reflect_x { right } else { left };
            let new_bottom = if reflect_x { left } else { right };
            let new_left = if reflect_y { bottom } else { top };
            let new_right = if reflect_y { top } else { bottom };
            BasicShape::Inset {
                top: new_top.clone(),
                right: new_right.clone(),
                bottom: new_bottom.clone(),
                left: new_left.clone(),
                radius: radius
                    .as_ref()
                    .map(|radius| transpose_border_radius(radius, reflect_x, reflect_y)),
            }
        }
        BasicShape::Circle { radius, center } => BasicShape::Circle {
            radius: radius.clone(),
            center: transpose_position(center, reflect_x, reflect_y),
        },
        BasicShape::Ellipse { rx, ry, center } => BasicShape::Ellipse {
            rx: ry.clone(),
            ry: rx.clone(),
            center: transpose_position(center, reflect_x, reflect_y),
        },
        BasicShape::Polygon {
            fill_rule,
            vertices,
        } => BasicShape::Polygon {
            fill_rule: *fill_rule,
            vertices: vertices
                .iter()
                .map(|(x, y)| (reflect_lp(y, reflect_y), reflect_lp(x, reflect_x)))
                .collect(),
        },
        BasicShape::Rect {
            top,
            right,
            bottom,
            left,
            radius,
        } => {
            let zero = LengthPercentage::Percentage(0.0);
            let full = LengthPercentage::Percentage(100.0);
            let top = transpose_rect_edge(top, zero.clone());
            let right = transpose_rect_edge(right, full.clone());
            let bottom = transpose_rect_edge(bottom, full);
            let left = transpose_rect_edge(left, zero);
            let (new_top, new_bottom) = if reflect_x {
                (complement_lp(&right), complement_lp(&left))
            } else {
                (left.clone(), right.clone())
            };
            let (new_left, new_right) = if reflect_y {
                (complement_lp(&bottom), complement_lp(&top))
            } else {
                (top.clone(), bottom.clone())
            };
            BasicShape::Rect {
                top: RectEdge::LengthPercentage(new_top),
                right: RectEdge::LengthPercentage(new_right),
                bottom: RectEdge::LengthPercentage(new_bottom),
                left: RectEdge::LengthPercentage(new_left),
                radius: radius
                    .as_ref()
                    .map(|radius| transpose_border_radius(radius, reflect_x, reflect_y)),
            }
        }
        BasicShape::Xywh {
            x,
            y,
            width,
            height,
            radius,
        } => {
            let end_x = add_lp(x, width)?;
            let end_y = add_lp(y, height)?;
            let new_x = reflect_lp(&end_y, reflect_y);
            let new_y = reflect_lp(&end_x, reflect_x);
            BasicShape::Xywh {
                x: new_x,
                y: new_y,
                width: height.clone(),
                height: width.clone(),
                radius: radius
                    .as_ref()
                    .map(|radius| transpose_border_radius(radius, reflect_x, reflect_y)),
            }
        }
        BasicShape::Path { .. } => return None,
    })
}

/// Transposes a `shape-outside` value from physical box coordinates into the
/// logical coordinate system used by vertical writing-mode layout.
///
/// `reflect_x` reverses the physical x axis (`vertical-rl`/`sideways-rl`
/// block flow); `reflect_y` reverses the physical y axis (`direction: rtl`
/// or `sideways-lr` inline flow). Returns `None` when the value cannot be
/// parsed or uses an unsupported image shape.
#[must_use]
pub fn transpose_shape_outside(
    values: &[ComponentValue],
    reflect_x: bool,
    reflect_y: bool,
) -> Option<Vec<ComponentValue>> {
    let parsed = parse_shape_outside(values)?;
    let transposed = match parsed {
        ShapeOutside::None => ShapeOutside::None,
        ShapeOutside::Box(shape_box) => ShapeOutside::Box(shape_box),
        ShapeOutside::Shape { basic, reference } => ShapeOutside::Shape {
            basic: transpose_basic_shape(&basic, reflect_x, reflect_y)?,
            reference,
        },
        // Spec: CSS Shapes 1 §4 — an image is sized to the physical content
        // box and its pixels are mapped into the transposed axes at layout
        // time, so the tokens themselves stay unchanged.
        ShapeOutside::Image => return None,
    };
    let css = serialize_shape_outside(&transposed);
    let values = crate::parser::parse_component_values_str(&css);
    (!values.is_empty()).then_some(values)
}

/// Swaps the horizontal and vertical radius components of a corner
/// `border-*-radius` value for vertical writing-mode layout.
#[must_use]
pub fn transpose_corner_radius_tokens(values: &[ComponentValue]) -> Option<Vec<ComponentValue>> {
    let items: Vec<&ComponentValue> = values
        .iter()
        .filter(|value| !matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    match items.as_slice() {
        [one] => Some(vec![(*one).clone()]),
        [first, second] => Some(vec![
            (*second).clone(),
            ComponentValue::PreservedToken(Token::Whitespace),
            (*first).clone(),
        ]),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values_str;

    fn outside(text: &str) -> Option<ShapeOutside> {
        parse_shape_outside(&parse_component_values_str(text))
    }

    #[test]
    fn parses_shapes_boxes_and_rejects_unsupported_syntax() {
        assert_eq!(outside("none"), Some(ShapeOutside::None));
        assert_eq!(
            outside("border-box"),
            Some(ShapeOutside::Box(ShapeBox::BorderBox))
        );
        assert!(matches!(
            outside("circle()"),
            Some(ShapeOutside::Shape {
                basic: BasicShape::Circle { .. },
                reference: ShapeBox::MarginBox
            })
        ));
        assert!(matches!(
            outside("circle(20px at center) padding-box"),
            Some(ShapeOutside::Shape {
                basic: BasicShape::Circle { .. },
                reference: ShapeBox::PaddingBox
            })
        ));
        assert!(outside("ellipse(20px 40px at top right)").is_some());
        assert!(outside("ellipse()").is_some());
        assert!(outside("ellipse(10px)").is_none());
        assert!(outside("inset(0px round 20% / 0px 1px)").is_some());
        assert!(outside("polygon(evenodd, 1px 2px, 3em 4em)").is_some());
        assert!(outside("polygon(1% 2%)").is_some());
        assert!(outside("polygon(100px)").is_none());
        assert!(outside("circle(123)").is_none());
        assert!(outside("circle(-10px)").is_none());
        assert!(outside("inset(0px round -1px)").is_none());
        assert!(outside("circle(at)").is_none());
        assert!(outside("circle(at left 4px top)").is_none());
        assert!(outside("circle(at right 30% top 60px)").is_some());
        // Shape images are accepted structurally; malformed image syntax fails.
        assert_eq!(outside("url(shape.png)"), Some(ShapeOutside::Image));
        assert_eq!(
            outside("linear-gradient(black, transparent)"),
            Some(ShapeOutside::Image)
        );
        assert!(outside("linear-gradient()").is_none());
        assert!(outside("radial-gradient(black, transparent)").is_none());
        assert!(outside("conic-gradient(black, transparent)").is_none());
        assert!(outside("polygon(round 10px, 0 0, 10px 0, 10px 10px)").is_none());
        // path(), shape(), and the tentative half-border-box box.
        assert!(outside("path('M 0 0 L 10 0 L 10 10 Z')").is_some());
        assert!(outside("path(evenodd, 'M10,10h80v80h-80zM25,25h50v50h-50z')").is_some());
        assert!(outside("path('not-a-path')").is_none());
        assert!(outside("path('M 0 0 L')").is_none());
        assert!(
            outside("shape(from 45px 55px, curve to 90px 100px with 69px 55px / 90px 75px, close)")
                .is_some()
        );
        assert!(outside("shape(from 0 0, line to 100% 100%)").is_some());
        assert!(outside("shape(from 0 0, line to 10px 0px,)").is_none());
        assert!(outside("shape(from 0 0, unknown to 10px 10px)").is_none());
        assert_eq!(
            outside("half-border-box"),
            Some(ShapeOutside::Box(ShapeBox::HalfBorderBox))
        );
    }

    #[test]
    fn transposes_shape_geometry_and_corner_radii_between_axes() {
        // Spec: CSS Shapes 1 §3.1 and CSS Writing Modes 4 §6.4: a vertical
        // writing-mode transposition swaps the axes and reflects each axis
        // that runs right-to-left (vertical-rl) or bottom-to-top (rtl).
        let source = parse_component_values_str("circle(50% at left 40px top 60px) border-box");
        let transposed = transpose_shape_outside(&source, true, true);
        assert_eq!(
            transposed.as_deref().and_then(parse_shape_outside),
            Some(ShapeOutside::Shape {
                basic: BasicShape::Circle {
                    radius: ShapeRadius::LengthPercentage(LengthPercentage::Percentage(50.0)),
                    center: ShapePosition {
                        x: PositionAxis {
                            from_end: true,
                            offset: LengthPercentage::Length(60.0, LengthUnit::Px),
                        },
                        y: PositionAxis {
                            from_end: true,
                            offset: LengthPercentage::Length(40.0, LengthUnit::Px),
                        },
                    },
                },
                reference: ShapeBox::BorderBox,
            })
        );

        // Reflection swaps horizontal and vertical radii and maps each logical
        // corner back to its physical corner.
        let source =
            parse_component_values_str("inset(1px round 1px 2px 3px 4px / 5px 6px 7px 8px)");
        let transposed = transpose_shape_outside(&source, true, false);
        assert_eq!(
            transposed.as_deref().and_then(parse_shape_outside),
            parse_shape_outside(&parse_component_values_str(
                "inset(1px round 6px 7px 8px 5px / 2px 3px 4px 1px)",
            ))
        );

        // The transposed inset edges also swap physical top/left with logical
        // right/bottom under both reflections.
        let source = parse_component_values_str("inset(1px 2px 3px 4px)");
        let transposed = transpose_shape_outside(&source, true, true);
        assert_eq!(
            transposed.as_deref().and_then(parse_shape_outside),
            parse_shape_outside(&parse_component_values_str("inset(2px 1px 4px 3px)"))
        );
    }

    #[test]
    fn parses_shape_margin_grammar() {
        assert!(parse_shape_margin(&parse_component_values_str("0")).is_some());
        assert!(parse_shape_margin(&parse_component_values_str("10px")).is_some());
        assert!(parse_shape_margin(&parse_component_values_str("37.5%")).is_some());
        assert!(parse_shape_margin(&parse_component_values_str("10")).is_none());
        assert!(parse_shape_margin(&parse_component_values_str("none")).is_none());
        assert!(parse_shape_margin(&parse_component_values_str("-1px")).is_none());
    }
}
