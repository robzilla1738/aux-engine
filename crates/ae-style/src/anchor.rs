//! Anchor positioning computed values: resolving `anchor()` and `anchor-size()` against a
//! named anchor element, and the spec-mandated fallback when no anchor is present.
//!
//! Spec: CSS Anchor Positioning Level 1 — §2.3 (finding a target anchor element), §2.4
//! (`position-anchor`, the default anchor element), §3.2 and §3.2.1 (`anchor()` in the inset
//! properties and its resolution rules), §5.1 and §5.1.1 (`anchor-size()` in the sizing
//! properties). Both functions resolve at computed-value time against the anchor box's
//! border-box geometry, which layout supplies; percentages inside the fallback resolve
//! against the containing block, exactly like a plain inset or size percentage.
//!
//! Scope: the anchor functions themselves (grammar, keyword resolution, fallback) and the
//! named-anchor lookup, over the computed-style model in [`ComputedStyle`]. Declaration
//! validation for the inset/sizing grammars lives in `properties.rs`; layout-time
//! acceptability (containing-block and top-layer ordering, `anchor-scope`, skipped contents)
//! is modeled as "a registered, laid-out candidate is acceptable".

use std::fmt;

use ae_css::parser::{ComponentValue, split_top_level_commas, trim_whitespace_slice};
use ae_css::tokenizer::Token;
use ae_css::values::{LengthPercentage, ValueContext};

use crate::computed::{ComputedStyle, PropertyValue};
use crate::element::Element;

/// An `<anchor-name>` value: a `<dashed-ident>`.
///
/// Spec: CSS Anchor Positioning Level 1 §2.1. Anchor names are case-sensitive, so the value
/// is stored exactly as written; matching against a `<dashed-ident>` reference is exact.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AnchorName(String);

impl AnchorName {
    /// Parses a `<dashed-ident>`.
    ///
    /// A `<dashed-ident>` is an ident that starts with two dashes and is followed by at least
    /// one ident code point. Returns `None` for anything else, including `none`.
    ///
    /// Spec: CSS Values Level 4 §4.2 (`<dashed-ident>`).
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        let body = value.strip_prefix("--")?;
        let valid = !body.is_empty()
            && body
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii());
        valid.then(|| Self(value.to_owned()))
    }

    /// The name as written, including the leading `--`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AnchorName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A `<anchor-side>`: the anchor-box side an `anchor()` function refers to.
///
/// Spec: CSS Anchor Positioning Level 1 §3.2.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AnchorSide {
    /// The side matching the inset property the function appears in.
    Inside,
    /// The side opposite the inset property the function appears in.
    Outside,
    /// Physical top edge; only valid in a vertical-axis inset property.
    Top,
    /// Physical right edge; only valid in a horizontal-axis inset property.
    Right,
    /// Physical bottom edge; only valid in a vertical-axis inset property.
    Bottom,
    /// Physical left edge; only valid in a horizontal-axis inset property.
    Left,
    /// Start edge of the inset property's axis, in the containing block's writing mode.
    Start,
    /// End edge of the inset property's axis, in the containing block's writing mode.
    End,
    /// Start edge of the inset property's axis, in the positioned box's own writing mode.
    SelfStart,
    /// End edge of the inset property's axis, in the positioned box's own writing mode.
    SelfEnd,
    /// The middle of the anchor box in the inset property's axis (that is, `50%`).
    Center,
    /// A percentage between the axis start (`0%`) and end (`100%`) edges of the anchor box.
    Percentage(f64),
}

impl AnchorSide {
    /// Maps an `anchor()` argument ident to a side, ASCII case-insensitively.
    fn from_ident(ident: &str) -> Option<Self> {
        Some(match ident.to_ascii_lowercase().as_str() {
            "inside" => Self::Inside,
            "outside" => Self::Outside,
            "top" => Self::Top,
            "right" => Self::Right,
            "bottom" => Self::Bottom,
            "left" => Self::Left,
            "start" => Self::Start,
            "end" => Self::End,
            "self-start" => Self::SelfStart,
            "self-end" => Self::SelfEnd,
            "center" => Self::Center,
            _ => return None,
        })
    }

    /// Coordinate of this side on the anchor box, or `None` when a physical keyword is used
    /// in the wrong axis (CSS Anchor Positioning 1 §3.2.1, second resolvability condition).
    fn coordinate(
        self,
        axis: Axis,
        inset: InsetProperty,
        ctx: &AnchorContext,
        anchor_box: &AnchorBox,
    ) -> Option<f64> {
        match self {
            Self::Top => (axis == Axis::Vertical).then_some(anchor_box.top),
            Self::Bottom => (axis == Axis::Vertical).then_some(anchor_box.bottom()),
            Self::Left => (axis == Axis::Horizontal).then_some(anchor_box.left),
            Self::Right => (axis == Axis::Horizontal).then_some(anchor_box.right()),
            Self::Inside => Some(anchor_box.side(inset.physical_side(ctx))),
            Self::Outside => Some(anchor_box.side(inset.physical_side(ctx).opposite())),
            Self::Start => Some(anchor_box.side(ctx.axis_start_side(axis))),
            Self::End => Some(anchor_box.side(ctx.axis_start_side(axis).opposite())),
            Self::SelfStart => Some(anchor_box.side(ctx.self_axis_start_side(axis))),
            Self::SelfEnd => Some(anchor_box.side(ctx.self_axis_start_side(axis).opposite())),
            Self::Center => Some(percentage_position(
                anchor_box,
                axis,
                ctx.axis_start_side(axis),
                50.0,
            )),
            Self::Percentage(percentage) => Some(percentage_position(
                anchor_box,
                axis,
                ctx.axis_start_side(axis),
                percentage,
            )),
        }
    }
}

/// A `<anchor-size>` keyword: the anchor-box dimension an `anchor-size()` refers to.
///
/// Spec: CSS Anchor Positioning Level 1 §5.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnchorSize {
    /// Physical width.
    Width,
    /// Physical height.
    Height,
    /// Block size in the containing block's writing mode.
    Block,
    /// Inline size in the containing block's writing mode.
    Inline,
    /// Block size in the positioned box's own writing mode.
    SelfBlock,
    /// Inline size in the positioned box's own writing mode.
    SelfInline,
}

impl AnchorSize {
    /// Maps an `anchor-size()` argument ident to a keyword, ASCII case-insensitively.
    fn from_ident(ident: &str) -> Option<Self> {
        Some(match ident.to_ascii_lowercase().as_str() {
            "width" => Self::Width,
            "height" => Self::Height,
            "block" => Self::Block,
            "inline" => Self::Inline,
            "self-block" => Self::SelfBlock,
            "self-inline" => Self::SelfInline,
            _ => return None,
        })
    }

    /// Physical axis this keyword measures in, given the writing modes in `ctx`.
    #[must_use]
    pub fn axis(self, ctx: &AnchorContext) -> Axis {
        match self {
            Self::Width => Axis::Horizontal,
            Self::Height => Axis::Vertical,
            Self::Block => ctx.block_axis(),
            Self::Inline => ctx.inline_axis(),
            Self::SelfBlock => ctx.self_block_axis(),
            Self::SelfInline => ctx.self_inline_axis(),
        }
    }
}

/// A parsed `anchor()` function.
///
/// Spec: CSS Anchor Positioning Level 1 §3.2:
/// `<anchor()> = anchor( <anchor-name>? && <anchor-side>, <length-percentage>? )`.
#[derive(Debug, Clone, PartialEq)]
pub struct AnchorFunction {
    /// The `<anchor-name>`, or `None` to select the default anchor element (§2.4).
    pub name: Option<AnchorName>,
    /// The referenced anchor side.
    pub side: AnchorSide,
    /// The fallback `<length-percentage>` used when the function is unresolvable (§3.2.1).
    pub fallback: Option<LengthPercentage>,
}

impl AnchorFunction {
    /// Parses the component values inside `anchor( … )`.
    ///
    /// # Errors
    /// Returns [`AnchorParseError`] when the argument list does not match the grammar: no
    /// side, two sides, two anchor names, a non-anchor token, more than two comma-separated
    /// groups, or an invalid fallback `<length-percentage>`.
    pub fn parse(arguments: &[ComponentValue]) -> Result<Self, AnchorParseError> {
        let (first, fallback) = argument_groups(arguments)?;
        if first.is_empty() {
            return Err(AnchorParseError::Empty);
        }
        let mut name: Option<AnchorName> = None;
        let mut side: Option<AnchorSide> = None;
        for value in first {
            match value {
                ComponentValue::PreservedToken(Token::Whitespace) => {}
                ComponentValue::PreservedToken(Token::Ident(ident)) => {
                    if ident.starts_with("--") {
                        let parsed =
                            AnchorName::parse(ident).ok_or(AnchorParseError::InvalidAnchorName)?;
                        if name.replace(parsed).is_some() {
                            return Err(AnchorParseError::DuplicateAnchorName);
                        }
                    } else {
                        let parsed = AnchorSide::from_ident(ident)
                            .ok_or(AnchorParseError::UnexpectedToken)?;
                        if side.replace(parsed).is_some() {
                            return Err(AnchorParseError::DuplicateSide);
                        }
                    }
                }
                ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
                    if side.replace(AnchorSide::Percentage(*value)).is_some() {
                        return Err(AnchorParseError::DuplicateSide);
                    }
                }
                _ => return Err(AnchorParseError::UnexpectedToken),
            }
        }
        Ok(Self {
            name,
            side: side.ok_or(AnchorParseError::MissingSide)?,
            fallback: parse_fallback(fallback)?,
        })
    }

    /// Parses a computed value holding exactly one `anchor()` function.
    ///
    /// # Errors
    /// Returns [`AnchorParseError::NotAnchorFunction`] when `values` is not a single
    /// `anchor( … )` function, plus the [`AnchorFunction::parse`] errors.
    pub fn from_component_values(values: &[ComponentValue]) -> Result<Self, AnchorParseError> {
        Self::parse(function_arguments(values, "anchor")?)
    }

    /// Resolves the function for the inset property it appears in.
    ///
    /// `anchor` is the target anchor box, or `None` when the anchor element could not be
    /// found. Unresolvable functions compute to their fallback, or make the declaration
    /// invalid at computed-value time when no fallback was specified.
    ///
    /// Spec: CSS Anchor Positioning Level 1 §3.2.1.
    #[must_use]
    pub fn resolve(
        &self,
        inset: InsetProperty,
        ctx: &AnchorContext,
        anchor: Option<&AnchorBox>,
    ) -> AnchorValue {
        let axis = inset.axis(ctx.writing_mode);
        let Some(anchor_box) = anchor else {
            return self.unresolved(ctx, axis, Unresolvable::MissingAnchor);
        };
        let Some(coordinate) = self.side.coordinate(axis, inset, ctx, anchor_box) else {
            return self.unresolved(ctx, axis, Unresolvable::AxisMismatch);
        };
        AnchorValue::Resolved(inset.offset_from(ctx, coordinate))
    }

    /// The fallback value, or the invalid-at-computed-value-time result.
    fn unresolved(&self, ctx: &AnchorContext, axis: Axis, reason: Unresolvable) -> AnchorValue {
        match &self.fallback {
            Some(value) => ctx.resolve_length_percentage(value, axis).map_or(
                AnchorValue::Invalid(Unresolvable::UnresolvedFallback),
                AnchorValue::Fallback,
            ),
            None => AnchorValue::Invalid(reason),
        }
    }
}

/// A parsed `anchor-size()` function.
///
/// Spec: CSS Anchor Positioning Level 1 §5.1:
/// `anchor-size() = anchor-size( [ <anchor-name> || <anchor-size> ]? , <length-percentage>? )`.
#[derive(Debug, Clone, PartialEq)]
pub struct AnchorSizeFunction {
    /// The `<anchor-name>`, or `None` to select the default anchor element (§2.4).
    pub name: Option<AnchorName>,
    /// The `<anchor-size>` keyword, or `None` to use the axis of the property it appears in.
    pub size: Option<AnchorSize>,
    /// The fallback `<length-percentage>` used when the function is unresolvable (§5.1.1).
    pub fallback: Option<LengthPercentage>,
}

impl AnchorSizeFunction {
    /// Parses the component values inside `anchor-size( … )`.
    ///
    /// # Errors
    /// Returns [`AnchorParseError`] when the argument list does not match the grammar: two
    /// anchor names, two size keywords, an unknown token, more than two comma-separated
    /// groups, or an invalid fallback `<length-percentage>`.
    pub fn parse(arguments: &[ComponentValue]) -> Result<Self, AnchorParseError> {
        let (first, fallback) = argument_groups(arguments)?;
        let mut name: Option<AnchorName> = None;
        let mut size: Option<AnchorSize> = None;
        for value in first {
            match value {
                ComponentValue::PreservedToken(Token::Whitespace) => {}
                ComponentValue::PreservedToken(Token::Ident(ident)) => {
                    if ident.starts_with("--") {
                        let parsed =
                            AnchorName::parse(ident).ok_or(AnchorParseError::InvalidAnchorName)?;
                        if name.replace(parsed).is_some() {
                            return Err(AnchorParseError::DuplicateAnchorName);
                        }
                    } else {
                        let parsed = AnchorSize::from_ident(ident)
                            .ok_or(AnchorParseError::UnexpectedToken)?;
                        if size.replace(parsed).is_some() {
                            return Err(AnchorParseError::DuplicateSize);
                        }
                    }
                }
                _ => return Err(AnchorParseError::UnexpectedToken),
            }
        }
        Ok(Self {
            name,
            size,
            fallback: parse_fallback(fallback)?,
        })
    }

    /// Parses a computed value holding exactly one `anchor-size()` function.
    ///
    /// # Errors
    /// Returns [`AnchorParseError::NotAnchorFunction`] when `values` is not a single
    /// `anchor-size( … )` function, plus the [`AnchorSizeFunction::parse`] errors.
    pub fn from_component_values(values: &[ComponentValue]) -> Result<Self, AnchorParseError> {
        Self::parse(function_arguments(values, "anchor-size")?)
    }

    /// Resolves the function for the sizing (or inset/margin) property it appears in.
    ///
    /// `anchor-size()` is only accepted in the properties listed by §5.1; any other property
    /// makes the value invalid at computed-value time. The omitted `<anchor-size>` keyword
    /// selects the axis of `property`. `anchor` is the target anchor box, or `None` when it
    /// could not be found; unresolvable functions compute to their fallback, else the
    /// declaration is invalid at computed-value time (§5.1.1).
    #[must_use]
    pub fn resolve(
        &self,
        property: &str,
        ctx: &AnchorContext,
        anchor: Option<&AnchorBox>,
    ) -> AnchorValue {
        let Some(default) = anchor_size_default(property) else {
            return AnchorValue::Invalid(Unresolvable::UnsupportedProperty);
        };
        let axis = self.size.unwrap_or(default).axis(ctx);
        let Some(anchor_box) = anchor else {
            return self.unresolved(ctx, axis, Unresolvable::MissingAnchor);
        };
        AnchorValue::Resolved(anchor_box.size(axis))
    }

    /// The fallback value, or the invalid-at-computed-value-time result.
    fn unresolved(&self, ctx: &AnchorContext, axis: Axis, reason: Unresolvable) -> AnchorValue {
        match &self.fallback {
            Some(value) => ctx.resolve_length_percentage(value, axis).map_or(
                AnchorValue::Invalid(Unresolvable::UnresolvedFallback),
                AnchorValue::Fallback,
            ),
            None => AnchorValue::Invalid(reason),
        }
    }
}

/// Splits anchor-function arguments into the keyword group and the optional fallback.
fn argument_groups(
    arguments: &[ComponentValue],
) -> Result<(&[ComponentValue], Option<&[ComponentValue]>), AnchorParseError> {
    let groups = split_top_level_commas(arguments);
    if groups.len() > 2 {
        return Err(AnchorParseError::TooManyArguments);
    }
    let first = trim_whitespace_slice(groups.first().copied().unwrap_or(&[]));
    // A trailing comma with nothing after it is the omitted fallback (`<length-percentage>?`).
    let fallback = groups.get(1).map(|group| trim_whitespace_slice(group));
    Ok((first, fallback.filter(|group| !group.is_empty())))
}

/// Parses the optional fallback `<length-percentage>`.
fn parse_fallback(
    tokens: Option<&[ComponentValue]>,
) -> Result<Option<LengthPercentage>, AnchorParseError> {
    match tokens {
        Some(tokens) => LengthPercentage::parse(tokens)
            .map(Some)
            .map_err(|_| AnchorParseError::InvalidFallback),
        None => Ok(None),
    }
}

/// Extracts the arguments of the single `expected` function in `values`.
fn function_arguments<'a>(
    values: &'a [ComponentValue],
    expected: &str,
) -> Result<&'a [ComponentValue], AnchorParseError> {
    let [ComponentValue::Function { name, value }] = trim_whitespace_slice(values) else {
        return Err(AnchorParseError::NotAnchorFunction);
    };
    if !name.eq_ignore_ascii_case(expected) {
        return Err(AnchorParseError::NotAnchorFunction);
    }
    Ok(value)
}

/// The default `<anchor-size>` keyword for a property that accepts `anchor-size()`.
///
/// Spec: CSS Anchor Positioning Level 1 §5.1 — an omitted keyword behaves as whatever keyword
/// matches the axis of the property, so physical properties map to physical keywords and
/// logical properties map to logical keywords.
#[must_use]
pub fn anchor_size_default(property: &str) -> Option<AnchorSize> {
    let property = property.to_ascii_lowercase();
    let keyword = match property.as_str() {
        "width" | "min-width" | "max-width" | "left" | "right" | "margin-left" | "margin-right" => {
            AnchorSize::Width
        }
        "height" | "min-height" | "max-height" | "top" | "bottom" | "margin-top"
        | "margin-bottom" => AnchorSize::Height,
        "inline-size"
        | "min-inline-size"
        | "max-inline-size"
        | "inset-inline-start"
        | "inset-inline-end"
        | "margin-inline-start"
        | "margin-inline-end" => AnchorSize::Inline,
        "block-size" | "min-block-size" | "max-block-size" | "inset-block-start"
        | "inset-block-end" | "margin-block-start" | "margin-block-end" => AnchorSize::Block,
        _ => return None,
    };
    Some(keyword)
}

/// Physical axis of the containing block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Axis {
    /// Horizontal axis (physical left/right).
    Horizontal,
    /// Vertical axis (physical top/bottom).
    Vertical,
}

/// A physical side of a box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PhysicalSide {
    /// Top edge.
    Top,
    /// Right edge.
    Right,
    /// Bottom edge.
    Bottom,
    /// Left edge.
    Left,
}

impl PhysicalSide {
    /// The opposite side along the same axis.
    #[must_use]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Top => Self::Bottom,
            Self::Right => Self::Left,
            Self::Bottom => Self::Top,
            Self::Left => Self::Right,
        }
    }

    /// Axis this side belongs to.
    #[must_use]
    pub const fn axis(self) -> Axis {
        match self {
            Self::Top | Self::Bottom => Axis::Vertical,
            Self::Left | Self::Right => Axis::Horizontal,
        }
    }

    /// Whether this is the axis-minimum side (`top`/`left`).
    const fn is_min(self) -> bool {
        matches!(self, Self::Top | Self::Left)
    }
}

/// A CSS writing mode, as computed for `writing-mode`.
///
/// Spec: CSS Writing Modes Level 4 §3.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WritingMode {
    /// `horizontal-tb`.
    HorizontalTb,
    /// `vertical-rl`.
    VerticalRl,
    /// `vertical-lr`.
    VerticalLr,
    /// `sideways-rl`.
    SidewaysRl,
    /// `sideways-lr`.
    SidewaysLr,
}

impl WritingMode {
    /// Parses a `writing-mode` keyword, ASCII case-insensitively.
    #[must_use]
    pub fn parse_keyword(value: &str) -> Option<Self> {
        Some(match value.to_ascii_lowercase().as_str() {
            "horizontal-tb" => Self::HorizontalTb,
            "vertical-rl" => Self::VerticalRl,
            "vertical-lr" => Self::VerticalLr,
            "sideways-rl" => Self::SidewaysRl,
            "sideways-lr" => Self::SidewaysLr,
            _ => return None,
        })
    }

    /// Whether this is a vertical writing mode.
    #[must_use]
    pub const fn is_vertical(self) -> bool {
        matches!(
            self,
            Self::VerticalRl | Self::VerticalLr | Self::SidewaysRl | Self::SidewaysLr
        )
    }

    /// The block axis.
    #[must_use]
    pub const fn block_axis(self) -> Axis {
        match self {
            Self::HorizontalTb => Axis::Vertical,
            Self::VerticalRl | Self::VerticalLr | Self::SidewaysRl | Self::SidewaysLr => {
                Axis::Horizontal
            }
        }
    }

    /// The inline axis.
    #[must_use]
    pub const fn inline_axis(self) -> Axis {
        match self {
            Self::HorizontalTb => Axis::Horizontal,
            Self::VerticalRl | Self::VerticalLr | Self::SidewaysRl | Self::SidewaysLr => {
                Axis::Vertical
            }
        }
    }

    /// The block-start side (§6.1: block flow runs down, right-to-left, or left-to-right).
    #[must_use]
    pub const fn block_start_side(self) -> PhysicalSide {
        match self {
            Self::HorizontalTb => PhysicalSide::Top,
            Self::VerticalRl | Self::SidewaysRl => PhysicalSide::Right,
            Self::VerticalLr | Self::SidewaysLr => PhysicalSide::Left,
        }
    }

    /// The inline-start side for this writing mode and base direction.
    ///
    /// Spec: CSS Writing Modes 4 §6.4 (abstract-to-physical mappings).
    #[must_use]
    pub const fn inline_start_side(self, direction: Direction) -> PhysicalSide {
        match self {
            Self::HorizontalTb => match direction {
                Direction::Ltr => PhysicalSide::Left,
                Direction::Rtl => PhysicalSide::Right,
            },
            Self::VerticalRl | Self::VerticalLr | Self::SidewaysRl => match direction {
                Direction::Ltr => PhysicalSide::Top,
                Direction::Rtl => PhysicalSide::Bottom,
            },
            Self::SidewaysLr => match direction {
                Direction::Ltr => PhysicalSide::Bottom,
                Direction::Rtl => PhysicalSide::Top,
            },
        }
    }
}

/// Base direction, as computed for `direction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    /// `ltr`.
    Ltr,
    /// `rtl`.
    Rtl,
}

impl Direction {
    /// Parses a `direction` keyword, ASCII case-insensitively.
    #[must_use]
    pub fn parse_keyword(value: &str) -> Option<Self> {
        Some(match value.to_ascii_lowercase().as_str() {
            "ltr" => Self::Ltr,
            "rtl" => Self::Rtl,
            _ => return None,
        })
    }
}

/// An axis-aligned box in CSS pixels: an anchor box (border box) or a containing block.
///
/// Spec: CSS Anchor Positioning Level 1 §2 — anchor geometry is the border box of the anchor
/// element's principal box, in the positioned box's containing-block coordinate space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnchorBox {
    /// Left edge.
    pub left: f64,
    /// Top edge.
    pub top: f64,
    /// Width.
    pub width: f64,
    /// Height.
    pub height: f64,
}

impl AnchorBox {
    /// Creates a box from its edges and size.
    #[must_use]
    pub const fn new(left: f64, top: f64, width: f64, height: f64) -> Self {
        Self {
            left,
            top,
            width,
            height,
        }
    }

    /// Right edge (`left + width`).
    #[must_use]
    pub fn right(&self) -> f64 {
        self.left + self.width
    }

    /// Bottom edge (`top + height`).
    #[must_use]
    pub fn bottom(&self) -> f64 {
        self.top + self.height
    }

    /// Size along `axis`.
    #[must_use]
    pub const fn size(&self, axis: Axis) -> f64 {
        match axis {
            Axis::Horizontal => self.width,
            Axis::Vertical => self.height,
        }
    }

    /// Axis-minimum coordinate (`left` or `top`).
    #[must_use]
    pub const fn start(&self, axis: Axis) -> f64 {
        match axis {
            Axis::Horizontal => self.left,
            Axis::Vertical => self.top,
        }
    }

    /// Axis-maximum coordinate (`right` or `bottom`).
    #[must_use]
    pub fn end(&self, axis: Axis) -> f64 {
        match axis {
            Axis::Horizontal => self.right(),
            Axis::Vertical => self.bottom(),
        }
    }

    /// Coordinate of `side` on this box.
    #[must_use]
    pub fn side(&self, side: PhysicalSide) -> f64 {
        match side {
            PhysicalSide::Top => self.top,
            PhysicalSide::Right => self.right(),
            PhysicalSide::Bottom => self.bottom(),
            PhysicalSide::Left => self.left,
        }
    }
}

/// An inset property that may carry an `anchor()` value.
///
/// Spec: CSS Anchor Positioning Level 1 §3.2 and CSS Logical Properties Level 1 §2.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InsetProperty {
    /// `top`.
    Top,
    /// `right`.
    Right,
    /// `bottom`.
    Bottom,
    /// `left`.
    Left,
    /// `inset-block-start`.
    BlockStart,
    /// `inset-block-end`.
    BlockEnd,
    /// `inset-inline-start`.
    InlineStart,
    /// `inset-inline-end`.
    InlineEnd,
}

impl InsetProperty {
    /// Parses a computed property name, ASCII case-insensitively.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name.to_ascii_lowercase().as_str() {
            "top" => Self::Top,
            "right" => Self::Right,
            "bottom" => Self::Bottom,
            "left" => Self::Left,
            "inset-block-start" => Self::BlockStart,
            "inset-block-end" => Self::BlockEnd,
            "inset-inline-start" => Self::InlineStart,
            "inset-inline-end" => Self::InlineEnd,
            _ => return None,
        })
    }

    /// The CSS property name used as the computed-style key.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Right => "right",
            Self::Bottom => "bottom",
            Self::Left => "left",
            Self::BlockStart => "inset-block-start",
            Self::BlockEnd => "inset-block-end",
            Self::InlineStart => "inset-inline-start",
            Self::InlineEnd => "inset-inline-end",
        }
    }

    /// Physical axis this inset measures along.
    #[must_use]
    pub fn axis(self, writing_mode: WritingMode) -> Axis {
        match self {
            Self::Top | Self::Bottom => Axis::Vertical,
            Self::Right | Self::Left => Axis::Horizontal,
            Self::BlockStart | Self::BlockEnd => writing_mode.block_axis(),
            Self::InlineStart | Self::InlineEnd => writing_mode.inline_axis(),
        }
    }

    /// Physical edge this inset measures from.
    #[must_use]
    pub fn physical_side(self, ctx: &AnchorContext) -> PhysicalSide {
        match self {
            Self::Top => PhysicalSide::Top,
            Self::Right => PhysicalSide::Right,
            Self::Bottom => PhysicalSide::Bottom,
            Self::Left => PhysicalSide::Left,
            Self::BlockStart => ctx.block_start_side(),
            Self::BlockEnd => ctx.block_start_side().opposite(),
            Self::InlineStart => ctx.inline_start_side(),
            Self::InlineEnd => ctx.inline_start_side().opposite(),
        }
    }

    /// Signed distance from this property's containing-block edge to `coordinate`.
    fn offset_from(self, ctx: &AnchorContext, coordinate: f64) -> f64 {
        let edge = self.physical_side(ctx);
        let edge_coordinate = ctx.containing_block.side(edge);
        if edge.is_min() {
            coordinate - edge_coordinate
        } else {
            edge_coordinate - coordinate
        }
    }
}

/// Geometry and writing-mode context needed to resolve anchor functions.
///
/// Layout supplies the containing block; everything else defaults to the initial values of
/// `writing-mode` (`horizontal-tb`) and `direction` (`ltr`) so a bare context is usable.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnchorContext {
    /// The positioned box's pre-modification containing block, in CSS pixels.
    pub containing_block: AnchorBox,
    /// The containing block's writing mode; resolves the logical `start`/`end`/`block`/
    /// `inline` keywords.
    pub writing_mode: WritingMode,
    /// The containing block's base direction.
    pub direction: Direction,
    /// The positioned box's own writing mode; resolves `self-start`/`self-end`/
    /// `self-block`/`self-inline`.
    pub self_writing_mode: WritingMode,
    /// The positioned box's own base direction.
    pub self_direction: Direction,
    /// Value context for resolving relative lengths and `calc()` inside fallbacks.
    pub values: ValueContext,
}

impl AnchorContext {
    /// Creates a context whose own and containing-block writing modes agree.
    #[must_use]
    pub fn new(
        containing_block: AnchorBox,
        writing_mode: WritingMode,
        direction: Direction,
    ) -> Self {
        Self {
            containing_block,
            writing_mode,
            direction,
            self_writing_mode: writing_mode,
            self_direction: direction,
            values: ValueContext {
                is_vertical_writing_mode: writing_mode.is_vertical(),
                ..ValueContext::default()
            },
        }
    }

    /// Creates a context from computed `writing-mode`/`direction`, with `containing_block`
    /// supplied by layout.
    #[must_use]
    pub fn from_style(style: &ComputedStyle, containing_block: AnchorBox) -> Self {
        let writing_mode = match style.get("writing-mode") {
            Some(PropertyValue::Keyword(keyword)) => {
                WritingMode::parse_keyword(keyword).unwrap_or(WritingMode::HorizontalTb)
            }
            _ => WritingMode::HorizontalTb,
        };
        let direction = match style.get("direction") {
            Some(PropertyValue::Keyword(keyword)) => {
                Direction::parse_keyword(keyword).unwrap_or(Direction::Ltr)
            }
            _ => Direction::Ltr,
        };
        let mut context = Self::new(containing_block, writing_mode, direction);
        context.values.root_metrics = style.root_metrics().unwrap_or_default();
        context
    }

    /// Overrides the positioned box's own writing mode.
    #[must_use]
    pub fn with_self_writing_mode(
        mut self,
        writing_mode: WritingMode,
        direction: Direction,
    ) -> Self {
        self.self_writing_mode = writing_mode;
        self.self_direction = direction;
        self
    }

    /// Overrides the value context used for relative lengths (the vertical-writing flag is
    /// kept in sync with [`AnchorContext::writing_mode`]).
    #[must_use]
    pub fn with_values(mut self, values: ValueContext) -> Self {
        self.values = ValueContext {
            is_vertical_writing_mode: self.writing_mode.is_vertical(),
            ..values
        };
        self
    }

    /// The containing block's block axis.
    #[must_use]
    pub const fn block_axis(&self) -> Axis {
        self.writing_mode.block_axis()
    }

    /// The containing block's inline axis.
    #[must_use]
    pub const fn inline_axis(&self) -> Axis {
        self.writing_mode.inline_axis()
    }

    /// The positioned box's block axis.
    #[must_use]
    pub const fn self_block_axis(&self) -> Axis {
        self.self_writing_mode.block_axis()
    }

    /// The positioned box's inline axis.
    #[must_use]
    pub const fn self_inline_axis(&self) -> Axis {
        self.self_writing_mode.inline_axis()
    }

    /// The block-start side of the containing block.
    #[must_use]
    pub const fn block_start_side(&self) -> PhysicalSide {
        self.writing_mode.block_start_side()
    }

    /// The inline-start side of the containing block.
    #[must_use]
    pub const fn inline_start_side(&self) -> PhysicalSide {
        self.writing_mode.inline_start_side(self.direction)
    }

    /// The start side of `axis` in the containing block's writing mode: `start` and `0%`
    /// resolve here, and `end`/`100%` to the opposite side.
    #[must_use]
    pub const fn axis_start_side(&self, axis: Axis) -> PhysicalSide {
        if matches!(
            (axis, self.writing_mode.inline_axis()),
            (Axis::Horizontal, Axis::Horizontal) | (Axis::Vertical, Axis::Vertical)
        ) {
            self.inline_start_side()
        } else {
            self.block_start_side()
        }
    }

    /// The start side of `axis` in the positioned box's own writing mode.
    #[must_use]
    pub const fn self_axis_start_side(&self, axis: Axis) -> PhysicalSide {
        if matches!(
            (axis, self.self_writing_mode.inline_axis()),
            (Axis::Horizontal, Axis::Horizontal) | (Axis::Vertical, Axis::Vertical)
        ) {
            self.self_writing_mode
                .inline_start_side(self.self_direction)
        } else {
            self.self_writing_mode.block_start_side()
        }
    }

    /// Resolves a `<length-percentage>` against the containing block size in `axis`.
    fn resolve_length_percentage(&self, value: &LengthPercentage, axis: Axis) -> Option<f64> {
        let mut values = self.values;
        values.percentage_basis = Some(self.containing_block.size(axis));
        values.is_vertical_writing_mode = self.writing_mode.is_vertical();
        value.resolve(&values)
    }
}

/// Position of a percentage along an axis of the anchor box, from `start_side` toward its
/// opposite. `center` is the `50%` case.
fn percentage_position(
    anchor_box: &AnchorBox,
    axis: Axis,
    start_side: PhysicalSide,
    percentage: f64,
) -> f64 {
    let start = anchor_box.side(start_side);
    let end = anchor_box.side(start_side.opposite());
    debug_assert_eq!(start_side.axis(), axis);
    start + (end - start) * (percentage / 100.0)
}

/// Why an anchor function could not resolve to an anchor-relative length.
///
/// Spec: CSS Anchor Positioning Level 1 §3.2.1 and §5.1.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Unresolvable {
    /// There is no target (or default) anchor element for the function's `<anchor-name>`.
    MissingAnchor,
    /// A physical `<anchor-side>` keyword was used in an inset property of the other axis.
    AxisMismatch,
    /// The querying element is not an absolutely positioned box.
    NotAbsolutelyPositioned,
    /// The property does not accept `anchor-size()`.
    UnsupportedProperty,
    /// The fallback `<length-percentage>` itself could not be resolved (relative unit with
    /// no usable value context).
    UnresolvedFallback,
}

/// The result of resolving an `anchor()` or `anchor-size()` function.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AnchorValue {
    /// The function resolved to a length in CSS pixels.
    Resolved(f64),
    /// The anchor was unusable, and the function's fallback resolved to a length in CSS
    /// pixels.
    Fallback(f64),
    /// The anchor was unusable and no fallback was given: the declaration is invalid at
    /// computed-value time.
    Invalid(Unresolvable),
}

impl AnchorValue {
    /// The resolved length, whichever path produced it; `None` for an invalid function.
    #[must_use]
    pub fn length(&self) -> Option<f64> {
        match self {
            Self::Resolved(value) | Self::Fallback(value) => Some(*value),
            Self::Invalid(_) => None,
        }
    }

    /// Whether the declaration is invalid at computed-value time.
    #[must_use]
    pub fn is_invalid(&self) -> bool {
        matches!(self, Self::Invalid(_))
    }
}

/// Error parsing an `anchor()` or `anchor-size()` function.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnchorParseError {
    /// The component values are not a single `anchor( … )` / `anchor-size( … )` function.
    NotAnchorFunction,
    /// The argument list was empty where a required `<anchor-side>` was expected.
    Empty,
    /// The `<anchor-side>` was omitted from an `anchor()`.
    MissingSide,
    /// More than one `<anchor-side>` was given.
    DuplicateSide,
    /// More than one `<anchor-size>` keyword was given.
    DuplicateSize,
    /// More than one `<anchor-name>` was given.
    DuplicateAnchorName,
    /// The `<anchor-name>` was not a valid `<dashed-ident>`.
    InvalidAnchorName,
    /// The fallback was not a valid `<length-percentage>`.
    InvalidFallback,
    /// More than two comma-separated argument groups were given.
    TooManyArguments,
    /// A token appeared where an `<anchor-name>` or keyword was expected.
    UnexpectedToken,
}

impl fmt::Display for AnchorParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotAnchorFunction => "not a single anchor function",
            Self::Empty => "empty anchor function argument list",
            Self::MissingSide => "missing <anchor-side>",
            Self::DuplicateSide => "duplicate <anchor-side>",
            Self::DuplicateSize => "duplicate <anchor-size>",
            Self::DuplicateAnchorName => "duplicate <anchor-name>",
            Self::InvalidAnchorName => "invalid <anchor-name>",
            Self::InvalidFallback => "invalid fallback <length-percentage>",
            Self::TooManyArguments => "too many anchor function arguments",
            Self::UnexpectedToken => "unexpected token in anchor function",
        })
    }
}

impl std::error::Error for AnchorParseError {}

/// Whether the computed style establishes an absolutely positioned box.
///
/// Spec: CSS Anchor Positioning Level 1 §3.2.1 and §5.1.1, first resolvability condition;
/// CSS Position Level 3 §2 — `absolute` and `fixed` are the absolutely positioned boxes.
#[must_use]
pub fn is_absolutely_positioned(style: &ComputedStyle) -> bool {
    matches!(
        style.get("position"),
        Some(PropertyValue::Keyword(keyword))
            if keyword.eq_ignore_ascii_case("absolute") || keyword.eq_ignore_ascii_case("fixed")
    )
}

/// The `anchor-name` values registered by a computed style.
///
/// Reads the single-keyword computed form (`anchor-name: --a` computes to a keyword) and the
/// list form. `none` and absent both produce an empty vector.
///
/// Spec: CSS Anchor Positioning Level 1 §2.1.
#[must_use]
pub fn anchor_names(style: &ComputedStyle) -> Vec<AnchorName> {
    match style.get("anchor-name") {
        Some(PropertyValue::Keyword(keyword)) => AnchorName::parse(keyword).into_iter().collect(),
        Some(PropertyValue::Tokens(values)) => split_top_level_commas(values)
            .into_iter()
            .filter_map(|group| {
                let [ComponentValue::PreservedToken(Token::Ident(ident))] =
                    trim_whitespace_slice(group)
                else {
                    return None;
                };
                AnchorName::parse(ident)
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// The computed `position-anchor` value.
///
/// Spec: CSS Anchor Positioning Level 1 §2.4. `normal` behaves as `none` when `position-area`
/// is `none`, and as `auto` otherwise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PositionAnchor {
    /// `normal`.
    Normal,
    /// `none`.
    None,
    /// `auto`: use the implicit anchor element.
    Auto,
    /// `match-parent`: reuse the parent's default anchor.
    MatchParent,
    /// A named `<anchor-name>`.
    Named(AnchorName),
}

impl PositionAnchor {
    /// Reads the computed `position-anchor` value (initial: `normal`).
    #[must_use]
    pub fn from_style(style: &ComputedStyle) -> Self {
        match style.get("position-anchor") {
            Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("none") => {
                Self::None
            }
            Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("auto") => {
                Self::Auto
            }
            Some(PropertyValue::Keyword(keyword))
                if keyword.eq_ignore_ascii_case("match-parent") =>
            {
                Self::MatchParent
            }
            Some(PropertyValue::Keyword(keyword)) => {
                AnchorName::parse(keyword).map_or(Self::Normal, Self::Named)
            }
            _ => Self::Normal,
        }
    }
}

/// Whether computed `position-area` is `none` (its initial value).
fn position_area_is_none(style: &ComputedStyle) -> bool {
    match style.get("position-area") {
        None => true,
        Some(PropertyValue::Keyword(keyword)) => keyword.eq_ignore_ascii_case("none"),
        Some(_) => false,
    }
}

/// A laid-out anchor element: the element, the anchor names it declares, and its border box.
///
/// Spec: CSS Anchor Positioning Level 1 §2.1 and §2.3.
#[derive(Debug, Clone, PartialEq)]
pub struct AnchorCandidate<E> {
    /// The anchor element.
    pub element: E,
    /// The names declared by `anchor-name` on that element.
    pub names: Vec<AnchorName>,
    /// The element's laid-out border box, in the querying box's containing-block space.
    pub anchor_box: AnchorBox,
}

/// Named anchor elements available for anchor-function lookup.
///
/// Candidates must be registered in flat-tree order; the lookup algorithm relies on that for
/// the "last element in tree order" rule.
#[derive(Debug)]
pub struct AnchorResolver<E> {
    candidates: Vec<AnchorCandidate<E>>,
}

impl<E> Default for AnchorResolver<E> {
    fn default() -> Self {
        Self {
            candidates: Vec::new(),
        }
    }
}

impl<E> AnchorResolver<E> {
    /// Creates an empty resolver.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a laid-out anchor element under its `anchor-name` values.
    pub fn add(&mut self, element: E, names: Vec<AnchorName>, anchor_box: AnchorBox) {
        self.candidates.push(AnchorCandidate {
            element,
            names,
            anchor_box,
        });
    }

    /// The registered candidates, in registration (flat-tree) order.
    #[must_use]
    pub fn candidates(&self) -> &[AnchorCandidate<E>] {
        &self.candidates
    }
}

impl<E: Element> AnchorResolver<E> {
    /// Registers an element described by its computed style and laid-out box.
    ///
    /// Returns `false` (and registers nothing) when `anchor-name` is `none` or absent.
    pub fn add_from_style(
        &mut self,
        element: E,
        style: &ComputedStyle,
        anchor_box: AnchorBox,
    ) -> bool {
        let names = anchor_names(style);
        if names.is_empty() {
            return false;
        }
        self.add(element, names, anchor_box);
        true
    }

    /// Finds the target anchor element for `name` relative to `query`.
    ///
    /// Spec: CSS Anchor Positioning Level 1 §2.3 step 3 — the nearest ancestor with the name,
    /// otherwise the last element in tree order. Acceptability is modeled as "registered as a
    /// candidate"; layout-only conditions (containing-block and top-layer ordering,
    /// `anchor-scope`, skipped contents) are the embedder's responsibility when registering.
    #[must_use]
    pub fn find(&self, query: &E, name: &AnchorName) -> Option<&AnchorCandidate<E>> {
        let mut ancestor = query.parent_element();
        while let Some(current) = ancestor {
            if let Some(candidate) = self
                .candidates
                .iter()
                .find(|candidate| candidate.element == current && candidate.names.contains(name))
            {
                return Some(candidate);
            }
            ancestor = current.parent_element();
        }
        self.candidates
            .iter()
            .rev()
            .find(|candidate| candidate.names.contains(name))
    }

    /// The anchor box of the target anchor element for `name`, if any.
    #[must_use]
    pub fn find_box(&self, query: &E, name: &AnchorName) -> Option<AnchorBox> {
        self.find(query, name).map(|candidate| candidate.anchor_box)
    }

    /// Resolves the querying box's default anchor element and box.
    ///
    /// `implicit_anchor` is the host-language implicit anchor element (for example a popover
    /// invoker) and `parent_anchor` is the parent's default anchor for `match-parent`; both
    /// arrive through [`AnchorQuery`]. Returns `None` when the box has no default anchor.
    ///
    /// Spec: CSS Anchor Positioning Level 1 §2.4.
    #[must_use]
    pub fn default_anchor<'e>(
        &'e self,
        query: &'e AnchorQuery<'e, E>,
    ) -> Option<(&'e E, AnchorBox)> {
        match PositionAnchor::from_style(query.style) {
            PositionAnchor::None => None,
            PositionAnchor::Normal => {
                if position_area_is_none(query.style) {
                    None
                } else {
                    query.implicit_anchor
                }
            }
            PositionAnchor::Auto => query.implicit_anchor,
            PositionAnchor::MatchParent => query.parent_anchor,
            PositionAnchor::Named(name) => self
                .find(query.element, &name)
                .map(|candidate| (&candidate.element, candidate.anchor_box)),
        }
    }

    /// Resolves the computed inset property `inset` when it is a single `anchor()` function.
    ///
    /// Returns `None` when the property does not hold exactly one well-formed `anchor()`
    /// (for example a plain length, or an anchor function nested in `calc()`), meaning the
    /// value is not anchor-driven and needs no anchor resolution. A non-absolutely-positioned
    /// box, a missing anchor, and an axis mismatch resolve per §3.2.1: the function's fallback,
    /// or an invalid-at-computed-value-time result.
    #[must_use]
    pub fn resolve_inset(
        &self,
        query: &AnchorQuery<'_, E>,
        inset: InsetProperty,
    ) -> Option<AnchorValue> {
        let arguments = property_function(query.style, inset.name(), "anchor")?;
        let function = AnchorFunction::parse(arguments).ok()?;
        let axis = inset.axis(query.context.writing_mode);
        if !is_absolutely_positioned(query.style) {
            return Some(function.unresolved(
                &query.context,
                axis,
                Unresolvable::NotAbsolutelyPositioned,
            ));
        }
        let anchor: Option<AnchorBox> = self.anchor_box_for(query, function.name.as_ref());
        Some(function.resolve(inset, &query.context, anchor.as_ref()))
    }

    /// Resolves the computed `property` when it is a single `anchor-size()` function.
    ///
    /// Returns `None` when the property does not hold exactly one well-formed
    /// `anchor-size()`. A property outside the accepted `anchor-size()` set is invalid at
    /// computed-value time (§5.1); otherwise missing anchors and non-positioned boxes resolve
    /// as in [`AnchorResolver::resolve_inset`].
    #[must_use]
    pub fn resolve_size(&self, query: &AnchorQuery<'_, E>, property: &str) -> Option<AnchorValue> {
        let arguments = property_function(query.style, property, "anchor-size")?;
        let function = AnchorSizeFunction::parse(arguments).ok()?;
        let Some(default) = anchor_size_default(property) else {
            return Some(AnchorValue::Invalid(Unresolvable::UnsupportedProperty));
        };
        if !is_absolutely_positioned(query.style) {
            let axis = function.size.unwrap_or(default).axis(&query.context);
            return Some(function.unresolved(
                &query.context,
                axis,
                Unresolvable::NotAbsolutelyPositioned,
            ));
        }
        let anchor: Option<AnchorBox> = self.anchor_box_for(query, function.name.as_ref());
        Some(function.resolve(property, &query.context, anchor.as_ref()))
    }

    /// The anchor box a function resolves against: the named element, or the default anchor.
    fn anchor_box_for(
        &self,
        query: &AnchorQuery<'_, E>,
        name: Option<&AnchorName>,
    ) -> Option<AnchorBox> {
        match name {
            Some(name) => self.find_box(query.element, name),
            None => self.default_anchor(query).map(|(_, anchor_box)| anchor_box),
        }
    }
}

/// A querying positioned box: its element, computed style, and anchor context.
#[derive(Debug)]
pub struct AnchorQuery<'a, E> {
    /// The positioned element.
    pub element: &'a E,
    /// The positioned element's computed style.
    pub style: &'a ComputedStyle,
    /// Geometry and writing-mode context.
    pub context: AnchorContext,
    /// The host-language implicit anchor element and box (for `position-anchor: auto`).
    pub implicit_anchor: Option<(&'a E, AnchorBox)>,
    /// The parent's default anchor element and box (for `position-anchor: match-parent`).
    pub parent_anchor: Option<(&'a E, AnchorBox)>,
}

impl<'a, E> AnchorQuery<'a, E> {
    /// Creates a query with no implicit or parent anchor.
    #[must_use]
    pub fn new(element: &'a E, style: &'a ComputedStyle, context: AnchorContext) -> Self {
        Self {
            element,
            style,
            context,
            implicit_anchor: None,
            parent_anchor: None,
        }
    }

    /// Attaches the host-language implicit anchor element.
    #[must_use]
    pub fn with_implicit_anchor(mut self, element: &'a E, anchor_box: AnchorBox) -> Self {
        self.implicit_anchor = Some((element, anchor_box));
        self
    }

    /// Attaches the parent's default anchor element and box.
    #[must_use]
    pub fn with_parent_anchor(mut self, element: &'a E, anchor_box: AnchorBox) -> Self {
        self.parent_anchor = Some((element, anchor_box));
        self
    }
}

/// The arguments of the single `expected` function stored in a computed `property` value.
fn property_function<'a>(
    style: &'a ComputedStyle,
    property: &str,
    expected: &str,
) -> Option<&'a [ComponentValue]> {
    let PropertyValue::Tokens(values) = style.get(property)? else {
        return None;
    };
    let [ComponentValue::Function { name, value }] = trim_whitespace_slice(values) else {
        return None;
    };
    name.eq_ignore_ascii_case(expected)
        .then_some(value.as_slice())
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use ae_css::parser::{parse_component_values_str, trim_whitespace_slice};
    use ae_css::values::LengthUnit;

    use crate::computed::{ComputedStyle, PropertyValue};
    use crate::element::{TestElement, TestTree};

    use super::{
        AnchorBox, AnchorContext, AnchorFunction, AnchorName, AnchorParseError, AnchorQuery,
        AnchorResolver, AnchorSide, AnchorSize, AnchorSizeFunction, AnchorValue, Axis, Direction,
        InsetProperty, PhysicalSide, PositionAnchor, Unresolvable, WritingMode, anchor_names,
        anchor_size_default, is_absolutely_positioned,
    };

    /// Containing block: 400 x 300 at the origin.
    fn ctx() -> AnchorContext {
        AnchorContext::new(
            AnchorBox::new(0.0, 0.0, 400.0, 300.0),
            WritingMode::HorizontalTb,
            Direction::Ltr,
        )
    }

    /// Anchor box: 80 x 20 at (100, 50); right = 180, bottom = 70, center = (140, 60).
    fn anchor_box() -> AnchorBox {
        AnchorBox::new(100.0, 50.0, 80.0, 20.0)
    }

    /// Test helper: every literal passed here is a valid `<dashed-ident>`.
    fn name(value: &str) -> AnchorName {
        AnchorName::parse(value).unwrap_or_else(|| AnchorName(value.to_owned()))
    }

    fn tokens(input: &str) -> PropertyValue {
        let values = parse_component_values_str(input);
        PropertyValue::Tokens(trim_whitespace_slice(&values).to_vec())
    }

    fn style_of(properties: &[(&str, PropertyValue)]) -> ComputedStyle {
        let mut style = ComputedStyle::default();
        for (property, value) in properties {
            style.properties.insert(*property, value.clone());
        }
        style
    }

    fn anchored(side: AnchorSide) -> AnchorFunction {
        AnchorFunction {
            name: None,
            side,
            fallback: None,
        }
    }

    #[test]
    fn parses_anchor_function_with_name_side_and_fallback() {
        let values = parse_component_values_str("anchor(--tooltip bottom, 10px)");
        assert_eq!(
            AnchorFunction::from_component_values(&values),
            Ok(AnchorFunction {
                name: Some(name("--tooltip")),
                side: AnchorSide::Bottom,
                fallback: Some(ae_css::values::LengthPercentage::Length(
                    10.0,
                    LengthUnit::Px
                )),
            })
        );

        // The anchor name and the side are `&&`-combined, so either order is valid.
        let reversed = parse_component_values_str("anchor(bottom --tooltip)");
        assert_eq!(
            AnchorFunction::from_component_values(&reversed),
            Ok(AnchorFunction {
                name: Some(name("--tooltip")),
                side: AnchorSide::Bottom,
                fallback: None,
            })
        );

        // Empty fallback after the comma is the omitted-fallback case.
        let trailing = parse_component_values_str("anchor(top,)");
        assert_eq!(
            AnchorFunction::from_component_values(&trailing),
            Ok(AnchorFunction {
                name: None,
                side: AnchorSide::Top,
                fallback: None,
            })
        );
    }

    #[test]
    fn parses_percentage_center_and_keyword_sides() {
        let percentage = parse_component_values_str("anchor(40%)");
        assert_eq!(
            AnchorFunction::from_component_values(&percentage),
            Ok(AnchorFunction {
                name: None,
                side: AnchorSide::Percentage(40.0),
                fallback: None,
            })
        );

        let center = parse_component_values_str("anchor(center)");
        assert_eq!(
            AnchorFunction::from_component_values(&center),
            Ok(AnchorFunction {
                name: None,
                side: AnchorSide::Center,
                fallback: None,
            })
        );

        for (input, side) in [
            ("anchor(inside)", AnchorSide::Inside),
            ("anchor(outside)", AnchorSide::Outside),
            ("anchor(self-start)", AnchorSide::SelfStart),
            ("anchor(SELF-END)", AnchorSide::SelfEnd),
        ] {
            let values = parse_component_values_str(input);
            assert_eq!(
                AnchorFunction::from_component_values(&values),
                Ok(AnchorFunction {
                    name: None,
                    side,
                    fallback: None,
                }),
                "{input}"
            );
        }
    }

    #[test]
    fn rejects_malformed_anchor_functions() {
        for (input, expected) in [
            ("anchor()", AnchorParseError::Empty),
            ("anchor(--a)", AnchorParseError::MissingSide),
            ("anchor(--a top bottom)", AnchorParseError::DuplicateSide),
            ("anchor(--a --b top)", AnchorParseError::DuplicateAnchorName),
            (
                "anchor(--a top, 1px 2px)",
                AnchorParseError::InvalidFallback,
            ),
            (
                "anchor(--a top, 1px, 2px)",
                AnchorParseError::TooManyArguments,
            ),
            ("anchor(--a nonsense)", AnchorParseError::UnexpectedToken),
            ("anchor(10px)", AnchorParseError::UnexpectedToken),
        ] {
            let values = parse_component_values_str(input);
            assert_eq!(
                AnchorFunction::from_component_values(&values),
                Err(expected),
                "{input}"
            );
        }

        let not_anchor = parse_component_values_str("anchor-size(--a width)");
        assert_eq!(
            AnchorFunction::from_component_values(&not_anchor),
            Err(AnchorParseError::NotAnchorFunction)
        );

        let two_functions = parse_component_values_str("anchor(top) anchor(bottom)");
        assert_eq!(
            AnchorFunction::from_component_values(&two_functions),
            Err(AnchorParseError::NotAnchorFunction)
        );
    }

    #[test]
    fn parses_anchor_size_function_forms() {
        let values = parse_component_values_str("anchor-size(--panel inline, 5%)");
        assert_eq!(
            AnchorSizeFunction::from_component_values(&values),
            Ok(AnchorSizeFunction {
                name: Some(name("--panel")),
                size: Some(AnchorSize::Inline),
                fallback: Some(ae_css::values::LengthPercentage::Percentage(5.0)),
            })
        );

        let name_only = parse_component_values_str("anchor-size(--panel)");
        assert_eq!(
            AnchorSizeFunction::from_component_values(&name_only),
            Ok(AnchorSizeFunction {
                name: Some(name("--panel")),
                size: None,
                fallback: None,
            })
        );

        // Both argument groups are optional, so `anchor-size()` itself is valid.
        let empty = parse_component_values_str("anchor-size()");
        assert_eq!(
            AnchorSizeFunction::from_component_values(&empty),
            Ok(AnchorSizeFunction {
                name: None,
                size: None,
                fallback: None,
            })
        );

        let self_inline = parse_component_values_str("anchor-size(self-inline --panel)");
        assert_eq!(
            AnchorSizeFunction::from_component_values(&self_inline),
            Ok(AnchorSizeFunction {
                name: Some(name("--panel")),
                size: Some(AnchorSize::SelfInline),
                fallback: None,
            })
        );
    }

    #[test]
    fn rejects_malformed_anchor_size_functions() {
        for (input, expected) in [
            ("anchor-size(top)", AnchorParseError::UnexpectedToken),
            ("anchor-size(width height)", AnchorParseError::DuplicateSize),
            (
                "anchor-size(--a --b)",
                AnchorParseError::DuplicateAnchorName,
            ),
            (
                "anchor-size(width, 1px 2px)",
                AnchorParseError::InvalidFallback,
            ),
            (
                "anchor-size(width, 1px, 2px)",
                AnchorParseError::TooManyArguments,
            ),
        ] {
            let values = parse_component_values_str(input);
            assert_eq!(
                AnchorSizeFunction::from_component_values(&values),
                Err(expected),
                "{input}"
            );
        }
    }

    #[test]
    fn dashed_ident_validation() {
        assert_eq!(AnchorName::parse("--a"), Some(name("--a")));
        assert_eq!(
            AnchorName::parse("--tool-tip_2"),
            Some(name("--tool-tip_2"))
        );
        assert_eq!(AnchorName::parse("-a"), None);
        assert_eq!(AnchorName::parse("--"), None);
        assert_eq!(AnchorName::parse("none"), None);
        assert_eq!(AnchorName::parse("--a b"), None);
        assert_eq!(AnchorName::parse("--a, --b"), None);
    }

    #[test]
    fn context_and_property_names_come_from_the_computed_style() {
        let style = style_of(&[
            (
                "writing-mode",
                PropertyValue::Keyword("vertical-rl".to_owned()),
            ),
            ("direction", PropertyValue::Keyword("rtl".to_owned())),
        ]);
        let context = AnchorContext::from_style(&style, AnchorBox::new(0.0, 0.0, 100.0, 50.0));
        assert_eq!(context.writing_mode, WritingMode::VerticalRl);
        assert_eq!(context.direction, Direction::Rtl);
        assert_eq!(context.self_writing_mode, WritingMode::VerticalRl);
        assert_eq!(context.self_direction, Direction::Rtl);
        assert_eq!(context.block_axis(), Axis::Horizontal);
        assert_eq!(context.inline_start_side(), PhysicalSide::Bottom);
        assert_eq!(
            context.axis_start_side(Axis::Horizontal),
            PhysicalSide::Right
        );

        assert_eq!(
            InsetProperty::parse("INSET-INLINE-END"),
            Some(InsetProperty::InlineEnd)
        );
        assert_eq!(InsetProperty::InlineEnd.name(), "inset-inline-end");
        assert_eq!(InsetProperty::parse("width"), None);
        assert_eq!(
            WritingMode::parse_keyword("sideways-rl"),
            Some(WritingMode::SidewaysRl)
        );
        assert_eq!(
            WritingMode::parse_keyword("sideways-lr"),
            Some(WritingMode::SidewaysLr)
        );
        assert_eq!(Direction::parse_keyword("auto"), None);

        // Defaults are the initial `horizontal-tb` / `ltr` values.
        let initial = AnchorContext::from_style(&ComputedStyle::default(), ctx().containing_block);
        assert_eq!(initial.writing_mode, WritingMode::HorizontalTb);
        assert_eq!(initial.direction, Direction::Ltr);

        // Spec: CSS Writing Modes 4 §6.4 (abstract-to-physical mappings).
        assert_eq!(
            WritingMode::VerticalRl.inline_start_side(Direction::Rtl),
            PhysicalSide::Bottom
        );
        assert_eq!(
            WritingMode::SidewaysRl.inline_start_side(Direction::Ltr),
            PhysicalSide::Top
        );
        assert_eq!(
            WritingMode::SidewaysRl.inline_start_side(Direction::Rtl),
            PhysicalSide::Bottom
        );
        assert_eq!(
            WritingMode::SidewaysLr.inline_start_side(Direction::Ltr),
            PhysicalSide::Bottom
        );
        assert_eq!(
            WritingMode::SidewaysLr.inline_start_side(Direction::Rtl),
            PhysicalSide::Top
        );
    }

    #[test]
    fn resolves_physical_sides_against_the_containing_block() {
        let context = ctx();
        let anchor = anchor_box();

        // `left` measures from the containing block's left edge.
        assert_eq!(
            anchored(AnchorSide::Left).resolve(InsetProperty::Left, &context, Some(&anchor)),
            AnchorValue::Resolved(100.0)
        );
        assert_eq!(
            anchored(AnchorSide::Right).resolve(InsetProperty::Left, &context, Some(&anchor)),
            AnchorValue::Resolved(180.0)
        );

        // `right` measures from the containing block's right edge (400).
        assert_eq!(
            anchored(AnchorSide::Left).resolve(InsetProperty::Right, &context, Some(&anchor)),
            AnchorValue::Resolved(300.0)
        );
        assert_eq!(
            anchored(AnchorSide::Right).resolve(InsetProperty::Right, &context, Some(&anchor)),
            AnchorValue::Resolved(220.0)
        );

        // `top` / `bottom` are the vertical mirror image.
        assert_eq!(
            anchored(AnchorSide::Bottom).resolve(InsetProperty::Top, &context, Some(&anchor)),
            AnchorValue::Resolved(70.0)
        );
        assert_eq!(
            anchored(AnchorSide::Top).resolve(InsetProperty::Bottom, &context, Some(&anchor)),
            AnchorValue::Resolved(250.0)
        );
    }

    #[test]
    fn resolves_center_and_percentage_sides() {
        let context = ctx();
        let anchor = anchor_box();
        assert_eq!(
            anchored(AnchorSide::Center).resolve(InsetProperty::Left, &context, Some(&anchor)),
            AnchorValue::Resolved(140.0)
        );
        assert_eq!(
            anchored(AnchorSide::Percentage(25.0)).resolve(
                InsetProperty::Left,
                &context,
                Some(&anchor)
            ),
            AnchorValue::Resolved(120.0)
        );
        assert_eq!(
            anchored(AnchorSide::Center).resolve(InsetProperty::Top, &context, Some(&anchor)),
            AnchorValue::Resolved(60.0)
        );
        // Overshooting percentages are valid per the `<percentage>` grammar.
        assert_eq!(
            anchored(AnchorSide::Percentage(150.0)).resolve(
                InsetProperty::Left,
                &context,
                Some(&anchor)
            ),
            AnchorValue::Resolved(220.0)
        );
    }

    #[test]
    fn resolves_inside_and_outside_keywords() {
        let context = ctx();
        let anchor = anchor_box();
        assert_eq!(
            anchored(AnchorSide::Inside).resolve(InsetProperty::Top, &context, Some(&anchor)),
            AnchorValue::Resolved(50.0)
        );
        assert_eq!(
            anchored(AnchorSide::Outside).resolve(InsetProperty::Top, &context, Some(&anchor)),
            AnchorValue::Resolved(70.0)
        );
        assert_eq!(
            anchored(AnchorSide::Outside).resolve(InsetProperty::Left, &context, Some(&anchor)),
            AnchorValue::Resolved(180.0)
        );
        // `right`'s inside edge is the anchor's right edge: 400 - 180.
        assert_eq!(
            anchored(AnchorSide::Inside).resolve(InsetProperty::Right, &context, Some(&anchor)),
            AnchorValue::Resolved(220.0)
        );
    }

    #[test]
    fn start_and_end_follow_the_containing_block_writing_mode() {
        let ltr = ctx();
        let anchor = anchor_box();
        assert_eq!(
            anchored(AnchorSide::Start).resolve(InsetProperty::Left, &ltr, Some(&anchor)),
            AnchorValue::Resolved(100.0)
        );
        assert_eq!(
            anchored(AnchorSide::End).resolve(InsetProperty::Left, &ltr, Some(&anchor)),
            AnchorValue::Resolved(180.0)
        );

        // RTL: inline-start is the right edge, and 0% starts there too.
        let rtl = AnchorContext::new(
            AnchorBox::new(0.0, 0.0, 400.0, 300.0),
            WritingMode::HorizontalTb,
            Direction::Rtl,
        );
        assert_eq!(
            anchored(AnchorSide::Start).resolve(InsetProperty::Left, &rtl, Some(&anchor)),
            AnchorValue::Resolved(180.0)
        );
        assert_eq!(
            anchored(AnchorSide::End).resolve(InsetProperty::Right, &rtl, Some(&anchor)),
            AnchorValue::Resolved(300.0)
        );
        assert_eq!(
            anchored(AnchorSide::Percentage(0.0)).resolve(InsetProperty::Left, &rtl, Some(&anchor)),
            AnchorValue::Resolved(180.0)
        );
    }

    #[test]
    fn self_start_uses_the_positioned_box_writing_mode() {
        let context = ctx().with_self_writing_mode(WritingMode::HorizontalTb, Direction::Rtl);
        let anchor = anchor_box();
        assert_eq!(
            anchored(AnchorSide::Start).resolve(InsetProperty::Left, &context, Some(&anchor)),
            AnchorValue::Resolved(100.0)
        );
        assert_eq!(
            anchored(AnchorSide::SelfStart).resolve(InsetProperty::Left, &context, Some(&anchor)),
            AnchorValue::Resolved(180.0)
        );
        assert_eq!(
            anchored(AnchorSide::SelfEnd).resolve(InsetProperty::Left, &context, Some(&anchor)),
            AnchorValue::Resolved(100.0)
        );
    }

    #[test]
    fn vertical_writing_mode_maps_the_block_axis_to_horizontal() {
        let context = AnchorContext::new(
            AnchorBox::new(0.0, 0.0, 400.0, 300.0),
            WritingMode::VerticalRl,
            Direction::Ltr,
        );
        let anchor = anchor_box();
        assert_eq!(
            InsetProperty::BlockStart.axis(WritingMode::VerticalRl),
            Axis::Horizontal
        );
        assert_eq!(
            context.block_start_side(),
            PhysicalSide::Right,
            "vertical-rl block flow starts at the right edge"
        );

        // Block-start sees `start` as the block-start side (right); the inset measures
        // leftward from the containing block's right edge.
        assert_eq!(
            anchored(AnchorSide::Start).resolve(InsetProperty::BlockStart, &context, Some(&anchor)),
            AnchorValue::Resolved(220.0)
        );
        assert_eq!(
            anchored(AnchorSide::End).resolve(InsetProperty::BlockStart, &context, Some(&anchor)),
            AnchorValue::Resolved(300.0)
        );
        assert_eq!(
            anchored(AnchorSide::Center).resolve(
                InsetProperty::BlockStart,
                &context,
                Some(&anchor)
            ),
            AnchorValue::Resolved(260.0)
        );
    }

    #[test]
    fn a_physical_side_in_the_wrong_axis_is_unresolvable() {
        let context = ctx();
        let anchor = anchor_box();
        let mut function = anchored(AnchorSide::Top);

        // `top` in `left` violates the axis-matching resolvability condition.
        assert_eq!(
            function.resolve(InsetProperty::Left, &context, Some(&anchor)),
            AnchorValue::Invalid(Unresolvable::AxisMismatch)
        );

        // With a fallback, the function computes to the fallback instead: 5% of the
        // containing block width (400).
        function.fallback = Some(ae_css::values::LengthPercentage::Percentage(5.0));
        assert_eq!(
            function.resolve(InsetProperty::Left, &context, Some(&anchor)),
            AnchorValue::Fallback(20.0)
        );
    }

    #[test]
    fn missing_anchor_uses_the_fallback_or_invalidates() {
        let context = ctx();
        let function = anchored(AnchorSide::Bottom);
        assert_eq!(
            function.resolve(InsetProperty::Top, &context, None),
            AnchorValue::Invalid(Unresolvable::MissingAnchor)
        );

        // A percentage fallback resolves against the containing block height (300).
        let mut with_fallback = anchored(AnchorSide::Bottom);
        with_fallback.fallback = Some(ae_css::values::LengthPercentage::Percentage(10.0));
        assert_eq!(
            with_fallback.resolve(InsetProperty::Top, &context, None),
            AnchorValue::Fallback(30.0)
        );

        // A `calc()` fallback resolves through the shared value context.
        let calc_expression = ae_css::values::CalcExpr::parse_str("calc(10px + 2px)");
        assert!(calc_expression.is_ok(), "test calc must parse");
        let mut calc = anchored(AnchorSide::Bottom);
        calc.fallback = calc_expression
            .ok()
            .map(ae_css::values::LengthPercentage::Calc);
        assert_eq!(
            calc.resolve(InsetProperty::Top, &context, None),
            AnchorValue::Fallback(12.0)
        );
    }

    #[test]
    fn anchor_size_resolves_keywords_and_property_defaults() {
        let context = ctx();
        let anchor = anchor_box();
        let function = AnchorSizeFunction {
            name: None,
            size: None,
            fallback: None,
        };

        assert_eq!(
            function.resolve("width", &context, Some(&anchor)),
            AnchorValue::Resolved(80.0)
        );
        assert_eq!(
            function.resolve("height", &context, Some(&anchor)),
            AnchorValue::Resolved(20.0)
        );
        assert_eq!(
            function.resolve("inline-size", &context, Some(&anchor)),
            AnchorValue::Resolved(80.0)
        );
        assert_eq!(
            function.resolve("block-size", &context, Some(&anchor)),
            AnchorValue::Resolved(20.0)
        );

        // An explicit keyword overrides the property axis, with no axis restriction.
        let explicit = AnchorSizeFunction {
            name: None,
            size: Some(AnchorSize::Height),
            fallback: None,
        };
        assert_eq!(
            explicit.resolve("width", &context, Some(&anchor)),
            AnchorValue::Resolved(20.0)
        );

        // In vertical-rl the inline axis is vertical and the block axis horizontal.
        let vertical = AnchorContext::new(
            AnchorBox::new(0.0, 0.0, 400.0, 300.0),
            WritingMode::VerticalRl,
            Direction::Ltr,
        );
        assert_eq!(
            function.resolve("inline-size", &vertical, Some(&anchor)),
            AnchorValue::Resolved(20.0)
        );
        assert_eq!(
            function.resolve("block-size", &vertical, Some(&anchor)),
            AnchorValue::Resolved(80.0)
        );

        // `self-inline` follows the positioned box's own writing mode.
        let self_vertical = ctx().with_self_writing_mode(WritingMode::VerticalRl, Direction::Ltr);
        let self_inline = AnchorSizeFunction {
            name: None,
            size: Some(AnchorSize::SelfInline),
            fallback: None,
        };
        assert_eq!(
            self_inline.resolve("width", &self_vertical, Some(&anchor)),
            AnchorValue::Resolved(20.0)
        );
    }

    #[test]
    fn anchor_size_missing_anchor_falls_back() {
        let context = ctx();
        let function = AnchorSizeFunction {
            name: None,
            size: Some(AnchorSize::Width),
            fallback: None,
        };
        assert_eq!(
            function.resolve("width", &context, None),
            AnchorValue::Invalid(Unresolvable::MissingAnchor)
        );

        let with_fallback = AnchorSizeFunction {
            name: None,
            size: Some(AnchorSize::Width),
            fallback: Some(ae_css::values::LengthPercentage::Percentage(50.0)),
        };
        assert_eq!(
            with_fallback.resolve("width", &context, None),
            AnchorValue::Fallback(200.0)
        );
    }

    #[test]
    fn anchor_size_defaults_match_the_property_axis() {
        assert_eq!(anchor_size_default("width"), Some(AnchorSize::Width));
        assert_eq!(anchor_size_default("max-height"), Some(AnchorSize::Height));
        assert_eq!(
            anchor_size_default("inset-inline-start"),
            Some(AnchorSize::Inline)
        );
        assert_eq!(
            anchor_size_default("margin-block-end"),
            Some(AnchorSize::Block)
        );
        assert_eq!(anchor_size_default("color"), None);
    }

    #[test]
    fn nearest_ancestor_wins_over_later_tree_order() {
        let tree = Rc::new(TestTree::new());
        let parent = tree.add("div", None);
        let child = tree.add("div", Some(parent));
        let sibling = tree.add("div", None);
        let parent_el = tree.element(parent);
        let child_el = tree.element(child);
        let sibling_el = tree.element(sibling);

        let mut resolver = AnchorResolver::new();
        resolver.add(
            parent_el.clone(),
            vec![name("--tip")],
            AnchorBox::new(0.0, 0.0, 10.0, 10.0),
        );
        resolver.add(
            sibling_el.clone(),
            vec![name("--tip")],
            AnchorBox::new(200.0, 0.0, 10.0, 10.0),
        );

        assert_eq!(
            resolver.find_box(&child_el, &name("--tip")),
            Some(AnchorBox::new(0.0, 0.0, 10.0, 10.0))
        );
        // The sibling is not an ancestor, so the last element in tree order wins.
        assert_eq!(
            resolver.find_box(&sibling_el, &name("--other")),
            None,
            "names do not match"
        );
        let orphan = tree.add("div", None);
        assert_eq!(
            resolver.find_box(&tree.element(orphan), &name("--tip")),
            Some(AnchorBox::new(200.0, 0.0, 10.0, 10.0))
        );
        assert_eq!(resolver.candidates().len(), 2);
    }

    #[test]
    fn missing_names_are_not_registered() {
        let tree = Rc::new(TestTree::new());
        let element = tree.element(tree.add("div", None));
        let mut resolver = AnchorResolver::new();
        assert!(!resolver.add_from_style(
            element.clone(),
            &style_of(&[("anchor-name", PropertyValue::Keyword("none".to_owned()))]),
            AnchorBox::new(0.0, 0.0, 1.0, 1.0),
        ));
        assert!(resolver.add_from_style(
            element,
            &style_of(&[("anchor-name", tokens("--a, --b"))]),
            AnchorBox::new(0.0, 0.0, 1.0, 1.0),
        ));
        assert_eq!(resolver.candidates().len(), 1);
        assert_eq!(
            resolver.candidates()[0].names,
            vec![name("--a"), name("--b")]
        );
    }

    #[test]
    fn anchor_name_lists_parse_from_computed_style() {
        assert_eq!(
            anchor_names(&style_of(&[(
                "anchor-name",
                PropertyValue::Keyword("--panel".to_owned())
            )])),
            vec![name("--panel")]
        );
        assert_eq!(
            anchor_names(&style_of(&[("anchor-name", tokens("--a, --b"))])),
            vec![name("--a"), name("--b")]
        );
        assert_eq!(
            anchor_names(&style_of(&[(
                "anchor-name",
                PropertyValue::Keyword("none".to_owned())
            )])),
            Vec::new()
        );
        assert_eq!(anchor_names(&ComputedStyle::default()), Vec::new());
    }

    #[test]
    fn named_position_anchor_resolves_an_inset() {
        let tree = Rc::new(TestTree::new());
        let root = tree.add("div", None);
        let child = tree.add("div", Some(root));
        let root_el = tree.element(root);
        let child_el = tree.element(child);

        let mut resolver = AnchorResolver::new();
        resolver.add_from_style(
            root_el,
            &style_of(&[("anchor-name", PropertyValue::Keyword("--tip".to_owned()))]),
            anchor_box(),
        );

        let style = style_of(&[
            ("position", PropertyValue::Keyword("absolute".to_owned())),
            (
                "position-anchor",
                PropertyValue::Keyword("--tip".to_owned()),
            ),
            ("top", tokens("anchor(inside)")),
        ]);
        let query = AnchorQuery::new(&child_el, &style, ctx());
        assert_eq!(
            PositionAnchor::from_style(&style),
            PositionAnchor::Named(name("--tip"))
        );
        assert_eq!(
            resolver.resolve_inset(&query, InsetProperty::Top),
            Some(AnchorValue::Resolved(50.0))
        );
        // A plain length is not anchor-driven.
        let plain = style_of(&[
            ("position", PropertyValue::Keyword("absolute".to_owned())),
            (
                "top",
                PropertyValue::LengthPercentage(ae_css::values::LengthPercentage::Length(
                    4.0,
                    LengthUnit::Px,
                )),
            ),
        ]);
        let plain_query = AnchorQuery::new(&child_el, &plain, ctx());
        assert_eq!(
            resolver.resolve_inset(&plain_query, InsetProperty::Top),
            None
        );
    }

    #[test]
    fn position_anchor_none_and_normal_depend_on_position_area() {
        let tree = Rc::new(TestTree::new());
        let anchor_el = tree.element(tree.add("div", None));
        let query_el = tree.element(tree.add("div", None));
        let resolver = AnchorResolver::new();
        let anchor = anchor_box();

        // `normal` with `position-area: none` (the initial value) has no default anchor.
        let normal = style_of(&[
            ("position", PropertyValue::Keyword("absolute".to_owned())),
            ("top", tokens("anchor(bottom)")),
        ]);
        let query =
            AnchorQuery::new(&query_el, &normal, ctx()).with_implicit_anchor(&anchor_el, anchor);
        assert_eq!(resolver.default_anchor(&query), None);
        assert_eq!(
            resolver.resolve_inset(&query, InsetProperty::Top),
            Some(AnchorValue::Invalid(Unresolvable::MissingAnchor))
        );

        // `normal` with a non-none `position-area` behaves as `auto`.
        let mut with_area = normal.clone();
        with_area
            .properties
            .insert("position-area", PropertyValue::Keyword("top".to_owned()));
        let query =
            AnchorQuery::new(&query_el, &with_area, ctx()).with_implicit_anchor(&anchor_el, anchor);
        assert_eq!(resolver.default_anchor(&query), Some((&anchor_el, anchor)));
        assert_eq!(
            resolver.resolve_inset(&query, InsetProperty::Top),
            Some(AnchorValue::Resolved(70.0))
        );

        // Explicit `none` never yields a default anchor.
        let mut none = with_area.clone();
        none.properties
            .insert("position-anchor", PropertyValue::Keyword("none".to_owned()));
        let query =
            AnchorQuery::new(&query_el, &none, ctx()).with_implicit_anchor(&anchor_el, anchor);
        assert_eq!(resolver.default_anchor(&query), None);
    }

    #[test]
    fn match_parent_reuses_the_parent_default_anchor() {
        let tree = Rc::new(TestTree::new());
        let parent_el = tree.element(tree.add("div", None));
        let child_el = tree.element(tree.add("div", None));
        let resolver: AnchorResolver<TestElement> = AnchorResolver::new();
        let parent_box = AnchorBox::new(200.0, 50.0, 10.0, 10.0);

        let style = style_of(&[
            ("position", PropertyValue::Keyword("absolute".to_owned())),
            (
                "position-anchor",
                PropertyValue::Keyword("match-parent".to_owned()),
            ),
            ("top", tokens("anchor(top)")),
        ]);
        let query =
            AnchorQuery::new(&child_el, &style, ctx()).with_parent_anchor(&parent_el, parent_box);
        assert_eq!(
            PositionAnchor::from_style(&style),
            PositionAnchor::MatchParent
        );
        assert_eq!(
            resolver.default_anchor(&query),
            Some((&parent_el, parent_box))
        );
        assert_eq!(
            resolver.resolve_inset(&query, InsetProperty::Top),
            Some(AnchorValue::Resolved(50.0))
        );
    }

    #[test]
    fn non_positioned_boxes_are_invalid_at_computed_value_time() {
        let tree = Rc::new(TestTree::new());
        let anchor_el = tree.element(tree.add("div", None));
        let query_el = tree.element(tree.add("div", None));
        let mut resolver = AnchorResolver::new();
        resolver.add(anchor_el, vec![name("--tip")], anchor_box());

        let static_style = style_of(&[("top", tokens("anchor(--tip bottom)"))]);
        assert!(!is_absolutely_positioned(&static_style));
        let query = AnchorQuery::new(&query_el, &static_style, ctx());
        assert_eq!(
            resolver.resolve_inset(&query, InsetProperty::Top),
            Some(AnchorValue::Invalid(Unresolvable::NotAbsolutelyPositioned))
        );

        // The fallback takes over once the box is positioned but the anchor is absent.
        let falling_back = style_of(&[
            ("position", PropertyValue::Keyword("fixed".to_owned())),
            ("bottom", tokens("anchor(--ghost bottom, 10px)")),
        ]);
        let query = AnchorQuery::new(&query_el, &falling_back, ctx());
        assert_eq!(
            resolver.resolve_inset(&query, InsetProperty::Bottom),
            Some(AnchorValue::Fallback(10.0))
        );
    }

    #[test]
    fn unsupported_anchor_size_property_is_invalid() {
        let tree = Rc::new(TestTree::new());
        let anchor_el = tree.element(tree.add("div", None));
        let query_el = tree.element(tree.add("div", None));
        let mut resolver = AnchorResolver::new();
        resolver.add(anchor_el, vec![name("--tip")], anchor_box());

        let style = style_of(&[
            ("position", PropertyValue::Keyword("absolute".to_owned())),
            ("color", tokens("anchor-size(--tip width)")),
        ]);
        let query = AnchorQuery::new(&query_el, &style, ctx());
        assert_eq!(
            resolver.resolve_size(&query, "color"),
            Some(AnchorValue::Invalid(Unresolvable::UnsupportedProperty))
        );

        let sized = style_of(&[
            ("position", PropertyValue::Keyword("absolute".to_owned())),
            ("width", tokens("anchor-size(--tip width)")),
        ]);
        let query = AnchorQuery::new(&query_el, &sized, ctx());
        assert_eq!(
            resolver.resolve_size(&query, "width"),
            Some(AnchorValue::Resolved(80.0))
        );
        assert_eq!(AnchorValue::Resolved(80.0).length(), Some(80.0));
        assert!(!AnchorValue::Resolved(80.0).is_invalid());
        assert!(AnchorValue::Invalid(Unresolvable::MissingAnchor).is_invalid());
    }
}
