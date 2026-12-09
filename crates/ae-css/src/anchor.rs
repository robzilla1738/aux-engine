//! CSS Anchor Positioning Level 1: anchor names, `anchor()`/`anchor-size()`, `<position-area>`,
//! and the `position-try*` fallback properties.
//!
//! Spec: W3C CSS Anchor Positioning Module Level 1 §2.1 (`anchor-name`), §2.4
//! (`position-anchor`), §3.1 (`position-area`), §3.2 (`anchor()`), §5.1 (`anchor-size()`),
//! and §6.1–§6.3 (`position-try-fallbacks`, `position-try-order`, `position-try`).
//!
//! The parser is purely syntactic: it validates the value grammars and keeps anchor references
//! (`<dashed-ident>`) symbolic. Resolving those references against a laid-out anchor box is the
//! job of the style and layout layers (`ae-style`, `ae-layout`), which consume these typed values.
//!
//! CSS-wide keywords (`initial`, `inherit`, `unset`, `revert`, `revert-layer`) are handled by the
//! cascade layer before property values reach this module, matching the other value parsers in
//! this crate.

use std::fmt;

use crate::parser::{ComponentValue, split_top_level_commas, trim_whitespace_slice};
use crate::tokenizer::Token;
use crate::values::LengthPercentage;

/// Errors produced when parsing CSS Anchor Positioning values.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §2.1, §3.1, §3.2, §5.1, and §6.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorParseError {
    /// Input was empty where a value was required.
    Empty,
    /// Unrecognized or unexpected token / syntax.
    InvalidSyntax,
    /// A name or identifier is not a valid `<dashed-ident>`.
    InvalidAnchorName,
    /// The `<length-percentage>` fallback argument of an anchor function is invalid.
    InvalidFallback,
    /// A `<position-area>` keyword list is malformed or mixes incompatible axes.
    InvalidPositionArea,
    /// The property does not accept any anchor-positioning value.
    UnsupportedProperty,
    /// An anchor function appeared in a property that does not accept it.
    FunctionNotAllowed,
    /// The property accepts anchor functions, but this value is not one.
    NotAnchorValue,
}

impl fmt::Display for AnchorParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("empty CSS anchor positioning value"),
            Self::InvalidSyntax => f.write_str("invalid CSS anchor positioning value syntax"),
            Self::InvalidAnchorName => f.write_str("invalid anchor name: expected a dashed ident"),
            Self::InvalidFallback => f.write_str("invalid anchor function fallback value"),
            Self::InvalidPositionArea => f.write_str("invalid CSS position-area value"),
            Self::UnsupportedProperty => {
                f.write_str("property does not accept anchor positioning values")
            }
            Self::FunctionNotAllowed => {
                f.write_str("anchor function is not allowed in this property")
            }
            Self::NotAnchorValue => f.write_str("value is not an anchor positioning value"),
        }
    }
}

impl std::error::Error for AnchorParseError {}

/// Returns `true` if `value` is a syntactically valid `<dashed-ident>`.
///
/// Spec: W3C CSS Values and Units Module Level 4 §3.2 (`<dashed-ident>`) and
/// W3C CSS Syntax Module Level 3 §4.3.1 (ident code points).
fn is_dashed_ident(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("--") else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    // Name code points: ASCII letters, digits, `-`, `_`, and any code point >= U+0080.
    rest.chars()
        .all(|ch| ch == '-' || ch == '_' || ch.is_ascii_alphanumeric() || !ch.is_ascii())
}

/// An `<anchor-name>`: a `<dashed-ident>` identifying an anchor element.
///
/// Anchor names are case-sensitive and are matched per the tree-scoped name rules.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §2.1.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AnchorName(String);

impl AnchorName {
    /// Creates an anchor name, validating the `<dashed-ident>` grammar.
    ///
    /// # Errors
    /// Returns [`AnchorParseError::InvalidAnchorName`] when `value` is not a `<dashed-ident>`.
    pub fn new(value: &str) -> Result<Self, AnchorParseError> {
        if is_dashed_ident(value) {
            Ok(Self(value.to_owned()))
        } else {
            Err(AnchorParseError::InvalidAnchorName)
        }
    }

    /// Parses an identifier as an anchor name.
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        if is_dashed_ident(ident) {
            Some(Self(ident.to_owned()))
        } else {
            None
        }
    }

    /// Returns the name including its leading `--`.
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

/// The parsed value of the `anchor-name` property.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §2.1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnchorNameValue {
    /// `none`.
    None,
    /// One or more comma-separated `<anchor-name>` values.
    Names(Vec<AnchorName>),
}

impl AnchorNameValue {
    /// Returns the declared anchor names, or an empty slice for `none`.
    #[must_use]
    pub fn names(&self) -> &[AnchorName] {
        match self {
            Self::None => &[],
            Self::Names(names) => names,
        }
    }
}

impl fmt::Display for AnchorNameValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("none"),
            Self::Names(names) => {
                for (index, name) in names.iter().enumerate() {
                    if index > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{name}")?;
                }
                Ok(())
            }
        }
    }
}

/// The parsed value of the `position-anchor` property.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §2.4.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PositionAnchor {
    /// `normal` (the initial value).
    Normal,
    /// `none`.
    None,
    /// `auto`: use the implicit anchor element, if any.
    Auto,
    /// A `<anchor-name>` selecting the default anchor element.
    Name(AnchorName),
    /// `match-parent`: reuse the parent's default anchor element.
    MatchParent,
}

impl PositionAnchor {
    /// Returns the referenced anchor name, if this value names one.
    #[must_use]
    pub fn anchor_name(&self) -> Option<&AnchorName> {
        match self {
            Self::Name(name) => Some(name),
            Self::Normal | Self::None | Self::Auto | Self::MatchParent => None,
        }
    }
}

impl fmt::Display for PositionAnchor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Normal => f.write_str("normal"),
            Self::None => f.write_str("none"),
            Self::Auto => f.write_str("auto"),
            Self::Name(name) => write!(f, "{name}"),
            Self::MatchParent => f.write_str("match-parent"),
        }
    }
}

/// The `<anchor-side>` argument of `anchor()`.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §3.2.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AnchorSide {
    /// `inside`: the edge of the anchor box on the same side as the inset property.
    Inside,
    /// `outside`: the edge of the anchor box opposite the inset property.
    Outside,
    /// `top`.
    Top,
    /// `right`.
    Right,
    /// `bottom`.
    Bottom,
    /// `left`.
    Left,
    /// `start`.
    Start,
    /// `end`.
    End,
    /// `self-start`.
    SelfStart,
    /// `self-end`.
    SelfEnd,
    /// A `<percentage>` between the start and end edges (`50.0` = `50%`).
    Percentage(f64),
    /// `center`, equivalent to `50%`.
    Center,
}

impl AnchorSide {
    fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "inside" => Some(Self::Inside),
            "outside" => Some(Self::Outside),
            "top" => Some(Self::Top),
            "right" => Some(Self::Right),
            "bottom" => Some(Self::Bottom),
            "left" => Some(Self::Left),
            "start" => Some(Self::Start),
            "end" => Some(Self::End),
            "self-start" => Some(Self::SelfStart),
            "self-end" => Some(Self::SelfEnd),
            "center" => Some(Self::Center),
            _ => None,
        }
    }

    /// Returns `true` if this side can only be used in one physical axis.
    #[must_use]
    pub fn is_physical(self) -> bool {
        matches!(self, Self::Top | Self::Right | Self::Bottom | Self::Left)
    }
}

/// A parsed `anchor()` function.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §3.2.
#[derive(Debug, Clone, PartialEq)]
pub struct AnchorFunction {
    /// The `<anchor-name>` argument; `None` selects the default anchor element.
    pub anchor_name: Option<AnchorName>,
    /// The `<anchor-side>` argument.
    pub side: AnchorSide,
    /// The optional `<length-percentage>` fallback used when the reference is unresolvable.
    pub fallback: Option<LengthPercentage>,
}

impl AnchorFunction {
    /// Parses the arguments of an `anchor()` function (the component values between the
    /// parentheses).
    ///
    /// The `<anchor-name>` and `<anchor-side>` arguments are accepted in either order. A trailing
    /// comma with the fallback omitted (`anchor(top,)`) is allowed by the argument grammar.
    ///
    /// # Errors
    /// Returns [`AnchorParseError`] when the argument grammar is invalid.
    pub fn parse_args(args: &[ComponentValue]) -> Result<Self, AnchorParseError> {
        let (head, fallback) = split_function_args(args)?;
        let mut anchor_name = None;
        let mut side = None;
        for value in head {
            match value {
                ComponentValue::PreservedToken(Token::Whitespace) => {}
                ComponentValue::PreservedToken(Token::Ident(ident)) => {
                    if let Some(name) = AnchorName::from_ident(ident) {
                        if anchor_name.replace(name).is_some() {
                            return Err(AnchorParseError::InvalidSyntax);
                        }
                    } else {
                        let parsed =
                            AnchorSide::from_ident(ident).ok_or(AnchorParseError::InvalidSyntax)?;
                        if side.replace(parsed).is_some() {
                            return Err(AnchorParseError::InvalidSyntax);
                        }
                    }
                }
                ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
                    if side.replace(AnchorSide::Percentage(*value)).is_some() {
                        return Err(AnchorParseError::InvalidSyntax);
                    }
                }
                _ => return Err(AnchorParseError::InvalidSyntax),
            }
        }
        let side = side.ok_or(AnchorParseError::InvalidSyntax)?;
        Ok(Self {
            anchor_name,
            side,
            fallback,
        })
    }
}

/// The `<anchor-size>` argument of `anchor-size()`.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §5.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnchorSize {
    /// `width`.
    Width,
    /// `height`.
    Height,
    /// `block`.
    Block,
    /// `inline`.
    Inline,
    /// `self-block`.
    SelfBlock,
    /// `self-inline`.
    SelfInline,
}

impl AnchorSize {
    /// Parses an `<anchor-size>` keyword (ASCII case-insensitive).
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "width" => Some(Self::Width),
            "height" => Some(Self::Height),
            "block" => Some(Self::Block),
            "inline" => Some(Self::Inline),
            "self-block" => Some(Self::SelfBlock),
            "self-inline" => Some(Self::SelfInline),
            _ => None,
        }
    }

    /// Returns the canonical keyword spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Width => "width",
            Self::Height => "height",
            Self::Block => "block",
            Self::Inline => "inline",
            Self::SelfBlock => "self-block",
            Self::SelfInline => "self-inline",
        }
    }
}

impl fmt::Display for AnchorSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A parsed `anchor-size()` function.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §5.1.
#[derive(Debug, Clone, PartialEq)]
pub struct AnchorSizeFunction {
    /// The `<anchor-name>` argument; `None` selects the default anchor element.
    pub anchor_name: Option<AnchorName>,
    /// The `<anchor-size>` argument; `None` defaults to the axis of the property.
    pub size: Option<AnchorSize>,
    /// The optional `<length-percentage>` fallback used when the reference is unresolvable.
    pub fallback: Option<LengthPercentage>,
}

impl AnchorSizeFunction {
    /// Parses the arguments of an `anchor-size()` function.
    ///
    /// Accepts `anchor-size()`, an optional `<anchor-name>` and/or `<anchor-size>` in either
    /// order, and the optional `, <length-percentage>` fallback. When the fallback is given with
    /// no name or size (`anchor-size(, 10%)`), the `<anchor-size>` defaults to the axis of the
    /// property the function appears in (§5.1).
    ///
    /// # Errors
    /// Returns [`AnchorParseError`] when the argument grammar is invalid.
    pub fn parse_args(args: &[ComponentValue]) -> Result<Self, AnchorParseError> {
        let (head, fallback) = split_function_args(args)?;
        let mut anchor_name = None;
        let mut size = None;
        for value in head {
            match value {
                ComponentValue::PreservedToken(Token::Whitespace) => {}
                ComponentValue::PreservedToken(Token::Ident(ident)) => {
                    if let Some(name) = AnchorName::from_ident(ident) {
                        if anchor_name.replace(name).is_some() {
                            return Err(AnchorParseError::InvalidSyntax);
                        }
                    } else {
                        let parsed =
                            AnchorSize::from_ident(ident).ok_or(AnchorParseError::InvalidSyntax)?;
                        if size.replace(parsed).is_some() {
                            return Err(AnchorParseError::InvalidSyntax);
                        }
                    }
                }
                _ => return Err(AnchorParseError::InvalidSyntax),
            }
        }
        Ok(Self {
            anchor_name,
            size,
            fallback,
        })
    }
}

/// A single `<position-area>` keyword.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §3.1.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PositionAreaKeyword {
    /// `left`.
    Left,
    /// `right`.
    Right,
    /// `span-left`.
    SpanLeft,
    /// `span-right`.
    SpanRight,
    /// `x-start`.
    XStart,
    /// `x-end`.
    XEnd,
    /// `span-x-start`.
    SpanXStart,
    /// `span-x-end`.
    SpanXEnd,
    /// `self-x-start`.
    SelfXStart,
    /// `self-x-end`.
    SelfXEnd,
    /// `span-self-x-start`.
    SpanSelfXStart,
    /// `span-self-x-end`.
    SpanSelfXEnd,
    /// `top`.
    Top,
    /// `bottom`.
    Bottom,
    /// `span-top`.
    SpanTop,
    /// `span-bottom`.
    SpanBottom,
    /// `y-start`.
    YStart,
    /// `y-end`.
    YEnd,
    /// `span-y-start`.
    SpanYStart,
    /// `span-y-end`.
    SpanYEnd,
    /// `self-y-start`.
    SelfYStart,
    /// `self-y-end`.
    SelfYEnd,
    /// `span-self-y-start`.
    SpanSelfYStart,
    /// `span-self-y-end`.
    SpanSelfYEnd,
    /// `block-start`.
    BlockStart,
    /// `block-end`.
    BlockEnd,
    /// `span-block-start`.
    SpanBlockStart,
    /// `span-block-end`.
    SpanBlockEnd,
    /// `inline-start`.
    InlineStart,
    /// `inline-end`.
    InlineEnd,
    /// `span-inline-start`.
    SpanInlineStart,
    /// `span-inline-end`.
    SpanInlineEnd,
    /// `self-block-start`.
    SelfBlockStart,
    /// `self-block-end`.
    SelfBlockEnd,
    /// `span-self-block-start`.
    SpanSelfBlockStart,
    /// `span-self-block-end`.
    SpanSelfBlockEnd,
    /// `self-inline-start`.
    SelfInlineStart,
    /// `self-inline-end`.
    SelfInlineEnd,
    /// `span-self-inline-start`.
    SpanSelfInlineStart,
    /// `span-self-inline-end`.
    SpanSelfInlineEnd,
    /// `start`.
    Start,
    /// `end`.
    End,
    /// `span-start`.
    SpanStart,
    /// `span-end`.
    SpanEnd,
    /// `self-start`.
    SelfStart,
    /// `self-end`.
    SelfEnd,
    /// `span-self-start`.
    SpanSelfStart,
    /// `span-self-end`.
    SpanSelfEnd,
    /// `center`.
    Center,
    /// `span-all`.
    SpanAll,
}

/// The axis a [`PositionAreaKeyword`] addresses, when it names one explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PositionAreaAxis {
    /// Physical horizontal axis (`left`, `right`, `x-start`, `x-end`).
    Horizontal,
    /// Physical vertical axis (`top`, `bottom`, `y-start`, `y-end`).
    Vertical,
    /// Block axis (`block-start`, `block-end`).
    Block,
    /// Inline axis (`inline-start`, `inline-end`).
    Inline,
}

/// Grammar production each `<position-area>` keyword belongs to, used to validate pairs.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §3.1.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeywordCategory {
    /// `center` and `span-all`, which appear in every production.
    General,
    Horizontal,
    Vertical,
    Block,
    Inline,
    SelfBlock,
    SelfInline,
    StartEnd,
    SelfStartEnd,
}

impl PositionAreaKeyword {
    /// Parses a `<position-area>` keyword (ASCII case-insensitive).
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "span-left" => Some(Self::SpanLeft),
            "span-right" => Some(Self::SpanRight),
            "x-start" => Some(Self::XStart),
            "x-end" => Some(Self::XEnd),
            "span-x-start" => Some(Self::SpanXStart),
            "span-x-end" => Some(Self::SpanXEnd),
            "self-x-start" => Some(Self::SelfXStart),
            "self-x-end" => Some(Self::SelfXEnd),
            "span-self-x-start" => Some(Self::SpanSelfXStart),
            "span-self-x-end" => Some(Self::SpanSelfXEnd),
            "top" => Some(Self::Top),
            "bottom" => Some(Self::Bottom),
            "span-top" => Some(Self::SpanTop),
            "span-bottom" => Some(Self::SpanBottom),
            "y-start" => Some(Self::YStart),
            "y-end" => Some(Self::YEnd),
            "span-y-start" => Some(Self::SpanYStart),
            "span-y-end" => Some(Self::SpanYEnd),
            "self-y-start" => Some(Self::SelfYStart),
            "self-y-end" => Some(Self::SelfYEnd),
            "span-self-y-start" => Some(Self::SpanSelfYStart),
            "span-self-y-end" => Some(Self::SpanSelfYEnd),
            "block-start" => Some(Self::BlockStart),
            "block-end" => Some(Self::BlockEnd),
            "span-block-start" => Some(Self::SpanBlockStart),
            "span-block-end" => Some(Self::SpanBlockEnd),
            "inline-start" => Some(Self::InlineStart),
            "inline-end" => Some(Self::InlineEnd),
            "span-inline-start" => Some(Self::SpanInlineStart),
            "span-inline-end" => Some(Self::SpanInlineEnd),
            "self-block-start" => Some(Self::SelfBlockStart),
            "self-block-end" => Some(Self::SelfBlockEnd),
            "span-self-block-start" => Some(Self::SpanSelfBlockStart),
            "span-self-block-end" => Some(Self::SpanSelfBlockEnd),
            "self-inline-start" => Some(Self::SelfInlineStart),
            "self-inline-end" => Some(Self::SelfInlineEnd),
            "span-self-inline-start" => Some(Self::SpanSelfInlineStart),
            "span-self-inline-end" => Some(Self::SpanSelfInlineEnd),
            "start" => Some(Self::Start),
            "end" => Some(Self::End),
            "span-start" => Some(Self::SpanStart),
            "span-end" => Some(Self::SpanEnd),
            "self-start" => Some(Self::SelfStart),
            "self-end" => Some(Self::SelfEnd),
            "span-self-start" => Some(Self::SpanSelfStart),
            "span-self-end" => Some(Self::SpanSelfEnd),
            "center" => Some(Self::Center),
            "span-all" => Some(Self::SpanAll),
            _ => None,
        }
    }

    /// Returns the canonical keyword spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::SpanLeft => "span-left",
            Self::SpanRight => "span-right",
            Self::XStart => "x-start",
            Self::XEnd => "x-end",
            Self::SpanXStart => "span-x-start",
            Self::SpanXEnd => "span-x-end",
            Self::SelfXStart => "self-x-start",
            Self::SelfXEnd => "self-x-end",
            Self::SpanSelfXStart => "span-self-x-start",
            Self::SpanSelfXEnd => "span-self-x-end",
            Self::Top => "top",
            Self::Bottom => "bottom",
            Self::SpanTop => "span-top",
            Self::SpanBottom => "span-bottom",
            Self::YStart => "y-start",
            Self::YEnd => "y-end",
            Self::SpanYStart => "span-y-start",
            Self::SpanYEnd => "span-y-end",
            Self::SelfYStart => "self-y-start",
            Self::SelfYEnd => "self-y-end",
            Self::SpanSelfYStart => "span-self-y-start",
            Self::SpanSelfYEnd => "span-self-y-end",
            Self::BlockStart => "block-start",
            Self::BlockEnd => "block-end",
            Self::SpanBlockStart => "span-block-start",
            Self::SpanBlockEnd => "span-block-end",
            Self::InlineStart => "inline-start",
            Self::InlineEnd => "inline-end",
            Self::SpanInlineStart => "span-inline-start",
            Self::SpanInlineEnd => "span-inline-end",
            Self::SelfBlockStart => "self-block-start",
            Self::SelfBlockEnd => "self-block-end",
            Self::SpanSelfBlockStart => "span-self-block-start",
            Self::SpanSelfBlockEnd => "span-self-block-end",
            Self::SelfInlineStart => "self-inline-start",
            Self::SelfInlineEnd => "self-inline-end",
            Self::SpanSelfInlineStart => "span-self-inline-start",
            Self::SpanSelfInlineEnd => "span-self-inline-end",
            Self::Start => "start",
            Self::End => "end",
            Self::SpanStart => "span-start",
            Self::SpanEnd => "span-end",
            Self::SelfStart => "self-start",
            Self::SelfEnd => "self-end",
            Self::SpanSelfStart => "span-self-start",
            Self::SpanSelfEnd => "span-self-end",
            Self::Center => "center",
            Self::SpanAll => "span-all",
        }
    }

    const fn category(self) -> KeywordCategory {
        match self {
            Self::Center | Self::SpanAll => KeywordCategory::General,
            Self::Left
            | Self::Right
            | Self::SpanLeft
            | Self::SpanRight
            | Self::XStart
            | Self::XEnd
            | Self::SpanXStart
            | Self::SpanXEnd
            | Self::SelfXStart
            | Self::SelfXEnd
            | Self::SpanSelfXStart
            | Self::SpanSelfXEnd => KeywordCategory::Horizontal,
            Self::Top
            | Self::Bottom
            | Self::SpanTop
            | Self::SpanBottom
            | Self::YStart
            | Self::YEnd
            | Self::SpanYStart
            | Self::SpanYEnd
            | Self::SelfYStart
            | Self::SelfYEnd
            | Self::SpanSelfYStart
            | Self::SpanSelfYEnd => KeywordCategory::Vertical,
            Self::BlockStart | Self::BlockEnd | Self::SpanBlockStart | Self::SpanBlockEnd => {
                KeywordCategory::Block
            }
            Self::InlineStart | Self::InlineEnd | Self::SpanInlineStart | Self::SpanInlineEnd => {
                KeywordCategory::Inline
            }
            Self::SelfBlockStart
            | Self::SelfBlockEnd
            | Self::SpanSelfBlockStart
            | Self::SpanSelfBlockEnd => KeywordCategory::SelfBlock,
            Self::SelfInlineStart
            | Self::SelfInlineEnd
            | Self::SpanSelfInlineStart
            | Self::SpanSelfInlineEnd => KeywordCategory::SelfInline,
            Self::Start | Self::End | Self::SpanStart | Self::SpanEnd => KeywordCategory::StartEnd,
            Self::SelfStart | Self::SelfEnd | Self::SpanSelfStart | Self::SpanSelfEnd => {
                KeywordCategory::SelfStartEnd
            }
        }
    }

    /// Returns the axis this keyword addresses, or `None` when the axis is implied by the other
    /// keyword in the pair (`center`, `span-all`, and the short `start`/`end` forms).
    #[must_use]
    pub const fn axis(self) -> Option<PositionAreaAxis> {
        match self {
            Self::Left
            | Self::Right
            | Self::SpanLeft
            | Self::SpanRight
            | Self::XStart
            | Self::XEnd
            | Self::SpanXStart
            | Self::SpanXEnd
            | Self::SelfXStart
            | Self::SelfXEnd
            | Self::SpanSelfXStart
            | Self::SpanSelfXEnd => Some(PositionAreaAxis::Horizontal),
            Self::Top
            | Self::Bottom
            | Self::SpanTop
            | Self::SpanBottom
            | Self::YStart
            | Self::YEnd
            | Self::SpanYStart
            | Self::SpanYEnd
            | Self::SelfYStart
            | Self::SelfYEnd
            | Self::SpanSelfYStart
            | Self::SpanSelfYEnd => Some(PositionAreaAxis::Vertical),
            Self::BlockStart | Self::BlockEnd | Self::SpanBlockStart | Self::SpanBlockEnd => {
                Some(PositionAreaAxis::Block)
            }
            Self::InlineStart | Self::InlineEnd | Self::SpanInlineStart | Self::SpanInlineEnd => {
                Some(PositionAreaAxis::Inline)
            }
            Self::SelfBlockStart
            | Self::SelfBlockEnd
            | Self::SpanSelfBlockStart
            | Self::SpanSelfBlockEnd => Some(PositionAreaAxis::Block),
            Self::SelfInlineStart
            | Self::SelfInlineEnd
            | Self::SpanSelfInlineStart
            | Self::SpanSelfInlineEnd => Some(PositionAreaAxis::Inline),
            Self::Center
            | Self::SpanAll
            | Self::Start
            | Self::End
            | Self::SpanStart
            | Self::SpanEnd
            | Self::SelfStart
            | Self::SelfEnd
            | Self::SpanSelfStart
            | Self::SpanSelfEnd => None,
        }
    }

    /// Returns `true` for `span-*` keywords, which select two adjacent tracks.
    #[must_use]
    pub const fn spans(self) -> bool {
        !matches!(
            self,
            Self::Left
                | Self::Right
                | Self::XStart
                | Self::XEnd
                | Self::SelfXStart
                | Self::SelfXEnd
                | Self::Top
                | Self::Bottom
                | Self::YStart
                | Self::YEnd
                | Self::SelfYStart
                | Self::SelfYEnd
                | Self::BlockStart
                | Self::BlockEnd
                | Self::InlineStart
                | Self::InlineEnd
                | Self::SelfBlockStart
                | Self::SelfBlockEnd
                | Self::SelfInlineStart
                | Self::SelfInlineEnd
                | Self::Start
                | Self::End
                | Self::SelfStart
                | Self::SelfEnd
                | Self::Center
        )
    }

    /// Returns `true` for `self-*` keywords, which resolve against the positioned box's own
    /// writing mode instead of its containing block's.
    #[must_use]
    pub const fn self_relative(self) -> bool {
        matches!(
            self,
            Self::SelfXStart
                | Self::SelfXEnd
                | Self::SpanSelfXStart
                | Self::SpanSelfXEnd
                | Self::SelfYStart
                | Self::SelfYEnd
                | Self::SpanSelfYStart
                | Self::SpanSelfYEnd
                | Self::SelfBlockStart
                | Self::SelfBlockEnd
                | Self::SpanSelfBlockStart
                | Self::SpanSelfBlockEnd
                | Self::SelfInlineStart
                | Self::SelfInlineEnd
                | Self::SpanSelfInlineStart
                | Self::SpanSelfInlineEnd
                | Self::SelfStart
                | Self::SelfEnd
                | Self::SpanSelfStart
                | Self::SpanSelfEnd
        )
    }

    /// Returns `true` if a lone instance of this keyword covers both axes, so it is never
    /// collapsed into a single-keyword value when paired with `span-all`.
    ///
    /// Spec: W3C CSS Anchor Positioning Module Level 1 §3.1.2.
    const fn repeats_axis(self) -> bool {
        matches!(
            self,
            Self::SpanAll
                | Self::Center
                | Self::Start
                | Self::End
                | Self::SpanStart
                | Self::SpanEnd
                | Self::SelfStart
                | Self::SelfEnd
                | Self::SpanSelfStart
                | Self::SpanSelfEnd
        )
    }
}

impl fmt::Display for PositionAreaKeyword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The parsed value of the `position-area` property.
///
/// Two-keyword values are stored in grammar order: the horizontal (or block) keyword first and
/// the vertical (or inline) keyword second. Redundant `span-all` partners are dropped and
/// identical pairs collapse to the single-keyword form, mirroring how engines store the value.
/// Long logical spellings (`block-start`) are kept as written so the addressed axis stays
/// recoverable; §3.1.3 treats them as equivalent to the short forms, and [`Self::resolved_pair`]
/// applies the §3.1.2 defaulting rules.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §3.1.2 and §3.1.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PositionArea {
    /// `none`.
    None,
    /// A single keyword, equivalent to repeating it or pairing it with `span-all`.
    Single(PositionAreaKeyword),
    /// Two keywords in grammar order.
    Pair {
        /// Horizontal (physical) or block (logical) keyword.
        first: PositionAreaKeyword,
        /// Vertical (physical) or inline (logical) keyword.
        second: PositionAreaKeyword,
    },
}

impl PositionArea {
    /// Resolves a single keyword to the two-keyword used value.
    ///
    /// A keyword that names an axis takes `span-all` for the other axis; an axis-ambiguous
    /// keyword (`center`, `span-all`, `start`, ...) is repeated.
    ///
    /// Spec: W3C CSS Anchor Positioning Module Level 1 §3.1.2.
    #[must_use]
    pub fn resolved_pair(self) -> Option<(PositionAreaKeyword, PositionAreaKeyword)> {
        match self {
            Self::None => None,
            Self::Single(keyword) => {
                if keyword.axis().is_some() {
                    Some((keyword, PositionAreaKeyword::SpanAll))
                } else {
                    Some((keyword, keyword))
                }
            }
            Self::Pair { first, second } => Some((first, second)),
        }
    }
}

impl fmt::Display for PositionArea {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("none"),
            Self::Single(keyword) => write!(f, "{keyword}"),
            Self::Pair { first, second } => write!(f, "{first} {second}"),
        }
    }
}

/// A `<try-tactic>` entry of `position-try-fallbacks`.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §6.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TryTactic {
    /// `flip-block`.
    FlipBlock,
    /// `flip-inline`.
    FlipInline,
    /// `flip-start`.
    FlipStart,
    /// `flip-x`.
    FlipX,
    /// `flip-y`.
    FlipY,
}

impl TryTactic {
    /// Parses a `<try-tactic>` keyword (ASCII case-insensitive).
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "flip-block" => Some(Self::FlipBlock),
            "flip-inline" => Some(Self::FlipInline),
            "flip-start" => Some(Self::FlipStart),
            "flip-x" => Some(Self::FlipX),
            "flip-y" => Some(Self::FlipY),
            _ => None,
        }
    }

    /// Returns the canonical keyword spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FlipBlock => "flip-block",
            Self::FlipInline => "flip-inline",
            Self::FlipStart => "flip-start",
            Self::FlipX => "flip-x",
            Self::FlipY => "flip-y",
        }
    }
}

impl fmt::Display for TryTactic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One comma-separated entry of `position-try-fallbacks`.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §6.1.
#[derive(Debug, Clone, PartialEq)]
pub enum PositionTryFallback {
    /// A `@position-try` name, optionally transformed by a `<try-tactic>`.
    Name {
        /// The `@position-try` rule name.
        name: AnchorName,
        /// An optional `<try-tactic>` applied on top of the named position option.
        tactic: Option<TryTactic>,
    },
    /// A bare `<try-tactic>` applied to the box's fallback base styles.
    Tactic(TryTactic),
    /// A `<position-area>` used as a position option that overrides only `position-area`.
    Area(PositionArea),
}

impl fmt::Display for PositionTryFallback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name { name, tactic } => match tactic {
                Some(tactic) => write!(f, "{name} {tactic}"),
                None => write!(f, "{name}"),
            },
            Self::Tactic(tactic) => write!(f, "{tactic}"),
            Self::Area(area) => write!(f, "{area}"),
        }
    }
}

/// The parsed value of the `position-try-fallbacks` property.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §6.1.
#[derive(Debug, Clone, PartialEq)]
pub enum PositionTryFallbacks {
    /// `none`.
    None,
    /// A non-empty comma-separated fallback list.
    Fallbacks(Vec<PositionTryFallback>),
}

impl PositionTryFallbacks {
    /// Returns the declared fallbacks, or an empty slice for `none`.
    #[must_use]
    pub fn fallbacks(&self) -> &[PositionTryFallback] {
        match self {
            Self::None => &[],
            Self::Fallbacks(fallbacks) => fallbacks,
        }
    }
}

impl fmt::Display for PositionTryFallbacks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("none"),
            Self::Fallbacks(fallbacks) => {
                for (index, fallback) in fallbacks.iter().enumerate() {
                    if index > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{fallback}")?;
                }
                Ok(())
            }
        }
    }
}

/// The parsed value of the `position-try-order` property.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §6.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PositionTryOrder {
    /// `normal`: keep the declared fallback order.
    Normal,
    /// `most-width`.
    MostWidth,
    /// `most-height`.
    MostHeight,
    /// `most-block-size`.
    MostBlockSize,
    /// `most-inline-size`.
    MostInlineSize,
}

impl PositionTryOrder {
    /// Parses a `<try-size>` keyword or `normal` (ASCII case-insensitive).
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "normal" => Some(Self::Normal),
            "most-width" => Some(Self::MostWidth),
            "most-height" => Some(Self::MostHeight),
            "most-block-size" => Some(Self::MostBlockSize),
            "most-inline-size" => Some(Self::MostInlineSize),
            _ => None,
        }
    }

    /// Returns the canonical keyword spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::MostWidth => "most-width",
            Self::MostHeight => "most-height",
            Self::MostBlockSize => "most-block-size",
            Self::MostInlineSize => "most-inline-size",
        }
    }
}

impl fmt::Display for PositionTryOrder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The parsed value of the `position-try` shorthand.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §6.3.
#[derive(Debug, Clone, PartialEq)]
pub struct PositionTry {
    /// The `position-try-order` longhand value (`normal` when omitted).
    pub order: PositionTryOrder,
    /// The `position-try-fallbacks` longhand value.
    pub fallbacks: PositionTryFallbacks,
}

impl fmt::Display for PositionTry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.order == PositionTryOrder::Normal {
            write!(f, "{}", self.fallbacks)
        } else {
            write!(f, "{} {}", self.order, self.fallbacks)
        }
    }
}

/// A parsed anchor-positioning declaration value, dispatched by property name.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §2–§6.
#[derive(Debug, Clone, PartialEq)]
pub enum PropertyValue {
    /// `anchor-name`.
    AnchorName(AnchorNameValue),
    /// `position-anchor`.
    PositionAnchor(PositionAnchor),
    /// `position-area`.
    PositionArea(PositionArea),
    /// `position-try-fallbacks`.
    PositionTryFallbacks(PositionTryFallbacks),
    /// `position-try-order`.
    PositionTryOrder(PositionTryOrder),
    /// `position-try`.
    PositionTry(PositionTry),
    /// An `anchor()` function in an inset property.
    Anchor(AnchorFunction),
    /// An `anchor-size()` function in a sizing, margin, or inset property.
    AnchorSize(AnchorSizeFunction),
}

/// Properties that accept an `<anchor()>` value in their insets.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §3.2 and CSS Logical Properties Level 1 §2.
const ANCHOR_INSET_PROPERTIES: [&str; 11] = [
    "top",
    "right",
    "bottom",
    "left",
    "inset",
    "inset-block",
    "inset-block-start",
    "inset-block-end",
    "inset-inline",
    "inset-inline-start",
    "inset-inline-end",
];

/// Sizing properties that accept an `<anchor-size()>` value.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §5.1.
const ANCHOR_SIZE_SIZING_PROPERTIES: [&str; 12] = [
    "width",
    "height",
    "block-size",
    "inline-size",
    "min-width",
    "min-height",
    "min-block-size",
    "min-inline-size",
    "max-width",
    "max-height",
    "max-block-size",
    "max-inline-size",
];

/// Margin properties that accept an `<anchor-size()>` value.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §5.1 and CSS Logical Properties Level 1 §2.
const ANCHOR_SIZE_MARGIN_PROPERTIES: [&str; 11] = [
    "margin",
    "margin-top",
    "margin-right",
    "margin-bottom",
    "margin-left",
    "margin-block",
    "margin-block-start",
    "margin-block-end",
    "margin-inline",
    "margin-inline-start",
    "margin-inline-end",
];

/// Returns `true` when `property` accepts an `<anchor()>` function value.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §3.2.
#[must_use]
pub fn accepts_anchor_function(property: &str) -> bool {
    let property = property.trim().to_ascii_lowercase();
    ANCHOR_INSET_PROPERTIES.contains(&property.as_str())
}

/// Returns `true` when `property` accepts an `<anchor-size()>` function value.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §5.1.
#[must_use]
pub fn accepts_anchor_size_function(property: &str) -> bool {
    let property = property.trim().to_ascii_lowercase();
    ANCHOR_INSET_PROPERTIES.contains(&property.as_str())
        || ANCHOR_SIZE_SIZING_PROPERTIES.contains(&property.as_str())
        || ANCHOR_SIZE_MARGIN_PROPERTIES.contains(&property.as_str())
}

/// Parses the `anchor-name` property.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §2.1.
///
/// # Errors
/// Returns [`AnchorParseError`] when the value is neither `none` nor a list of `<anchor-name>`s.
pub fn parse_anchor_name_property(
    values: &[ComponentValue],
) -> Result<AnchorNameValue, AnchorParseError> {
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() {
        return Err(AnchorParseError::Empty);
    }
    if single_ident(trimmed).is_some_and(|ident| ident.eq_ignore_ascii_case("none")) {
        return Ok(AnchorNameValue::None);
    }
    let parts = split_top_level_commas(trimmed);
    let mut names = Vec::with_capacity(parts.len());
    for part in parts {
        let ident =
            single_ident(trim_whitespace_slice(part)).ok_or(AnchorParseError::InvalidSyntax)?;
        if ident.eq_ignore_ascii_case("none") {
            return Err(AnchorParseError::InvalidSyntax);
        }
        names.push(AnchorName::from_ident(ident).ok_or(AnchorParseError::InvalidAnchorName)?);
    }
    Ok(AnchorNameValue::Names(names))
}

/// Parses the `position-anchor` property.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §2.4.
///
/// # Errors
/// Returns [`AnchorParseError`] when the value is not a recognized keyword or `<anchor-name>`.
pub fn parse_position_anchor(
    values: &[ComponentValue],
) -> Result<PositionAnchor, AnchorParseError> {
    let ident =
        single_ident(trim_whitespace_slice(values)).ok_or(AnchorParseError::InvalidSyntax)?;
    match ident.to_ascii_lowercase().as_str() {
        "normal" => Ok(PositionAnchor::Normal),
        "none" => Ok(PositionAnchor::None),
        "auto" => Ok(PositionAnchor::Auto),
        "match-parent" => Ok(PositionAnchor::MatchParent),
        _ => AnchorName::from_ident(ident)
            .map(PositionAnchor::Name)
            .ok_or(AnchorParseError::InvalidAnchorName),
    }
}

/// Parses an `anchor()` function value.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §3.2.
///
/// # Errors
/// Returns [`AnchorParseError`] when the value is not a well-formed `anchor()` function.
pub fn parse_anchor_function(
    values: &[ComponentValue],
) -> Result<AnchorFunction, AnchorParseError> {
    let args = expect_function(values, "anchor")?;
    AnchorFunction::parse_args(args)
}

/// Parses an `anchor-size()` function value.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §5.1.
///
/// # Errors
/// Returns [`AnchorParseError`] when the value is not a well-formed `anchor-size()` function.
pub fn parse_anchor_size_function(
    values: &[ComponentValue],
) -> Result<AnchorSizeFunction, AnchorParseError> {
    let args = expect_function(values, "anchor-size")?;
    AnchorSizeFunction::parse_args(args)
}

/// Parses the `position-area` property.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §3.1.2.
///
/// # Errors
/// Returns [`AnchorParseError`] when the value is not `none` or a valid `<position-area>` pair.
pub fn parse_position_area(values: &[ComponentValue]) -> Result<PositionArea, AnchorParseError> {
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() {
        return Err(AnchorParseError::Empty);
    }
    if single_ident(trimmed).is_some_and(|ident| ident.eq_ignore_ascii_case("none")) {
        return Ok(PositionArea::None);
    }
    let mut keywords: [Option<PositionAreaKeyword>; 2] = [None, None];
    let mut count = 0_usize;
    for value in trimmed {
        match value {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::Ident(ident)) => {
                let keyword = PositionAreaKeyword::from_ident(ident)
                    .ok_or(AnchorParseError::InvalidPositionArea)?;
                if count == keywords.len() {
                    return Err(AnchorParseError::InvalidPositionArea);
                }
                keywords[count] = Some(keyword);
                count += 1;
            }
            _ => return Err(AnchorParseError::InvalidPositionArea),
        }
    }
    match (keywords[0], keywords[1]) {
        (Some(first), None) => Ok(PositionArea::Single(first)),
        (Some(first), Some(second)) => canonical_pair(first, second),
        _ => Err(AnchorParseError::Empty),
    }
}

/// Validates a two-keyword `<position-area>` value and puts it into grammar order.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §3.1.2.
fn canonical_pair(
    first: PositionAreaKeyword,
    second: PositionAreaKeyword,
) -> Result<PositionArea, AnchorParseError> {
    let (first, second) = if matches!(
        second.category(),
        KeywordCategory::Horizontal | KeywordCategory::Block | KeywordCategory::SelfBlock
    ) || matches!(
        first.category(),
        KeywordCategory::Vertical | KeywordCategory::Inline | KeywordCategory::SelfInline
    ) {
        (second, first)
    } else {
        (first, second)
    };
    let compatible = matches!(
        (first.category(), second.category()),
        (KeywordCategory::General, _)
            | (_, KeywordCategory::General)
            | (KeywordCategory::Horizontal, KeywordCategory::Vertical)
            | (KeywordCategory::Block, KeywordCategory::Inline)
            | (KeywordCategory::SelfBlock, KeywordCategory::SelfInline)
            | (KeywordCategory::StartEnd, KeywordCategory::StartEnd)
            | (KeywordCategory::SelfStartEnd, KeywordCategory::SelfStartEnd)
    );
    if !compatible {
        return Err(AnchorParseError::InvalidPositionArea);
    }
    if first == second {
        return Ok(PositionArea::Single(first));
    }
    if first == PositionAreaKeyword::SpanAll && !second.repeats_axis() {
        return Ok(PositionArea::Single(second));
    }
    if second == PositionAreaKeyword::SpanAll && !first.repeats_axis() {
        return Ok(PositionArea::Single(first));
    }
    Ok(PositionArea::Pair { first, second })
}

/// Parses the `position-try-fallbacks` property.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §6.1.
///
/// # Errors
/// Returns [`AnchorParseError`] when an entry is not a `<dashed-ident>`, `<try-tactic>`, or
/// `<position-area>`.
pub fn parse_position_try_fallbacks(
    values: &[ComponentValue],
) -> Result<PositionTryFallbacks, AnchorParseError> {
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() {
        return Err(AnchorParseError::Empty);
    }
    if single_ident(trimmed).is_some_and(|ident| ident.eq_ignore_ascii_case("none")) {
        return Ok(PositionTryFallbacks::None);
    }
    let mut fallbacks = Vec::new();
    for group in split_top_level_commas(trimmed) {
        fallbacks.push(parse_position_try_fallback(group)?);
    }
    Ok(PositionTryFallbacks::Fallbacks(fallbacks))
}

/// Parses one comma-separated `position-try-fallbacks` entry.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §6.1.
fn parse_position_try_fallback(
    group: &[ComponentValue],
) -> Result<PositionTryFallback, AnchorParseError> {
    let trimmed = trim_whitespace_slice(group);
    let mut name = None;
    let mut tactic = None;
    let mut has_area_keyword = false;
    let mut keywords = 0_usize;
    for value in trimmed {
        match value {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::Ident(ident)) => {
                if let Some(anchor) = AnchorName::from_ident(ident) {
                    if name.replace(anchor).is_some() {
                        return Err(AnchorParseError::InvalidSyntax);
                    }
                } else if let Some(parsed) = TryTactic::from_ident(ident) {
                    if tactic.replace(parsed).is_some() {
                        return Err(AnchorParseError::InvalidSyntax);
                    }
                } else if PositionAreaKeyword::from_ident(ident).is_some() {
                    has_area_keyword = true;
                    keywords += 1;
                } else {
                    return Err(AnchorParseError::InvalidSyntax);
                }
            }
            _ => return Err(AnchorParseError::InvalidSyntax),
        }
    }
    if has_area_keyword {
        if name.is_some() || tactic.is_some() || keywords > 2 {
            return Err(AnchorParseError::InvalidSyntax);
        }
        return parse_position_area(trimmed).map(PositionTryFallback::Area);
    }
    match (name, tactic) {
        (Some(name), tactic) => Ok(PositionTryFallback::Name { name, tactic }),
        (None, Some(tactic)) => Ok(PositionTryFallback::Tactic(tactic)),
        (None, None) => Err(AnchorParseError::Empty),
    }
}

/// Parses the `position-try-order` property.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §6.2.
///
/// # Errors
/// Returns [`AnchorParseError`] when the value is not `normal` or a `<try-size>` keyword.
pub fn parse_position_try_order(
    values: &[ComponentValue],
) -> Result<PositionTryOrder, AnchorParseError> {
    let ident =
        single_ident(trim_whitespace_slice(values)).ok_or(AnchorParseError::InvalidSyntax)?;
    PositionTryOrder::from_ident(ident).ok_or(AnchorParseError::InvalidSyntax)
}

/// Parses the `position-try` shorthand.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §6.3.
///
/// # Errors
/// Returns [`AnchorParseError`] when the order or fallback list is invalid, or when the
/// fallback list is omitted.
pub fn parse_position_try(values: &[ComponentValue]) -> Result<PositionTry, AnchorParseError> {
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() {
        return Err(AnchorParseError::Empty);
    }
    let mut order = PositionTryOrder::Normal;
    let mut rest = trimmed;
    if let Some(ComponentValue::PreservedToken(Token::Ident(ident))) = trimmed.first()
        && let Some(candidate) = PositionTryOrder::from_ident(ident)
    {
        let remainder = trim_whitespace_slice(trimmed.get(1..).unwrap_or_default());
        // `<position-try-order>` is optional, but the fallback list is not.
        if !remainder.is_empty() {
            order = candidate;
            rest = remainder;
        }
    }
    let fallbacks = parse_position_try_fallbacks(rest)?;
    Ok(PositionTry { order, fallbacks })
}

/// Parses an anchor-positioning declaration value for `property`.
///
/// Returns [`AnchorParseError::NotAnchorValue`] when the property accepts anchor functions but
/// the value is not one, so callers can fall back to their generic value parser.
///
/// Spec: W3C CSS Anchor Positioning Module Level 1 §2–§6.
///
/// # Errors
/// Returns [`AnchorParseError`] when the value is invalid, the function is not allowed in the
/// property, or the property does not accept anchor-positioning values at all.
pub fn parse_anchor_property(
    property: &str,
    values: &[ComponentValue],
) -> Result<PropertyValue, AnchorParseError> {
    let property = property.trim().to_ascii_lowercase();
    match property.as_str() {
        "anchor-name" => parse_anchor_name_property(values).map(PropertyValue::AnchorName),
        "position-anchor" => parse_position_anchor(values).map(PropertyValue::PositionAnchor),
        "position-area" => parse_position_area(values).map(PropertyValue::PositionArea),
        "position-try-fallbacks" => {
            parse_position_try_fallbacks(values).map(PropertyValue::PositionTryFallbacks)
        }
        "position-try-order" => {
            parse_position_try_order(values).map(PropertyValue::PositionTryOrder)
        }
        "position-try" => parse_position_try(values).map(PropertyValue::PositionTry),
        _ => {
            let function_name = single_function(values).map(|(name, _)| name.to_ascii_lowercase());
            match function_name.as_deref() {
                Some("anchor") if accepts_anchor_function(&property) => {
                    parse_anchor_function(values).map(PropertyValue::Anchor)
                }
                Some("anchor-size") if accepts_anchor_size_function(&property) => {
                    parse_anchor_size_function(values).map(PropertyValue::AnchorSize)
                }
                Some("anchor" | "anchor-size") => Err(AnchorParseError::FunctionNotAllowed),
                _ if accepts_anchor_function(&property)
                    || accepts_anchor_size_function(&property) =>
                {
                    Err(AnchorParseError::NotAnchorValue)
                }
                _ => Err(AnchorParseError::UnsupportedProperty),
            }
        }
    }
}

/// Splits anchor function arguments into the anchor-name/side head and the optional fallback.
///
/// The head keeps the raw component values so each caller can apply its own keyword grammar.
fn split_function_args(
    args: &[ComponentValue],
) -> Result<(&[ComponentValue], Option<LengthPercentage>), AnchorParseError> {
    let mut groups = split_top_level_commas(args).into_iter();
    let head = trim_whitespace_slice(groups.next().unwrap_or_default());
    let fallback_group = groups.next();
    if groups.next().is_some() {
        return Err(AnchorParseError::InvalidSyntax);
    }
    let fallback = match fallback_group {
        Some(group) => {
            let trimmed = trim_whitespace_slice(group);
            if trimmed.is_empty() {
                None
            } else {
                Some(
                    LengthPercentage::parse(trimmed)
                        .map_err(|_| AnchorParseError::InvalidFallback)?,
                )
            }
        }
        None => None,
    };
    Ok((head, fallback))
}

/// Returns the identifier when the slice is exactly one identifier token.
fn single_ident(values: &[ComponentValue]) -> Option<&str> {
    match values {
        [ComponentValue::PreservedToken(Token::Ident(ident))] => Some(ident),
        _ => None,
    }
}

/// Returns the name and arguments when the slice is exactly one function token.
fn single_function(values: &[ComponentValue]) -> Option<(&str, &[ComponentValue])> {
    match trim_whitespace_slice(values) {
        [ComponentValue::Function { name, value }] => Some((name.as_str(), value)),
        _ => None,
    }
}

/// Returns the arguments of the single function in `values` when it is named `expected`.
fn expect_function<'a>(
    values: &'a [ComponentValue],
    expected: &str,
) -> Result<&'a [ComponentValue], AnchorParseError> {
    match single_function(values) {
        Some((name, args)) if name.eq_ignore_ascii_case(expected) => Ok(args),
        _ => Err(AnchorParseError::InvalidSyntax),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values_str;

    fn values(input: &str) -> Vec<ComponentValue> {
        parse_component_values_str(input)
    }

    fn area(input: &str) -> Option<PositionArea> {
        parse_position_area(&values(input)).ok()
    }

    fn area_string(input: &str) -> Option<String> {
        area(input).map(|value| value.to_string())
    }

    fn fallbacks_string(input: &str) -> Option<String> {
        parse_position_try_fallbacks(&values(input))
            .ok()
            .map(|value| value.to_string())
    }

    #[test]
    fn enforces_dashed_ident_anchor_names() {
        assert!(AnchorName::new("--tooltip").is_ok());
        assert!(AnchorName::new("--_x-1").is_ok());
        assert!(AnchorName::new("--日本語").is_ok());
        assert!(AnchorName::new("--").is_err());
        assert!(AnchorName::new("-foo").is_err());
        assert!(AnchorName::new("foo").is_err());
        assert!(AnchorName::new("--a b").is_err());
        assert!(AnchorName::new("--a.b").is_err());
        assert_eq!(
            AnchorName::from_ident("--foo").map(|name| name.to_string()),
            Some("--foo".to_owned())
        );
        // Anchor names are case-sensitive.
        assert_ne!(AnchorName::new("--Foo").ok(), AnchorName::new("--foo").ok());
    }

    #[test]
    fn parses_anchor_name_lists() {
        assert_eq!(
            parse_anchor_name_property(&values("none")).ok(),
            Some(AnchorNameValue::None)
        );
        assert!(matches!(
            parse_anchor_name_property(&values("--foo")).ok(),
            Some(AnchorNameValue::Names(names)) if names.len() == 1
        ));
        assert_eq!(
            parse_anchor_name_property(&values("--foo, --bar"))
                .ok()
                .map(|value| value.to_string()),
            Some("--foo, --bar".to_owned())
        );
        assert!(parse_anchor_name_property(&values("")).is_err());
        assert!(parse_anchor_name_property(&values("foo")).is_err());
        assert!(parse_anchor_name_property(&values("--foo, none")).is_err());
        assert!(parse_anchor_name_property(&values("--foo --bar")).is_err());
        assert!(parse_anchor_name_property(&values("--foo,")).is_err());
    }

    #[test]
    fn parses_position_anchor_values() {
        assert_eq!(
            parse_position_anchor(&values("normal")).ok(),
            Some(PositionAnchor::Normal)
        );
        assert_eq!(
            parse_position_anchor(&values("NONE")).ok(),
            Some(PositionAnchor::None)
        );
        assert_eq!(
            parse_position_anchor(&values("auto")).ok(),
            Some(PositionAnchor::Auto)
        );
        assert_eq!(
            parse_position_anchor(&values("match-parent")).ok(),
            Some(PositionAnchor::MatchParent)
        );
        assert_eq!(
            parse_position_anchor(&values("--tooltip"))
                .ok()
                .and_then(|value| value.anchor_name().map(ToString::to_string)),
            Some("--tooltip".to_owned())
        );
        assert!(parse_position_anchor(&values("foo")).is_err());
        assert!(parse_position_anchor(&values("--a --b")).is_err());
        assert!(parse_position_anchor(&values("")).is_err());
    }

    #[test]
    fn parses_anchor_functions() {
        assert!(matches!(
            parse_anchor_function(&values("anchor(--foo top)")).ok(),
            Some(AnchorFunction {
                side: AnchorSide::Top,
                anchor_name: Some(_),
                fallback: None,
            })
        ));
        assert!(matches!(
            parse_anchor_function(&values("anchor( bottom --bar )")).ok(),
            Some(AnchorFunction {
                side: AnchorSide::Bottom,
                anchor_name: Some(_),
                fallback: None,
            })
        ));
        assert!(matches!(
            parse_anchor_function(&values("anchor(center)")).ok(),
            Some(AnchorFunction {
                side: AnchorSide::Center,
                anchor_name: None,
                fallback: None,
            })
        ));
        assert!(matches!(
            parse_anchor_function(&values("anchor(50%)")).ok(),
            Some(AnchorFunction {
                side: AnchorSide::Percentage(_),
                anchor_name: None,
                fallback: None,
            })
        ));
        assert!(matches!(
            parse_anchor_function(&values("anchor(self-end, 25%)")).ok(),
            Some(AnchorFunction {
                fallback: Some(LengthPercentage::Percentage(_)),
                ..
            })
        ));
        assert!(matches!(
            parse_anchor_function(&values("anchor(--foo outside, 10px)")).ok(),
            Some(AnchorFunction {
                side: AnchorSide::Outside,
                fallback: Some(LengthPercentage::Length(..)),
                ..
            })
        ));
        // A trailing comma with the fallback omitted is allowed by the argument grammar.
        assert!(matches!(
            parse_anchor_function(&values("anchor(top,)")).ok(),
            Some(AnchorFunction {
                side: AnchorSide::Top,
                fallback: None,
                ..
            })
        ));
    }

    #[test]
    fn rejects_invalid_anchor_functions() {
        for input in [
            "anchor()",
            "anchor(--foo)",
            "anchor(--a --b top)",
            "anchor(top bottom)",
            "anchor(top 10px)",
            "anchor(nonsense)",
            "anchor(top, 10px, 20px)",
        ] {
            assert!(
                parse_anchor_function(&values(input)).is_err(),
                "expected `{input}` to be rejected"
            );
        }
        assert!(parse_anchor_size_function(&values("anchor(top)")).is_err());
        assert!(parse_anchor_function(&values("anchor(top) center")).is_err());
    }

    #[test]
    fn parses_anchor_size_functions() {
        assert_eq!(
            parse_anchor_size_function(&values("anchor-size()")).ok(),
            Some(AnchorSizeFunction {
                anchor_name: None,
                size: None,
                fallback: None,
            })
        );
        assert!(matches!(
            parse_anchor_size_function(&values("anchor-size(width)")).ok(),
            Some(AnchorSizeFunction {
                size: Some(AnchorSize::Width),
                ..
            })
        ));
        // Physical keywords are not restricted to the matching axis.
        assert!(matches!(
            parse_anchor_size_function(&values("anchor-size(--foo height, 10%)")).ok(),
            Some(AnchorSizeFunction {
                anchor_name: Some(_),
                size: Some(AnchorSize::Height),
                fallback: Some(LengthPercentage::Percentage(_)),
            })
        ));
        // A fallback-only form defaults the size keyword to the property's axis.
        assert!(matches!(
            parse_anchor_size_function(&values("anchor-size(, 10%)")).ok(),
            Some(AnchorSizeFunction {
                anchor_name: None,
                size: None,
                fallback: Some(LengthPercentage::Percentage(_)),
            })
        ));
        assert!(matches!(
            parse_anchor_size_function(&values("anchor-size(self-inline, 2px)")).ok(),
            Some(AnchorSizeFunction {
                size: Some(AnchorSize::SelfInline),
                fallback: Some(LengthPercentage::Length(..)),
                ..
            })
        ));
        for input in [
            "anchor-size(10px)",
            "anchor-size(--a --b)",
            "anchor-size(width width)",
            "anchor-size(inline, 1px, 2px)",
        ] {
            assert!(
                parse_anchor_size_function(&values(input)).is_err(),
                "expected `{input}` to be rejected"
            );
        }
    }

    #[test]
    fn parses_position_area_keywords_and_pairs() {
        use PositionAreaKeyword as Keyword;
        assert_eq!(area("none"), Some(PositionArea::None));
        assert_eq!(area("top"), Some(PositionArea::Single(Keyword::Top)));
        assert_eq!(
            area("left top"),
            Some(PositionArea::Pair {
                first: Keyword::Left,
                second: Keyword::Top,
            })
        );
        // Grammar order is restored when the axes are written in the other order.
        assert_eq!(area("top left"), area("left top"));
        assert_eq!(
            area("inline-end block-start"),
            Some(PositionArea::Pair {
                first: Keyword::BlockStart,
                second: Keyword::InlineEnd,
            })
        );
        // `span-all` partners are dropped, as in the computed value.
        assert_eq!(
            area("top span-all"),
            Some(PositionArea::Single(Keyword::Top))
        );
        assert_eq!(
            area("span-all top"),
            Some(PositionArea::Single(Keyword::Top))
        );
        assert_eq!(
            area("center center"),
            Some(PositionArea::Single(Keyword::Center))
        );
        // An axis-ambiguous keyword takes the remaining axis.
        assert_eq!(
            area("center block-start"),
            Some(PositionArea::Pair {
                first: Keyword::BlockStart,
                second: Keyword::Center,
            })
        );
        assert_eq!(
            area("span-all start"),
            Some(PositionArea::Pair {
                first: Keyword::SpanAll,
                second: Keyword::Start,
            })
        );
        assert_eq!(
            area("self-start self-end"),
            Some(PositionArea::Pair {
                first: Keyword::SelfStart,
                second: Keyword::SelfEnd,
            })
        );
        assert_eq!(area("x-start y-end"), area("y-end x-start"));
        assert_eq!(area_string("top left").as_deref(), Some("left top"));
        assert_eq!(area_string("span-all top").as_deref(), Some("top"));
    }

    #[test]
    fn rejects_incompatible_position_area_keywords() {
        for input in [
            "",
            "top bottom",
            "top top",
            "left right",
            "block-start block-end",
            "inline-start inline-end",
            "top start",
            "left block-start",
            "top inline-start",
            "left self-block-start",
            "self-start end",
            "top left right",
            "left top center",
            "none top",
            "middle",
        ] {
            assert!(
                parse_position_area(&values(input)).is_err(),
                "expected `{input}` to be rejected"
            );
        }
    }

    #[test]
    fn resolves_single_position_area_keywords() {
        use PositionAreaKeyword as Keyword;
        assert_eq!(PositionArea::None.resolved_pair(), None);
        assert_eq!(
            PositionArea::Single(Keyword::Top).resolved_pair(),
            Some((Keyword::Top, Keyword::SpanAll))
        );
        assert_eq!(
            PositionArea::Single(Keyword::Center).resolved_pair(),
            Some((Keyword::Center, Keyword::Center))
        );
        assert_eq!(
            PositionArea::Single(Keyword::SpanAll).resolved_pair(),
            Some((Keyword::SpanAll, Keyword::SpanAll))
        );
        assert_eq!(
            PositionArea::Pair {
                first: Keyword::Left,
                second: Keyword::Top,
            }
            .resolved_pair(),
            Some((Keyword::Left, Keyword::Top))
        );
        assert_eq!(
            Keyword::SelfBlockStart.axis(),
            Some(PositionAreaAxis::Block)
        );
        assert!(Keyword::SelfBlockStart.self_relative());
        assert!(Keyword::SpanLeft.spans());
        assert!(!Keyword::Left.spans());
        assert_eq!(Keyword::Start.axis(), None);
    }

    #[test]
    fn parses_position_try_fallback_lists() {
        use PositionTryFallback as Fallback;
        assert_eq!(
            parse_position_try_fallbacks(&values("none")).ok(),
            Some(PositionTryFallbacks::None)
        );
        assert_eq!(
            parse_position_try_fallbacks(&values("flip-block")).ok(),
            Some(PositionTryFallbacks::Fallbacks(vec![Fallback::Tactic(
                TryTactic::FlipBlock
            )]))
        );
        assert!(matches!(
            parse_position_try_fallbacks(&values("--fallback")).ok(),
            Some(PositionTryFallbacks::Fallbacks(list))
                if matches!(list.as_slice(), [Fallback::Name { tactic: None, .. }])
        ));
        // `<dashed-ident> || <try-tactic>` accepts either order.
        for input in ["--fallback flip-inline", "flip-inline --fallback"] {
            assert!(
                matches!(
                    parse_position_try_fallbacks(&values(input)).ok(),
                    Some(PositionTryFallbacks::Fallbacks(list))
                        if matches!(
                            list.as_slice(),
                            [Fallback::Name {
                                tactic: Some(TryTactic::FlipInline),
                                ..
                            }]
                        )
                ),
                "expected `{input}` to parse as a named tactic fallback"
            );
        }
        assert_eq!(fallbacks_string("top left").as_deref(), Some("left top"));
        assert_eq!(
            fallbacks_string("--a, flip-block, inline-start center").as_deref(),
            Some("--a, flip-block, center inline-start")
        );
    }

    #[test]
    fn rejects_invalid_position_try_fallbacks() {
        for input in [
            "",
            "--foo top",
            "flip-block top",
            "none, top",
            "--a --b",
            "top left top",
            "flip-block,",
            "nonsense",
        ] {
            assert!(
                parse_position_try_fallbacks(&values(input)).is_err(),
                "expected `{input}` to be rejected"
            );
        }
    }

    #[test]
    fn parses_position_try_order_and_shorthand() {
        use PositionTryOrder as Order;
        assert_eq!(
            parse_position_try_order(&values("normal")).ok(),
            Some(Order::Normal)
        );
        assert_eq!(
            parse_position_try_order(&values("MOST-WIDTH")).ok(),
            Some(Order::MostWidth)
        );
        assert_eq!(
            parse_position_try_order(&values("most-height")).ok(),
            Some(Order::MostHeight)
        );
        assert_eq!(
            parse_position_try_order(&values("most-block-size")).ok(),
            Some(Order::MostBlockSize)
        );
        assert_eq!(
            parse_position_try_order(&values("most-inline-size")).ok(),
            Some(Order::MostInlineSize)
        );
        assert!(parse_position_try_order(&values("most-space")).is_err());
        assert!(parse_position_try_order(&values("normal none")).is_err());

        let shorthand = parse_position_try(&values("most-width flip-block"));
        assert!(matches!(
            shorthand.ok(),
            Some(PositionTry {
                order: Order::MostWidth,
                fallbacks: PositionTryFallbacks::Fallbacks(_),
            })
        ));
        let default_order = parse_position_try(&values("flip-block"));
        assert!(matches!(
            default_order.ok(),
            Some(PositionTry {
                order: Order::Normal,
                ..
            })
        ));
        let explicit_normal = parse_position_try(&values("normal --fallback"));
        assert!(matches!(
            explicit_normal.ok(),
            Some(PositionTry {
                order: Order::Normal,
                ..
            })
        ));
        assert_eq!(
            parse_position_try(&values("none"))
                .ok()
                .map(|value| value.to_string()),
            Some("none".to_owned())
        );
        assert_eq!(
            parse_position_try(&values("most-height none"))
                .ok()
                .map(|value| value.to_string()),
            Some("most-height none".to_owned())
        );
        // The fallback list is not optional in the shorthand.
        assert!(parse_position_try(&values("most-width")).is_err());
        assert!(parse_position_try(&values("most-width most-width")).is_err());
    }

    #[test]
    fn restricts_anchor_functions_to_inset_properties() {
        for property in [
            "top",
            "left",
            "inset",
            "inset-block-start",
            "inset-inline-end",
            "INSET-BLOCK",
        ] {
            assert!(
                accepts_anchor_function(property),
                "`{property}` should accept anchor()"
            );
            assert!(matches!(
                parse_anchor_property(property, &values("anchor(--foo inside)")).ok(),
                Some(PropertyValue::Anchor(_))
            ));
        }
        assert_eq!(
            parse_anchor_property("width", &values("anchor(--foo right)")).err(),
            Some(AnchorParseError::FunctionNotAllowed)
        );
        assert_eq!(
            parse_anchor_property("color", &values("anchor(top)")).err(),
            Some(AnchorParseError::FunctionNotAllowed)
        );
        assert_eq!(
            parse_anchor_property("color", &values("red")).err(),
            Some(AnchorParseError::UnsupportedProperty)
        );
        assert_eq!(
            parse_anchor_property("top", &values("10px")).err(),
            Some(AnchorParseError::NotAnchorValue)
        );
        assert_eq!(
            parse_anchor_property("padding-inline-start", &values("anchor(top)")).err(),
            Some(AnchorParseError::FunctionNotAllowed)
        );
    }

    #[test]
    fn restricts_anchor_size_functions_to_sizing_and_inset_properties() {
        for property in [
            "width",
            "height",
            "block-size",
            "inline-size",
            "min-inline-size",
            "max-height",
            "margin-left",
            "margin-block-start",
            "inset-block-end",
        ] {
            assert!(
                accepts_anchor_size_function(property),
                "`{property}` should accept anchor-size()"
            );
            assert!(matches!(
                parse_anchor_property(property, &values("anchor-size(--foo inline, 4px)")).ok(),
                Some(PropertyValue::AnchorSize(_))
            ));
        }
        assert_eq!(
            parse_anchor_property("anchor-name", &values("anchor-size(width)")).err(),
            Some(AnchorParseError::InvalidSyntax)
        );
        assert_eq!(
            parse_anchor_property("padding-left", &values("anchor-size(width)")).err(),
            Some(AnchorParseError::FunctionNotAllowed)
        );
        assert_eq!(
            parse_anchor_property("width", &values("anchor(top)")).err(),
            Some(AnchorParseError::FunctionNotAllowed)
        );
        assert!(!accepts_anchor_size_function("padding-left"));
        assert!(!accepts_anchor_function("width"));
    }

    #[test]
    fn dispatches_anchor_positioning_properties() {
        assert!(matches!(
            parse_anchor_property("anchor-name", &values("--a, --b")).ok(),
            Some(PropertyValue::AnchorName(_))
        ));
        assert!(matches!(
            parse_anchor_property("position-anchor", &values("--a")).ok(),
            Some(PropertyValue::PositionAnchor(_))
        ));
        assert!(matches!(
            parse_anchor_property("position-area", &values("block-start")).ok(),
            Some(PropertyValue::PositionArea(_))
        ));
        assert!(matches!(
            parse_anchor_property("position-try-fallbacks", &values("flip-block, top")).ok(),
            Some(PropertyValue::PositionTryFallbacks(_))
        ));
        assert!(matches!(
            parse_anchor_property("position-try-order", &values("most-inline-size")).ok(),
            Some(PropertyValue::PositionTryOrder(_))
        ));
        assert!(matches!(
            parse_anchor_property("position-try", &values("most-width flip-block")).ok(),
            Some(PropertyValue::PositionTry(_))
        ));
        assert_eq!(
            parse_anchor_property("position-area", &values("top bottom")).err(),
            Some(AnchorParseError::InvalidPositionArea)
        );
    }
}
