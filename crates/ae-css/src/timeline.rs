//! CSS Scroll-driven Animations Level 1 timeline syntax: scroll and view progress
//! timelines, their naming/axis/inset properties, `timeline-scope`, the
//! `animation-timeline` property, and the `animation-range` properties.
//!
//! Spec: W3C Scroll-driven Animations Module Level 1 §2–§3 (scroll and view progress
//! timelines, `scroll()`/`view()` notations, named timelines), Appendix A (timeline
//! ranges and `animation-range`), Appendix B (`timeline-scope`), and W3C CSS Animations
//! Module Level 2 §4.11 (`animation-timeline`).

use std::fmt;

use crate::parser::{
    ComponentValue, parse_component_values_str, split_top_level_commas, trim_whitespace_slice,
};
use crate::tokenizer::Token;
use crate::values::LengthPercentage;

/// Error parsing a scroll-driven animation timeline value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineParseError {
    /// The value is empty.
    Empty,
    /// The component values do not match the grammar being parsed.
    InvalidValue,
}

impl fmt::Display for TimelineParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("empty scroll-driven timeline value"),
            Self::InvalidValue => f.write_str("invalid scroll-driven timeline value"),
        }
    }
}

impl std::error::Error for TimelineParseError {}

/// A CSS `<dashed-ident>`, used for timeline names.
///
/// Timeline names are case-sensitive.
///
/// Spec: W3C CSS Values and Units Module Level 4 §4.3 (`<dashed-ident>`, a
/// `<custom-ident>` beginning with `--`, excluding `--` itself).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DashedIdent(String);

impl DashedIdent {
    /// Validates and wraps an already-tokenized identifier as a `<dashed-ident>`.
    ///
    /// Escapes must already be resolved, as they are for a tokenized `<ident-token>`.
    /// Returns `None` unless the value begins with two dashes, is not exactly `--`, and
    /// the remainder consists only of name code points.
    pub fn new(value: &str) -> Option<Self> {
        let rest = value.strip_prefix("--")?;
        if rest.is_empty() || !rest.chars().all(is_name_code_point) {
            return None;
        }
        Some(Self(value.to_owned()))
    }

    /// Returns the identifier text, including the leading `--`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DashedIdent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A name code point per CSS Syntax Level 3 §4.2 (ident code point), used to validate identifiers.
fn is_name_code_point(c: char) -> bool {
    c == '-'
        || c == '_'
        || c.is_ascii_alphanumeric()
        || crate::tokenizer::is_non_ascii_ident_code_point(c)
}

/// The scroll axis of a scroll progress or view progress timeline (`<axis>`).
///
/// Spec: W3C Scroll-driven Animations Module Level 1 §2.2.1 (`<axis>`) and §3.4.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScrollAxis {
    /// The block axis (`block`, the default).
    #[default]
    Block,
    /// The inline axis (`inline`).
    Inline,
    /// The horizontal physical axis (`x`).
    X,
    /// The vertical physical axis (`y`).
    Y,
}

impl ScrollAxis {
    /// Parses an `<axis>` keyword (ASCII case-insensitive).
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "block" => Some(Self::Block),
            "inline" => Some(Self::Inline),
            "x" => Some(Self::X),
            "y" => Some(Self::Y),
            _ => None,
        }
    }

    /// Returns the canonical CSS keyword for this axis.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Block => "block",
            Self::Inline => "inline",
            Self::X => "x",
            Self::Y => "y",
        }
    }
}

/// The `<scroller>` argument of the `scroll()` notation.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 §2.2.1 (`<scroller>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Scroller {
    /// The document viewport (`root`).
    Root,
    /// The nearest ancestor scroll container (`nearest`, the default).
    #[default]
    Nearest,
    /// The element's own principal box (`self`).
    Element,
}

impl Scroller {
    /// Parses a `<scroller>` keyword (ASCII case-insensitive).
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "root" => Some(Self::Root),
            "nearest" => Some(Self::Nearest),
            "self" => Some(Self::Element),
            _ => None,
        }
    }

    /// Returns the canonical CSS keyword for this scroller.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Nearest => "nearest",
            Self::Element => "self",
        }
    }
}

/// A computed `scroll()` anonymous scroll progress timeline.
///
/// Omitted arguments resolve to their defaults, `nearest` and `block`, so
/// `scroll()`, `scroll(nearest)`, `scroll(block)`, and `scroll(block nearest)` all
/// produce the same value.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 §2.2.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ScrollFunction {
    /// The scroll container to track.
    pub scroller: Scroller,
    /// The scroll axis to track.
    pub axis: ScrollAxis,
}

impl ScrollFunction {
    /// Parses the argument list of a `scroll( ... )` function.
    ///
    /// The grammar is `scroll( [ <scroller> || <axis> ]? )`: both arguments are optional,
    /// order-independent, and may not repeat.
    ///
    /// # Errors
    /// Returns [`TimelineParseError::InvalidValue`] for unknown keywords, repeated
    /// arguments, commas, or any non-identifier component value.
    pub fn parse(args: &[ComponentValue]) -> Result<Self, TimelineParseError> {
        let mut scroller = None;
        let mut axis = None;
        for cv in trim_whitespace_slice(args) {
            if is_whitespace(cv) {
                continue;
            }
            let Some(ident) = keyword(cv) else {
                return Err(TimelineParseError::InvalidValue);
            };
            if let Some(value) = Scroller::from_ident(ident) {
                if scroller.replace(value).is_some() {
                    return Err(TimelineParseError::InvalidValue);
                }
            } else if let Some(value) = ScrollAxis::from_ident(ident) {
                if axis.replace(value).is_some() {
                    return Err(TimelineParseError::InvalidValue);
                }
            } else {
                return Err(TimelineParseError::InvalidValue);
            }
        }
        Ok(Self {
            scroller: scroller.unwrap_or_default(),
            axis: axis.unwrap_or_default(),
        })
    }
}

/// One `<length-percentage>` or the `auto` keyword of a `view-timeline-inset` value.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 §3.4.3.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum ViewTimelineInsetValue {
    /// Use the value of `scroll-padding` (`auto`).
    #[default]
    Auto,
    /// An inward inset (positive) or outward outset (negative) from the scrollport edge.
    LengthPercentage(LengthPercentage),
}

/// A view progress timeline inset pair: the start and end adjustments of the view
/// progress visibility range.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 §3.4.3.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ViewTimelineInset {
    /// The start inset in the relevant axis.
    pub start: ViewTimelineInsetValue,
    /// The end inset in the relevant axis.
    pub end: ViewTimelineInsetValue,
}

impl ViewTimelineInset {
    /// Parses a `<'view-timeline-inset'>` value: one or two `<length-percentage>` or
    /// `auto` values. If the second value is omitted it is set to the first.
    ///
    /// # Errors
    /// Returns [`TimelineParseError::InvalidValue`] when the value is not one or two
    /// valid inset values.
    pub fn parse(values: &[ComponentValue]) -> Result<Self, TimelineParseError> {
        let parts = significant_components(values);
        match parts.as_slice() {
            [one] => {
                let value = parse_inset_value(one)?;
                Ok(Self {
                    start: value.clone(),
                    end: value,
                })
            }
            [start, end] => Ok(Self {
                start: parse_inset_value(start)?,
                end: parse_inset_value(end)?,
            }),
            _ => Err(TimelineParseError::InvalidValue),
        }
    }
}

/// A computed `view()` anonymous view progress timeline.
///
/// Omitted arguments resolve to the defaults, `block` and `auto`.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 §3.3.1.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ViewFunction {
    /// The scroll axis of the nearest ancestor scroll container to track.
    pub axis: ScrollAxis,
    /// The adjustment of the view progress visibility range.
    pub inset: ViewTimelineInset,
}

impl ViewFunction {
    /// Parses the argument list of a `view( ... )` function.
    ///
    /// The grammar is `view( [ <axis> || <'view-timeline-inset'> ]? )`, where the axis
    /// and the one-or-two-value inset may appear in either order.
    ///
    /// # Errors
    /// Returns [`TimelineParseError::InvalidValue`] for unknown keywords, a repeated
    /// axis, commas, or more than two inset values.
    pub fn parse(args: &[ComponentValue]) -> Result<Self, TimelineParseError> {
        let parts = significant_components(args);
        let (axis, inset) = parse_axis_and_inset(&parts)?;
        Ok(Self {
            axis: axis.unwrap_or_default(),
            inset,
        })
    }
}

/// A `<single-animation-timeline>` value for the `animation-timeline` property.
///
/// Spec: W3C CSS Animations Module Level 2 §4.11 and W3C Scroll-driven Animations
/// Module Level 1 §2.2.1/§3.3.1 for the functional notations.
#[derive(Debug, Clone, PartialEq)]
pub enum AnimationTimeline {
    /// The default document timeline (`auto`).
    Auto,
    /// The animation is not associated with a timeline (`none`).
    None,
    /// A named scroll progress or view progress timeline (`<dashed-ident>`).
    Named(DashedIdent),
    /// An anonymous scroll progress timeline (`scroll( ... )`).
    Scroll(ScrollFunction),
    /// An anonymous view progress timeline (`view( ... )`).
    View(ViewFunction),
}

/// An item of a `scroll-timeline-name` or `view-timeline-name` list.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 §2.3.1 and §3.4.1
/// (`[ none | <dashed-ident> ]#`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TimelineName {
    /// No timeline name (`none`).
    None,
    /// A named timeline (`<dashed-ident>`).
    Named(DashedIdent),
}

impl TimelineName {
    fn parse_component(cv: &ComponentValue) -> Result<Self, TimelineParseError> {
        let Some(ident) = keyword(cv) else {
            return Err(TimelineParseError::InvalidValue);
        };
        if ident.eq_ignore_ascii_case("none") {
            return Ok(Self::None);
        }
        match DashedIdent::new(ident) {
            Some(name) => Ok(Self::Named(name)),
            None => Err(TimelineParseError::InvalidValue),
        }
    }
}

/// One item of the `scroll-timeline` shorthand.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 §2.3.3
/// (`[ <'scroll-timeline-name'> <'scroll-timeline-axis'>? ]#`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ScrollTimelineItem {
    /// The timeline name.
    pub name: TimelineName,
    /// The scroll axis; omitted axes resolve to the initial `block`.
    pub axis: ScrollAxis,
}

/// One item of the `view-timeline` shorthand.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 §3.4.4
/// (`[ <'view-timeline-name'> [ <'view-timeline-axis'> || <'view-timeline-inset'> ]? ]#`).
#[derive(Debug, Clone, PartialEq)]
pub struct ViewTimelineItem {
    /// The timeline name.
    pub name: TimelineName,
    /// The view axis; omitted axes resolve to the initial `block`.
    pub axis: ScrollAxis,
    /// The view progress visibility range inset; omitted values resolve to `auto`.
    pub inset: ViewTimelineInset,
}

/// A computed `timeline-scope` value.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 Appendix B
/// (`none | all | <dashed-ident>#`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TimelineScope {
    /// No change in timeline name scope (`none`).
    None,
    /// Scope all timeline names defined in the subtree (`all`).
    All,
    /// Scope exactly the listed timeline names.
    Names(Vec<DashedIdent>),
}

/// A predefined named timeline range (`<timeline-range-name>`).
///
/// Spec: W3C Scroll-driven Animations Module Level 1 §3.1 and Appendix A.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimelineRangeName {
    /// The full range of a view progress timeline (`cover`).
    Cover,
    /// The range during which the subject is fully contained by or covers the range
    /// (`contain`).
    Contain,
    /// The range during which the subject enters the view progress visibility range
    /// (`entry`).
    Entry,
    /// The range during which the subject exits the view progress visibility range
    /// (`exit`).
    Exit,
    /// The range during which the subject crosses the end edge (`entry-crossing`).
    EntryCrossing,
    /// The range during which the subject crosses the start edge (`exit-crossing`).
    ExitCrossing,
    /// The full range of the underlying scroll container (`scroll`).
    Scroll,
}

impl TimelineRangeName {
    /// Parses a `<timeline-range-name>` keyword (ASCII case-insensitive).
    #[must_use]
    pub fn from_ident(ident: &str) -> Option<Self> {
        match ident.to_ascii_lowercase().as_str() {
            "cover" => Some(Self::Cover),
            "contain" => Some(Self::Contain),
            "entry" => Some(Self::Entry),
            "exit" => Some(Self::Exit),
            "entry-crossing" => Some(Self::EntryCrossing),
            "exit-crossing" => Some(Self::ExitCrossing),
            "scroll" => Some(Self::Scroll),
            _ => None,
        }
    }

    /// Returns the canonical CSS keyword for this named range.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cover => "cover",
            Self::Contain => "contain",
            Self::Entry => "entry",
            Self::Exit => "exit",
            Self::EntryCrossing => "entry-crossing",
            Self::ExitCrossing => "exit-crossing",
            Self::Scroll => "scroll",
        }
    }
}

/// One `animation-range-start` or `animation-range-end` list item.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 Appendix A
/// (`normal | <length-percentage> | <timeline-range-name> <length-percentage>?`).
#[derive(Debug, Clone, PartialEq)]
pub enum AnimationRangeValue {
    /// The start or end of the associated timeline (`normal`).
    Normal,
    /// A point on the timeline measuring from its start.
    LengthPercentage(LengthPercentage),
    /// A point measuring from the start of a named timeline range. The offset defaults to
    /// `0%` for start values and `100%` for end values when omitted.
    NamedRange {
        /// The named timeline range the offset is measured from.
        name: TimelineRangeName,
        /// The progress within the named range.
        offset: LengthPercentage,
    },
}

/// One item of the `animation-range` shorthand: a resolved start/end pair.
///
/// The omitted end value is resolved per the shorthand rules: a named start is paired
/// with the same range at `100%`, and any other start is paired with `normal`.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 Appendix A
/// (`[ <'animation-range-start'> <'animation-range-end'>? ]#`).
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationRangePair {
    /// The resolved `animation-range-start` item.
    pub start: AnimationRangeValue,
    /// The resolved `animation-range-end` item.
    pub end: AnimationRangeValue,
}

/// Parses `animation-timeline: <single-animation-timeline>#`.
///
/// Spec: W3C CSS Animations Module Level 2 §4.11.
///
/// # Errors
/// Returns [`TimelineParseError::Empty`] for an empty value and
/// [`TimelineParseError::InvalidValue`] for unknown keywords, unknown functions, empty
/// list items, or an empty/trailing comma.
pub fn parse_animation_timeline(
    values: &[ComponentValue],
) -> Result<Vec<AnimationTimeline>, TimelineParseError> {
    split_list(values)?
        .into_iter()
        .map(parse_single_animation_timeline)
        .collect()
}

/// Parses `animation-timeline` from CSS source text.
///
/// # Errors
/// See [`parse_animation_timeline`].
pub fn parse_animation_timeline_str(
    input: &str,
) -> Result<Vec<AnimationTimeline>, TimelineParseError> {
    parse_animation_timeline(&parse_component_values_str(input))
}

/// Parses `scroll-timeline-name: [ none | <dashed-ident> ]#`.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 §2.3.1.
///
/// # Errors
/// Returns [`TimelineParseError`] for empty, unknown, or missing list items.
pub fn parse_scroll_timeline_name(
    values: &[ComponentValue],
) -> Result<Vec<TimelineName>, TimelineParseError> {
    parse_timeline_name_list(values)
}

/// Parses `scroll-timeline-name` from CSS source text.
///
/// # Errors
/// See [`parse_scroll_timeline_name`].
pub fn parse_scroll_timeline_name_str(
    input: &str,
) -> Result<Vec<TimelineName>, TimelineParseError> {
    parse_scroll_timeline_name(&parse_component_values_str(input))
}

/// Parses `scroll-timeline-axis: [ block | inline | x | y ]#`.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 §2.3.2.
///
/// # Errors
/// Returns [`TimelineParseError`] for empty, unknown, or missing list items.
pub fn parse_scroll_timeline_axis(
    values: &[ComponentValue],
) -> Result<Vec<ScrollAxis>, TimelineParseError> {
    parse_axis_list(values)
}

/// Parses `scroll-timeline-axis` from CSS source text.
///
/// # Errors
/// See [`parse_scroll_timeline_axis`].
pub fn parse_scroll_timeline_axis_str(input: &str) -> Result<Vec<ScrollAxis>, TimelineParseError> {
    parse_scroll_timeline_axis(&parse_component_values_str(input))
}

/// Parses the `scroll-timeline` shorthand:
/// `[ <'scroll-timeline-name'> <'scroll-timeline-axis'>? ]#`.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 §2.3.3.
///
/// # Errors
/// Returns [`TimelineParseError`] for empty, unknown, repeated, or missing list items.
pub fn parse_scroll_timeline(
    values: &[ComponentValue],
) -> Result<Vec<ScrollTimelineItem>, TimelineParseError> {
    split_list(values)?
        .into_iter()
        .map(|item| {
            let parts = significant_components(item);
            let (name, axis) = match parts.as_slice() {
                [name] => (*name, ScrollAxis::default()),
                [name, axis] => (*name, parse_axis_component(axis)?),
                _ => return Err(TimelineParseError::InvalidValue),
            };
            Ok(ScrollTimelineItem {
                name: TimelineName::parse_component(name)?,
                axis,
            })
        })
        .collect()
}

/// Parses the `scroll-timeline` shorthand from CSS source text.
///
/// # Errors
/// See [`parse_scroll_timeline`].
pub fn parse_scroll_timeline_str(
    input: &str,
) -> Result<Vec<ScrollTimelineItem>, TimelineParseError> {
    parse_scroll_timeline(&parse_component_values_str(input))
}

/// Parses `view-timeline-name: [ none | <dashed-ident> ]#`.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 §3.4.1.
///
/// # Errors
/// Returns [`TimelineParseError`] for empty, unknown, or missing list items.
pub fn parse_view_timeline_name(
    values: &[ComponentValue],
) -> Result<Vec<TimelineName>, TimelineParseError> {
    parse_timeline_name_list(values)
}

/// Parses `view-timeline-name` from CSS source text.
///
/// # Errors
/// See [`parse_view_timeline_name`].
pub fn parse_view_timeline_name_str(input: &str) -> Result<Vec<TimelineName>, TimelineParseError> {
    parse_view_timeline_name(&parse_component_values_str(input))
}

/// Parses `view-timeline-axis: [ block | inline | x | y ]#`.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 §3.4.2.
///
/// # Errors
/// Returns [`TimelineParseError`] for empty, unknown, or missing list items.
pub fn parse_view_timeline_axis(
    values: &[ComponentValue],
) -> Result<Vec<ScrollAxis>, TimelineParseError> {
    parse_axis_list(values)
}

/// Parses `view-timeline-axis` from CSS source text.
///
/// # Errors
/// See [`parse_view_timeline_axis`].
pub fn parse_view_timeline_axis_str(input: &str) -> Result<Vec<ScrollAxis>, TimelineParseError> {
    parse_view_timeline_axis(&parse_component_values_str(input))
}

/// Parses `view-timeline-inset: [ [ auto | <length-percentage> ]{1,2} ]#`.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 §3.4.3.
///
/// # Errors
/// Returns [`TimelineParseError`] for empty, unknown, or missing list items, or for
/// items with more than two inset values.
pub fn parse_view_timeline_inset(
    values: &[ComponentValue],
) -> Result<Vec<ViewTimelineInset>, TimelineParseError> {
    split_list(values)?
        .into_iter()
        .map(ViewTimelineInset::parse)
        .collect()
}

/// Parses `view-timeline-inset` from CSS source text.
///
/// # Errors
/// See [`parse_view_timeline_inset`].
pub fn parse_view_timeline_inset_str(
    input: &str,
) -> Result<Vec<ViewTimelineInset>, TimelineParseError> {
    parse_view_timeline_inset(&parse_component_values_str(input))
}

/// Parses the `view-timeline` shorthand:
/// `[ <'view-timeline-name'> [ <'view-timeline-axis'> || <'view-timeline-inset'> ]? ]#`.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 §3.4.4.
///
/// # Errors
/// Returns [`TimelineParseError`] for empty, unknown, repeated, or missing list items.
pub fn parse_view_timeline(
    values: &[ComponentValue],
) -> Result<Vec<ViewTimelineItem>, TimelineParseError> {
    split_list(values)?
        .into_iter()
        .map(|item| {
            let parts = significant_components(item);
            let (name, rest) = parts
                .split_first()
                .ok_or(TimelineParseError::InvalidValue)?;
            let name = TimelineName::parse_component(name)?;
            let (axis, inset) = parse_axis_and_inset(rest)?;
            Ok(ViewTimelineItem {
                name,
                axis: axis.unwrap_or_default(),
                inset,
            })
        })
        .collect()
}

/// Parses the `view-timeline` shorthand from CSS source text.
///
/// # Errors
/// See [`parse_view_timeline`].
pub fn parse_view_timeline_str(input: &str) -> Result<Vec<ViewTimelineItem>, TimelineParseError> {
    parse_view_timeline(&parse_component_values_str(input))
}

/// Parses `timeline-scope: none | all | <dashed-ident>#`.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 Appendix B.
///
/// # Errors
/// Returns [`TimelineParseError`] for an empty value, a `none`/`all` mixed into a list,
/// or any item that is not a `<dashed-ident>`.
pub fn parse_timeline_scope(
    values: &[ComponentValue],
) -> Result<TimelineScope, TimelineParseError> {
    let items = split_list(values)?;
    let single_keyword = match items.as_slice() {
        [item] => keyword(single(item)?),
        _ => None,
    };
    if let Some(ident) = single_keyword {
        if ident.eq_ignore_ascii_case("none") {
            return Ok(TimelineScope::None);
        }
        if ident.eq_ignore_ascii_case("all") {
            return Ok(TimelineScope::All);
        }
    }
    let names = items
        .into_iter()
        .map(|item| match TimelineName::parse_component(single(item)?)? {
            TimelineName::Named(name) => Ok(name),
            TimelineName::None => Err(TimelineParseError::InvalidValue),
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(TimelineScope::Names(names))
}

/// Parses `timeline-scope` from CSS source text.
///
/// # Errors
/// See [`parse_timeline_scope`].
pub fn parse_timeline_scope_str(input: &str) -> Result<TimelineScope, TimelineParseError> {
    parse_timeline_scope(&parse_component_values_str(input))
}

/// Parses the `animation-range` shorthand:
/// `[ <'animation-range-start'> <'animation-range-end'>? ]#`, resolving omitted ends.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 Appendix A.
///
/// # Errors
/// Returns [`TimelineParseError`] for empty values, missing list items, unknown
/// keywords, or items with more than one start and one end position.
pub fn parse_animation_range(
    values: &[ComponentValue],
) -> Result<Vec<AnimationRangePair>, TimelineParseError> {
    split_list(values)?
        .into_iter()
        .map(|item| {
            let parts = significant_components(item);
            let (start, next) = take_range_position(&parts, 0, RangeRole::Start)?;
            let end = if next < parts.len() {
                let (end, after) = take_range_position(&parts, next, RangeRole::End)?;
                if after != parts.len() {
                    return Err(TimelineParseError::InvalidValue);
                }
                end
            } else {
                match &start {
                    AnimationRangeValue::NamedRange { name, .. } => {
                        AnimationRangeValue::NamedRange {
                            name: *name,
                            offset: LengthPercentage::Percentage(100.0),
                        }
                    }
                    _ => AnimationRangeValue::Normal,
                }
            };
            Ok(AnimationRangePair { start, end })
        })
        .collect()
}

/// Parses the `animation-range` shorthand from CSS source text.
///
/// # Errors
/// See [`parse_animation_range`].
pub fn parse_animation_range_str(
    input: &str,
) -> Result<Vec<AnimationRangePair>, TimelineParseError> {
    parse_animation_range(&parse_component_values_str(input))
}

/// Parses `animation-range-start:
/// [ normal | <length-percentage> | <timeline-range-name> <length-percentage>? ]#`,
/// defaulting an omitted named-range offset to `0%`.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 Appendix A.
///
/// # Errors
/// Returns [`TimelineParseError`] for empty values, missing list items, or unknown
/// keywords.
pub fn parse_animation_range_start(
    values: &[ComponentValue],
) -> Result<Vec<AnimationRangeValue>, TimelineParseError> {
    parse_range_list(values, RangeRole::Start)
}

/// Parses `animation-range-start` from CSS source text.
///
/// # Errors
/// See [`parse_animation_range_start`].
pub fn parse_animation_range_start_str(
    input: &str,
) -> Result<Vec<AnimationRangeValue>, TimelineParseError> {
    parse_animation_range_start(&parse_component_values_str(input))
}

/// Parses `animation-range-end:
/// [ normal | <length-percentage> | <timeline-range-name> <length-percentage>? ]#`,
/// defaulting an omitted named-range offset to `100%`.
///
/// Spec: W3C Scroll-driven Animations Module Level 1 Appendix A.
///
/// # Errors
/// Returns [`TimelineParseError`] for empty values, missing list items, or unknown
/// keywords.
pub fn parse_animation_range_end(
    values: &[ComponentValue],
) -> Result<Vec<AnimationRangeValue>, TimelineParseError> {
    parse_range_list(values, RangeRole::End)
}

/// Parses `animation-range-end` from CSS source text.
///
/// # Errors
/// See [`parse_animation_range_end`].
pub fn parse_animation_range_end_str(
    input: &str,
) -> Result<Vec<AnimationRangeValue>, TimelineParseError> {
    parse_animation_range_end(&parse_component_values_str(input))
}

/// Which end of the attachment range a named-range offset defaults to.
#[derive(Clone, Copy)]
enum RangeRole {
    Start,
    End,
}

impl RangeRole {
    const fn default_offset(self) -> LengthPercentage {
        match self {
            Self::Start => LengthPercentage::Percentage(0.0),
            Self::End => LengthPercentage::Percentage(100.0),
        }
    }
}

fn parse_range_list(
    values: &[ComponentValue],
    role: RangeRole,
) -> Result<Vec<AnimationRangeValue>, TimelineParseError> {
    split_list(values)?
        .into_iter()
        .map(|item| {
            let parts = significant_components(item);
            let (value, next) = take_range_position(&parts, 0, role)?;
            if next == parts.len() {
                Ok(value)
            } else {
                Err(TimelineParseError::InvalidValue)
            }
        })
        .collect()
}

/// Consumes one `<timeline-range-name> <length-percentage>?` or `<length-percentage>` or
/// `normal` position starting at `index`, returning it and the next index.
fn take_range_position(
    parts: &[&ComponentValue],
    index: usize,
    role: RangeRole,
) -> Result<(AnimationRangeValue, usize), TimelineParseError> {
    let first = *parts.get(index).ok_or(TimelineParseError::InvalidValue)?;
    if let Some(name) = timeline_range_name_of(first) {
        if let Some(second) = parts.get(index + 1)
            && let Ok(offset) = length_percentage_component(second)
        {
            return Ok((AnimationRangeValue::NamedRange { name, offset }, index + 2));
        }
        return Ok((
            AnimationRangeValue::NamedRange {
                name,
                offset: role.default_offset(),
            },
            index + 1,
        ));
    }
    let value = match keyword(first) {
        Some(ident) if ident.eq_ignore_ascii_case("normal") => AnimationRangeValue::Normal,
        Some(_) => return Err(TimelineParseError::InvalidValue),
        None => AnimationRangeValue::LengthPercentage(length_percentage_component(first)?),
    };
    Ok((value, index + 1))
}

fn parse_single_animation_timeline(
    item: &[ComponentValue],
) -> Result<AnimationTimeline, TimelineParseError> {
    let cv = single(item)?;
    match cv {
        ComponentValue::PreservedToken(Token::Ident(ident)) => {
            if ident.eq_ignore_ascii_case("auto") {
                Ok(AnimationTimeline::Auto)
            } else if ident.eq_ignore_ascii_case("none") {
                Ok(AnimationTimeline::None)
            } else {
                match DashedIdent::new(ident) {
                    Some(name) => Ok(AnimationTimeline::Named(name)),
                    None => Err(TimelineParseError::InvalidValue),
                }
            }
        }
        ComponentValue::Function { name, value } => {
            if name.eq_ignore_ascii_case("scroll") {
                Ok(AnimationTimeline::Scroll(ScrollFunction::parse(value)?))
            } else if name.eq_ignore_ascii_case("view") {
                Ok(AnimationTimeline::View(ViewFunction::parse(value)?))
            } else {
                Err(TimelineParseError::InvalidValue)
            }
        }
        _ => Err(TimelineParseError::InvalidValue),
    }
}

fn parse_timeline_name_list(
    values: &[ComponentValue],
) -> Result<Vec<TimelineName>, TimelineParseError> {
    split_list(values)?
        .into_iter()
        .map(|item| TimelineName::parse_component(single(item)?))
        .collect()
}

fn parse_axis_list(values: &[ComponentValue]) -> Result<Vec<ScrollAxis>, TimelineParseError> {
    split_list(values)?
        .into_iter()
        .map(|item| parse_axis_component(single(item)?))
        .collect()
}

fn parse_axis_component(cv: &ComponentValue) -> Result<ScrollAxis, TimelineParseError> {
    keyword(cv)
        .and_then(ScrollAxis::from_ident)
        .ok_or(TimelineParseError::InvalidValue)
}

/// Splits `[ <axis> || <'view-timeline-inset'> ]?` components into an optional axis and
/// the inset, which defaults to `auto auto` when no inset values are present.
fn parse_axis_and_inset(
    components: &[&ComponentValue],
) -> Result<(Option<ScrollAxis>, ViewTimelineInset), TimelineParseError> {
    let mut axis = None;
    let mut inset_values = Vec::new();
    for cv in components {
        match keyword(cv).and_then(ScrollAxis::from_ident) {
            Some(value) => {
                if axis.replace(value).is_some() {
                    return Err(TimelineParseError::InvalidValue);
                }
            }
            None => inset_values.push((*cv).clone()),
        }
    }
    let inset = if inset_values.is_empty() {
        ViewTimelineInset::default()
    } else {
        ViewTimelineInset::parse(&inset_values)?
    };
    Ok((axis, inset))
}

fn parse_inset_value(cv: &ComponentValue) -> Result<ViewTimelineInsetValue, TimelineParseError> {
    if let Some(ident) = keyword(cv) {
        return if ident.eq_ignore_ascii_case("auto") {
            Ok(ViewTimelineInsetValue::Auto)
        } else {
            Err(TimelineParseError::InvalidValue)
        };
    }
    Ok(ViewTimelineInsetValue::LengthPercentage(
        length_percentage_component(cv)?,
    ))
}

fn length_percentage_component(
    cv: &ComponentValue,
) -> Result<LengthPercentage, TimelineParseError> {
    LengthPercentage::parse(std::slice::from_ref(cv)).map_err(|_| TimelineParseError::InvalidValue)
}

fn keyword(cv: &ComponentValue) -> Option<&str> {
    match cv {
        ComponentValue::PreservedToken(Token::Ident(ident)) => Some(ident),
        _ => None,
    }
}

fn is_whitespace(cv: &ComponentValue) -> bool {
    matches!(cv, ComponentValue::PreservedToken(Token::Whitespace))
}

fn timeline_range_name_of(cv: &ComponentValue) -> Option<TimelineRangeName> {
    keyword(cv).and_then(TimelineRangeName::from_ident)
}

/// Splits a comma-separated list value into its trimmed, non-empty items.
fn split_list(values: &[ComponentValue]) -> Result<Vec<&[ComponentValue]>, TimelineParseError> {
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() {
        return Err(TimelineParseError::Empty);
    }
    split_top_level_commas(trimmed)
        .into_iter()
        .map(|item| {
            let item = trim_whitespace_slice(item);
            if item.is_empty() {
                Err(TimelineParseError::InvalidValue)
            } else {
                Ok(item)
            }
        })
        .collect()
}

/// Returns a single component value or fails when the slice holds zero or several.
fn single(item: &[ComponentValue]) -> Result<&ComponentValue, TimelineParseError> {
    match item {
        [one] => Ok(one),
        _ => Err(TimelineParseError::InvalidValue),
    }
}

/// Returns the non-whitespace component values of a slice.
fn significant_components(values: &[ComponentValue]) -> Vec<&ComponentValue> {
    values
        .iter()
        .filter(|cv| !matches!(cv, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::values::LengthUnit;

    fn pct(value: f64) -> LengthPercentage {
        LengthPercentage::Percentage(value)
    }

    fn px(value: f64) -> LengthPercentage {
        LengthPercentage::Length(value, LengthUnit::Px)
    }

    fn named(name: TimelineRangeName, offset: LengthPercentage) -> AnimationRangeValue {
        AnimationRangeValue::NamedRange { name, offset }
    }

    fn pair(start: AnimationRangeValue, end: AnimationRangeValue) -> AnimationRangePair {
        AnimationRangePair { start, end }
    }

    /// Builds a name without re-validating; `DashedIdent::new` validation has its own test.
    fn ident(name: &str) -> DashedIdent {
        DashedIdent(name.to_owned())
    }

    #[test]
    fn dashed_idents_are_validated_case_sensitively() {
        assert_eq!(DashedIdent::new("--t"), Some(ident("--t")));
        assert_eq!(DashedIdent::new("--T"), Some(ident("--T")));
        assert!(DashedIdent::new("---").is_some());
        assert!(DashedIdent::new("--1").is_some());
        assert!(DashedIdent::new("--").is_none());
        assert!(DashedIdent::new("-t").is_none());
        assert!(DashedIdent::new("t").is_none());
        assert!(DashedIdent::new("--t u").is_none());
        assert!(DashedIdent::new("").is_none());
        assert_ne!(
            DashedIdent::new("--t"),
            DashedIdent::new("--T"),
            "timeline names are case-sensitive"
        );
        assert_eq!(ident("--t").to_string(), "--t");
        assert_eq!(
            DashedIdent::new("--border-width"),
            Some(ident("--border-width"))
        );
    }

    #[test]
    fn scroll_function_resolves_defaults_and_equivalent_forms() {
        let default = ScrollFunction {
            scroller: Scroller::Nearest,
            axis: ScrollAxis::Block,
        };
        for input in [
            "scroll()",
            "scroll(block)",
            "scroll(nearest)",
            "scroll(block nearest)",
            "scroll(nearest block)",
            "scroll( block nearest )",
        ] {
            assert_eq!(
                parse_animation_timeline_str(input),
                Ok(vec![AnimationTimeline::Scroll(default)]),
                "{input} should resolve to the default scroll timeline"
            );
        }
        assert_eq!(
            parse_animation_timeline_str("scroll(root)"),
            Ok(vec![AnimationTimeline::Scroll(ScrollFunction {
                scroller: Scroller::Root,
                axis: ScrollAxis::Block,
            })])
        );
        assert_eq!(
            parse_animation_timeline_str("scroll(self inline)"),
            Ok(vec![AnimationTimeline::Scroll(ScrollFunction {
                scroller: Scroller::Element,
                axis: ScrollAxis::Inline,
            })])
        );
    }

    #[test]
    fn scroll_function_rejects_invalid_arguments() {
        for input in [
            "scroll(foo)",
            "scroll(root root)",
            "scroll(block inline)",
            "scroll(root, nearest)",
            "scroll(10%)",
            "scroll(block 10%)",
            "scroll(root nearest self)",
        ] {
            assert_eq!(
                parse_animation_timeline_str(input),
                Err(TimelineParseError::InvalidValue),
                "{input} should be invalid"
            );
        }
    }

    #[test]
    fn view_function_parses_axis_and_inset_in_either_order() {
        let default = ViewFunction::default();
        for input in ["view()", "view(block)"] {
            assert_eq!(
                parse_animation_timeline_str(input),
                Ok(vec![AnimationTimeline::View(default.clone())]),
                "{input} should resolve to the default view timeline"
            );
        }
        assert_eq!(
            parse_animation_timeline_str("view(inline)"),
            Ok(vec![AnimationTimeline::View(ViewFunction {
                axis: ScrollAxis::Inline,
                inset: ViewTimelineInset::default(),
            })])
        );
        assert_eq!(
            parse_animation_timeline_str("view(10%)"),
            Ok(vec![AnimationTimeline::View(ViewFunction {
                axis: ScrollAxis::Block,
                inset: ViewTimelineInset {
                    start: ViewTimelineInsetValue::LengthPercentage(pct(10.0)),
                    end: ViewTimelineInsetValue::LengthPercentage(pct(10.0)),
                },
            })])
        );
        let mixed = ViewFunction {
            axis: ScrollAxis::Inline,
            inset: ViewTimelineInset {
                start: ViewTimelineInsetValue::LengthPercentage(pct(10.0)),
                end: ViewTimelineInsetValue::LengthPercentage(px(20.0)),
            },
        };
        assert_eq!(
            parse_animation_timeline_str("view(inline 10% 20px)"),
            Ok(vec![AnimationTimeline::View(mixed.clone())])
        );
        assert_eq!(
            parse_animation_timeline_str("view(10% inline 20px)"),
            Ok(vec![AnimationTimeline::View(mixed)])
        );
        assert_eq!(
            parse_animation_timeline_str("view(auto)"),
            Ok(vec![AnimationTimeline::View(ViewFunction::default())])
        );
    }

    #[test]
    fn view_function_rejects_invalid_arguments() {
        for input in [
            "view(foo)",
            "view(10% 20% 30%)",
            "view(block inline)",
            "view(nearest)",
            "view(inline, block)",
        ] {
            assert_eq!(
                parse_animation_timeline_str(input),
                Err(TimelineParseError::InvalidValue),
                "{input} should be invalid"
            );
        }
    }

    #[test]
    fn animation_timeline_parses_all_single_forms() {
        assert_eq!(
            parse_animation_timeline_str("auto"),
            Ok(vec![AnimationTimeline::Auto])
        );
        assert_eq!(
            parse_animation_timeline_str("none"),
            Ok(vec![AnimationTimeline::None])
        );
        assert_eq!(
            parse_animation_timeline_str("--my-timeline"),
            Ok(vec![AnimationTimeline::Named(ident("--my-timeline"))])
        );
        assert_eq!(
            parse_animation_timeline_str("--a, scroll(root), view(inline)"),
            Ok(vec![
                AnimationTimeline::Named(ident("--a")),
                AnimationTimeline::Scroll(ScrollFunction {
                    scroller: Scroller::Root,
                    axis: ScrollAxis::Block,
                }),
                AnimationTimeline::View(ViewFunction {
                    axis: ScrollAxis::Inline,
                    inset: ViewTimelineInset::default(),
                }),
            ])
        );
    }

    #[test]
    fn animation_timeline_rejects_invalid_values() {
        assert_eq!(
            parse_animation_timeline_str(""),
            Err(TimelineParseError::Empty)
        );
        assert_eq!(
            parse_animation_timeline_str("   "),
            Err(TimelineParseError::Empty)
        );
        for input in [
            "timeline",  // not a dashed-ident
            "--",        // invalid dashed-ident
            "scroll",    // function notation required
            "foo()",     // unknown function
            "auto, ",    // trailing comma
            ", auto",    // leading comma
            "auto auto", // two values in one list item
        ] {
            assert_eq!(
                parse_animation_timeline_str(input),
                Err(TimelineParseError::InvalidValue),
                "{input} should be invalid"
            );
        }
    }

    #[test]
    fn scroll_timeline_name_and_axis_lists() {
        assert_eq!(
            parse_scroll_timeline_name_str("none"),
            Ok(vec![TimelineName::None])
        );
        assert_eq!(
            parse_scroll_timeline_name_str("--a, --b"),
            Ok(vec![
                TimelineName::Named(ident("--a")),
                TimelineName::Named(ident("--b")),
            ])
        );
        assert_eq!(
            parse_scroll_timeline_name_str("none, --a"),
            Ok(vec![TimelineName::None, TimelineName::Named(ident("--a"))])
        );
        for input in ["foo", "--a,", ""] {
            assert!(
                parse_scroll_timeline_name_str(input).is_err(),
                "{input} should be invalid"
            );
        }

        assert_eq!(
            parse_scroll_timeline_axis_str("inline, y"),
            Ok(vec![ScrollAxis::Inline, ScrollAxis::Y])
        );
        assert_eq!(
            parse_scroll_timeline_axis_str("BLOCK"),
            Ok(vec![ScrollAxis::Block])
        );
        for input in ["inline x", ""] {
            assert!(
                parse_scroll_timeline_axis_str(input).is_err(),
                "{input} should be invalid"
            );
        }
    }

    #[test]
    fn scroll_timeline_shorthand_pairs_name_and_axis() {
        assert_eq!(
            parse_scroll_timeline_str("--t inline"),
            Ok(vec![ScrollTimelineItem {
                name: TimelineName::Named(ident("--t")),
                axis: ScrollAxis::Inline,
            }])
        );
        assert_eq!(
            parse_scroll_timeline_str("--t"),
            Ok(vec![ScrollTimelineItem {
                name: TimelineName::Named(ident("--t")),
                axis: ScrollAxis::Block,
            }])
        );
        assert_eq!(
            parse_scroll_timeline_str("none block, --b y"),
            Ok(vec![
                ScrollTimelineItem {
                    name: TimelineName::None,
                    axis: ScrollAxis::Block,
                },
                ScrollTimelineItem {
                    name: TimelineName::Named(ident("--b")),
                    axis: ScrollAxis::Y,
                },
            ])
        );
        assert_eq!(
            parse_scroll_timeline_str("  --t  inline  "),
            Ok(vec![ScrollTimelineItem {
                name: TimelineName::Named(ident("--t")),
                axis: ScrollAxis::Inline,
            }])
        );
        for input in ["inline --t", "--t inline block", "--t, "] {
            assert_eq!(
                parse_scroll_timeline_str(input),
                Err(TimelineParseError::InvalidValue),
                "{input} should be invalid"
            );
        }
    }

    #[test]
    fn view_timeline_name_axis_and_inset_lists() {
        assert_eq!(
            parse_view_timeline_name_str("--v, none"),
            Ok(vec![TimelineName::Named(ident("--v")), TimelineName::None])
        );
        assert_eq!(parse_view_timeline_axis_str("x"), Ok(vec![ScrollAxis::X]));
        assert_eq!(
            parse_view_timeline_inset_str("auto"),
            Ok(vec![ViewTimelineInset::default()])
        );
        assert_eq!(
            parse_view_timeline_inset_str("10%"),
            Ok(vec![ViewTimelineInset {
                start: ViewTimelineInsetValue::LengthPercentage(pct(10.0)),
                end: ViewTimelineInsetValue::LengthPercentage(pct(10.0)),
            }])
        );
        assert_eq!(
            parse_view_timeline_inset_str("auto 5px, 10%"),
            Ok(vec![
                ViewTimelineInset {
                    start: ViewTimelineInsetValue::Auto,
                    end: ViewTimelineInsetValue::LengthPercentage(px(5.0)),
                },
                ViewTimelineInset {
                    start: ViewTimelineInsetValue::LengthPercentage(pct(10.0)),
                    end: ViewTimelineInsetValue::LengthPercentage(pct(10.0)),
                },
            ])
        );
        for input in ["10% 20% 30%", "foo", ""] {
            assert!(
                parse_view_timeline_inset_str(input).is_err(),
                "{input} should be invalid"
            );
        }
    }

    #[test]
    fn view_timeline_shorthand_accepts_axis_and_inset_any_order() {
        let with_inset = ViewTimelineItem {
            name: TimelineName::Named(ident("--v")),
            axis: ScrollAxis::Block,
            inset: ViewTimelineInset {
                start: ViewTimelineInsetValue::LengthPercentage(pct(10.0)),
                end: ViewTimelineInsetValue::LengthPercentage(pct(10.0)),
            },
        };
        assert_eq!(parse_view_timeline_str("--v 10%"), Ok(vec![with_inset]));

        let with_axis = ViewTimelineItem {
            name: TimelineName::Named(ident("--v")),
            axis: ScrollAxis::Inline,
            inset: ViewTimelineInset {
                start: ViewTimelineInsetValue::LengthPercentage(pct(10.0)),
                end: ViewTimelineInsetValue::LengthPercentage(pct(10.0)),
            },
        };
        assert_eq!(
            parse_view_timeline_str("--v inline 10%"),
            Ok(vec![with_axis.clone()])
        );
        assert_eq!(
            parse_view_timeline_str("--v 10% inline"),
            Ok(vec![with_axis])
        );

        assert_eq!(
            parse_view_timeline_str("--v"),
            Ok(vec![ViewTimelineItem {
                name: TimelineName::Named(ident("--v")),
                axis: ScrollAxis::Block,
                inset: ViewTimelineInset::default(),
            }])
        );
        assert_eq!(
            parse_view_timeline_str("--a, --b 5px 10%"),
            Ok(vec![
                ViewTimelineItem {
                    name: TimelineName::Named(ident("--a")),
                    axis: ScrollAxis::Block,
                    inset: ViewTimelineInset::default(),
                },
                ViewTimelineItem {
                    name: TimelineName::Named(ident("--b")),
                    axis: ScrollAxis::Block,
                    inset: ViewTimelineInset {
                        start: ViewTimelineInsetValue::LengthPercentage(px(5.0)),
                        end: ViewTimelineInsetValue::LengthPercentage(pct(10.0)),
                    },
                },
            ])
        );
        for input in ["--v inline inline", "--v 10% 20% 30%", "inline --v", "--v,"] {
            assert_eq!(
                parse_view_timeline_str(input),
                Err(TimelineParseError::InvalidValue),
                "{input} should be invalid"
            );
        }
    }

    #[test]
    fn timeline_scope_parses_keywords_and_name_lists() {
        assert_eq!(parse_timeline_scope_str("none"), Ok(TimelineScope::None));
        assert_eq!(parse_timeline_scope_str("all"), Ok(TimelineScope::All));
        assert_eq!(
            parse_timeline_scope_str("--scroller, --other"),
            Ok(TimelineScope::Names(vec![
                ident("--scroller"),
                ident("--other"),
            ]))
        );
        for input in ["none, --a", "all, --a", "--a, none", "foo", "--a,", ""] {
            assert!(
                parse_timeline_scope_str(input).is_err(),
                "{input} should be invalid"
            );
        }
    }

    #[test]
    fn animation_range_resolves_omitted_end_per_spec_table() {
        assert_eq!(
            parse_animation_range_str("entry 10% exit 90%"),
            Ok(vec![pair(
                named(TimelineRangeName::Entry, pct(10.0)),
                named(TimelineRangeName::Exit, pct(90.0)),
            )])
        );
        assert_eq!(
            parse_animation_range_str("entry"),
            Ok(vec![pair(
                named(TimelineRangeName::Entry, pct(0.0)),
                named(TimelineRangeName::Entry, pct(100.0)),
            )])
        );
        assert_eq!(
            parse_animation_range_str("entry exit"),
            Ok(vec![pair(
                named(TimelineRangeName::Entry, pct(0.0)),
                named(TimelineRangeName::Exit, pct(100.0)),
            )])
        );
        assert_eq!(
            parse_animation_range_str("10%"),
            Ok(vec![pair(
                AnimationRangeValue::LengthPercentage(pct(10.0)),
                AnimationRangeValue::Normal,
            )])
        );
        assert_eq!(
            parse_animation_range_str("10% 90%"),
            Ok(vec![pair(
                AnimationRangeValue::LengthPercentage(pct(10.0)),
                AnimationRangeValue::LengthPercentage(pct(90.0)),
            )])
        );
        assert_eq!(
            parse_animation_range_str("entry 10% exit"),
            Ok(vec![pair(
                named(TimelineRangeName::Entry, pct(10.0)),
                named(TimelineRangeName::Exit, pct(100.0)),
            )])
        );
        assert_eq!(
            parse_animation_range_str("10% exit 90%"),
            Ok(vec![pair(
                AnimationRangeValue::LengthPercentage(pct(10.0)),
                named(TimelineRangeName::Exit, pct(90.0)),
            )])
        );
        assert_eq!(
            parse_animation_range_str("entry 10% 90%"),
            Ok(vec![pair(
                named(TimelineRangeName::Entry, pct(10.0)),
                AnimationRangeValue::LengthPercentage(pct(90.0)),
            )])
        );
    }

    #[test]
    fn animation_range_parses_multiple_items_and_normal() {
        assert_eq!(
            parse_animation_range_str("entry, exit"),
            Ok(vec![
                pair(
                    named(TimelineRangeName::Entry, pct(0.0)),
                    named(TimelineRangeName::Entry, pct(100.0)),
                ),
                pair(
                    named(TimelineRangeName::Exit, pct(0.0)),
                    named(TimelineRangeName::Exit, pct(100.0)),
                ),
            ])
        );
        assert_eq!(
            parse_animation_range_str("normal normal"),
            Ok(vec![pair(
                AnimationRangeValue::Normal,
                AnimationRangeValue::Normal,
            )])
        );
        assert_eq!(
            parse_animation_range_str("normal entry"),
            Ok(vec![pair(
                AnimationRangeValue::Normal,
                named(TimelineRangeName::Entry, pct(100.0)),
            )])
        );
        assert_eq!(
            parse_animation_range_str("ENTRY 10%"),
            Ok(vec![pair(
                named(TimelineRangeName::Entry, pct(10.0)),
                named(TimelineRangeName::Entry, pct(100.0)),
            )])
        );
    }

    #[test]
    fn animation_range_longhands_default_named_offsets() {
        assert_eq!(
            parse_animation_range_start_str("entry"),
            Ok(vec![named(TimelineRangeName::Entry, pct(0.0))])
        );
        assert_eq!(
            parse_animation_range_end_str("entry"),
            Ok(vec![named(TimelineRangeName::Entry, pct(100.0))])
        );
        assert_eq!(
            parse_animation_range_start_str("normal, 50%"),
            Ok(vec![
                AnimationRangeValue::Normal,
                AnimationRangeValue::LengthPercentage(pct(50.0)),
            ])
        );
        assert!(matches!(
            parse_animation_range_start_str("entry calc(10% + 5px)")
                .ok()
                .as_deref(),
            Some([AnimationRangeValue::NamedRange {
                name: TimelineRangeName::Entry,
                offset: LengthPercentage::Calc(_),
            }])
        ));
        for input in ["entry 10% 20%", "foo"] {
            assert!(
                parse_animation_range_start_str(input).is_err(),
                "{input} should be invalid"
            );
        }
        assert_eq!(
            parse_animation_range_start_str(""),
            Err(TimelineParseError::Empty)
        );
    }

    #[test]
    fn animation_range_rejects_malformed_values() {
        for input in [
            "foo",
            "entry 10% 20% 30%",
            "10% 20% 30%",
            "entry 10%, ",
            "normal normal normal",
            "10% foo",
            ",",
        ] {
            assert_eq!(
                parse_animation_range_str(input),
                Err(TimelineParseError::InvalidValue),
                "{input} should be invalid"
            );
        }
        assert_eq!(
            parse_animation_range_str(""),
            Err(TimelineParseError::Empty)
        );
    }

    #[test]
    fn timeline_range_names_round_trip() {
        for name in [
            TimelineRangeName::Cover,
            TimelineRangeName::Contain,
            TimelineRangeName::Entry,
            TimelineRangeName::Exit,
            TimelineRangeName::EntryCrossing,
            TimelineRangeName::ExitCrossing,
            TimelineRangeName::Scroll,
        ] {
            assert_eq!(TimelineRangeName::from_ident(name.as_str()), Some(name));
        }
        assert_eq!(
            TimelineRangeName::from_ident("ENTRY-CROSSING"),
            Some(TimelineRangeName::EntryCrossing)
        );
        assert_eq!(TimelineRangeName::from_ident("middle"), None);
    }

    #[test]
    fn axis_and_scroller_keywords_round_trip() {
        for axis in [
            ScrollAxis::Block,
            ScrollAxis::Inline,
            ScrollAxis::X,
            ScrollAxis::Y,
        ] {
            assert_eq!(ScrollAxis::from_ident(axis.as_str()), Some(axis));
        }
        assert_eq!(ScrollAxis::from_ident("BLOCK"), Some(ScrollAxis::Block));
        assert_eq!(ScrollAxis::from_ident("horizontal"), None);

        for scroller in [Scroller::Root, Scroller::Nearest, Scroller::Element] {
            assert_eq!(Scroller::from_ident(scroller.as_str()), Some(scroller));
        }
        assert_eq!(Scroller::from_ident("SELF"), Some(Scroller::Element));
        assert_eq!(Scroller::from_ident("document"), None);
    }
}
