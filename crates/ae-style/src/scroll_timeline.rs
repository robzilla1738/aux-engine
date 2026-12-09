//! Computed style values for scroll-driven animation timelines.
//!
//! Spec: CSS Scroll-driven Animations Level 1 §2.2 (`scroll()` notation), §2.3
//! (`scroll-timeline-*`), §3.1 (named view timeline ranges), §3.3 (`view()` notation),
//! §3.4 (`view-timeline-*`), Appendix A (`<timeline-range-name>` and `animation-range`),
//! and Appendix B (`timeline-scope`). Coordinated list expansion follows CSS Values and
//! Units Level 4 §A.
//!
//! These are *computed-value* structures: cascade-wide keywords have already been
//! resolved, lengths and percentages stay symbolic, and percentages become physical
//! distances only when [`ViewTimelineInset::resolve`] or [`AnimationRange::resolve`] is
//! given the scrollport geometry. Layout owns that geometry; this module only models it.

use std::fmt;

use ae_css::parser::{ComponentValue, split_top_level_commas, trim_whitespace_slice};
use ae_css::tokenizer::Token;
use ae_css::values::{LengthPercentage, ValueContext};

/// Parse failure for a scroll-driven timeline value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineParseError {
    /// The value was empty where at least one component was required.
    Empty,
    /// The value contained a token outside the property's grammar.
    InvalidSyntax,
}

impl fmt::Display for TimelineParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => formatter.write_str("empty scroll-driven timeline value"),
            Self::InvalidSyntax => formatter.write_str("invalid scroll-driven timeline value"),
        }
    }
}

impl std::error::Error for TimelineParseError {}

/// Scroll axis of a scroll progress or view progress timeline.
///
/// Spec: CSS Scroll-driven Animations Level 1 §2.2.1 (`<axis>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScrollAxis {
    /// Logical block axis of the scroll container.
    #[default]
    Block,
    /// Logical inline axis of the scroll container.
    Inline,
    /// Physical horizontal axis.
    X,
    /// Physical vertical axis.
    Y,
}

impl ScrollAxis {
    /// Parses a single `<axis>` keyword.
    ///
    /// # Errors
    /// Returns [`TimelineParseError::InvalidSyntax`] when `values` is not exactly one of
    /// `block`, `inline`, `x`, or `y`.
    pub fn parse(values: &[ComponentValue]) -> Result<Self, TimelineParseError> {
        let ident = only_ident(values).ok_or(TimelineParseError::InvalidSyntax)?;
        axis_from_ident(ident).ok_or(TimelineParseError::InvalidSyntax)
    }

    /// Canonical keyword for this axis.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Block => "block",
            Self::Inline => "inline",
            Self::X => "x",
            Self::Y => "y",
        }
    }
}

/// Scroll container selected by the `scroll()` notation.
///
/// Spec: CSS Scroll-driven Animations Level 1 §2.2.1 (`<scroller>`). The keyword is
/// spelled `self`; [`Scroller::SelfElement`] keeps the Rust name distinct from `Self`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Scroller {
    /// The nearest ancestor scroll container scrollable in the requested axis.
    #[default]
    Nearest,
    /// The document viewport.
    Root,
    /// The element's own principal box.
    SelfElement,
}

impl Scroller {
    /// Parses a single `<scroller>` keyword.
    ///
    /// # Errors
    /// Returns [`TimelineParseError::InvalidSyntax`] unless `values` is exactly one of
    /// `nearest`, `root`, or `self`.
    pub fn parse(values: &[ComponentValue]) -> Result<Self, TimelineParseError> {
        let ident = only_ident(values).ok_or(TimelineParseError::InvalidSyntax)?;
        scroller_from_ident(ident).ok_or(TimelineParseError::InvalidSyntax)
    }

    /// Canonical keyword for this scroller.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nearest => "nearest",
            Self::Root => "root",
            Self::SelfElement => "self",
        }
    }
}

/// Anonymous scroll progress timeline created by `scroll()`.
///
/// Spec: CSS Scroll-driven Animations Level 1 §2.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollFunction {
    /// Scroll container the timeline observes.
    pub scroller: Scroller,
    /// Axis of the observed scroll position.
    pub axis: ScrollAxis,
}

impl Default for ScrollFunction {
    fn default() -> Self {
        Self {
            scroller: Scroller::Nearest,
            axis: ScrollAxis::Block,
        }
    }
}

impl ScrollFunction {
    /// Parses the argument list of `scroll()`.
    ///
    /// `[ <scroller> || <axis> ]?` accepts the two keywords in either order, each at most
    /// once. Returns `None` for any other token stream.
    #[must_use]
    pub fn parse(args: &[ComponentValue]) -> Option<Self> {
        let mut function = Self::default();
        let mut scroller_seen = false;
        let mut axis_seen = false;
        for value in args {
            if matches!(value, ComponentValue::PreservedToken(Token::Whitespace)) {
                continue;
            }
            let ident = ident_of(value)?;
            if let Some(axis) = axis_from_ident(ident) {
                if axis_seen {
                    return None;
                }
                function.axis = axis;
                axis_seen = true;
            } else {
                let scroller = scroller_from_ident(ident)?;
                if scroller_seen {
                    return None;
                }
                function.scroller = scroller;
                scroller_seen = true;
            }
        }
        Some(function)
    }
}

/// One component of a `view-timeline-inset` pair.
///
/// Spec: CSS Scroll-driven Animations Level 1 §3.4.3.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum InsetValue {
    /// Use `scroll-padding` for the corresponding edge.
    #[default]
    Auto,
    /// Inward offset from the corresponding edge of the scrollport.
    Offset(LengthPercentage),
}

impl InsetValue {
    fn parse(values: &[ComponentValue]) -> Result<Self, TimelineParseError> {
        let trimmed = trim_whitespace_slice(values);
        if let Some(ident) = only_ident(trimmed) {
            return if ident.eq_ignore_ascii_case("auto") {
                Ok(Self::Auto)
            } else {
                Err(TimelineParseError::InvalidSyntax)
            };
        }
        let offset = length_percentage(trimmed).ok_or(TimelineParseError::InvalidSyntax)?;
        Ok(Self::Offset(offset))
    }

    /// Resolves this inset to CSS pixels.
    ///
    /// `auto` resolves to `auto_value` (the resolved `scroll-padding` for that edge);
    /// percentages resolve against `scrollport_size`.
    #[must_use]
    pub fn resolve(
        &self,
        ctx: &ValueContext,
        scrollport_size: f64,
        auto_value: f64,
    ) -> Option<f64> {
        match self {
            Self::Auto => Some(auto_value),
            Self::Offset(offset) => {
                let mut local = *ctx;
                local.percentage_basis = Some(scrollport_size);
                offset.resolve(&local)
            }
        }
    }
}

/// Computed `view-timeline-inset` item: start and end inset of the visibility range.
///
/// Spec: CSS Scroll-driven Animations Level 1 §3.4.3. An omitted second value is copied
/// from the first, so computed values always carry both.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ViewTimelineInset {
    /// Inset from the start edge of the scrollport.
    pub start: InsetValue,
    /// Inset from the end edge of the scrollport.
    pub end: InsetValue,
}

impl ViewTimelineInset {
    /// Parses one `[ auto | <length-percentage> ]{1,2}` item.
    ///
    /// # Errors
    /// Returns [`TimelineParseError::Empty`] for an empty value and
    /// [`TimelineParseError::InvalidSyntax`] for any other shape.
    pub fn parse(values: &[ComponentValue]) -> Result<Self, TimelineParseError> {
        let trimmed = trim_whitespace_slice(values);
        if trimmed.is_empty() {
            return Err(TimelineParseError::Empty);
        }
        Self::from_chunks(&whitespace_chunks(trimmed))
    }

    /// Parses already-split inset components; zero components mean `auto auto`.
    fn from_chunks(chunks: &[&[ComponentValue]]) -> Result<Self, TimelineParseError> {
        match chunks {
            [] => Ok(Self::default()),
            [only] => {
                let value = InsetValue::parse(only)?;
                Ok(Self {
                    start: value.clone(),
                    end: value,
                })
            }
            [start, end] => Ok(Self {
                start: InsetValue::parse(start)?,
                end: InsetValue::parse(end)?,
            }),
            _ => Err(TimelineParseError::InvalidSyntax),
        }
    }

    /// Resolves both insets to CSS pixels; see [`InsetValue::resolve`].
    ///
    /// `scroll_padding` is the resolved `scroll-padding` pair used by `auto`.
    #[must_use]
    pub fn resolve(
        &self,
        ctx: &ValueContext,
        scrollport_size: f64,
        scroll_padding: (f64, f64),
    ) -> Option<(f64, f64)> {
        Some((
            self.start.resolve(ctx, scrollport_size, scroll_padding.0)?,
            self.end.resolve(ctx, scrollport_size, scroll_padding.1)?,
        ))
    }
}

/// Anonymous view progress timeline created by `view()`.
///
/// Spec: CSS Scroll-driven Animations Level 1 §3.3.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewFunction {
    /// Axis of the observed scroll position.
    pub axis: ScrollAxis,
    /// Adjustment of the scrollport's visibility range.
    pub inset: ViewTimelineInset,
}

impl ViewFunction {
    /// Parses the argument list of `view()`.
    ///
    /// `[ <axis> || <'view-timeline-inset'> ]?` accepts the axis keyword at most once in
    /// any position, with zero to two inset components. Returns `None` off-grammar.
    #[must_use]
    pub fn parse(args: &[ComponentValue]) -> Option<Self> {
        let mut axis = ScrollAxis::Block;
        let mut axis_seen = false;
        let mut inset_chunks = Vec::new();
        for chunk in whitespace_chunks(trim_whitespace_slice(args)) {
            if let Some(parsed) = only_ident(chunk).and_then(axis_from_ident) {
                if axis_seen {
                    return None;
                }
                axis = parsed;
                axis_seen = true;
            } else {
                inset_chunks.push(chunk);
            }
        }
        let inset = ViewTimelineInset::from_chunks(&inset_chunks).ok()?;
        Some(Self { axis, inset })
    }
}

/// One computed `animation-timeline` list item.
///
/// Spec: CSS Scroll-driven Animations Level 1 §2.2.1 and §3.3.1, plus CSS Animations
/// Level 2 §3.2 (`<single-animation-timeline>`).
#[derive(Debug, Clone, PartialEq)]
pub enum AnimationTimeline {
    /// The default document timeline.
    Auto,
    /// No timeline: the animation does not run.
    None,
    /// A named scroll or view progress timeline declared with `scroll-timeline` or
    /// `view-timeline`.
    Named(String),
    /// An anonymous scroll progress timeline (`scroll()`).
    Scroll(ScrollFunction),
    /// An anonymous view progress timeline (`view()`).
    View(ViewFunction),
}

impl AnimationTimeline {
    /// Parses one `<single-animation-timeline>`.
    ///
    /// # Errors
    /// Returns [`TimelineParseError::Empty`] for an empty value and
    /// [`TimelineParseError::InvalidSyntax`] for any other off-grammar input.
    pub fn parse(values: &[ComponentValue]) -> Result<Self, TimelineParseError> {
        let trimmed = trim_whitespace_slice(values);
        if trimmed.is_empty() {
            return Err(TimelineParseError::Empty);
        }
        if let Some(ident) = only_ident(trimmed) {
            if ident.eq_ignore_ascii_case("auto") {
                return Ok(Self::Auto);
            }
            if ident.eq_ignore_ascii_case("none") {
                return Ok(Self::None);
            }
            if is_dashed_ident(ident) {
                return Ok(Self::Named(ident.to_owned()));
            }
            return Err(TimelineParseError::InvalidSyntax);
        }
        let [ComponentValue::Function { name, value }] = trimmed else {
            return Err(TimelineParseError::InvalidSyntax);
        };
        if name.eq_ignore_ascii_case("scroll") {
            ScrollFunction::parse(value)
                .map(Self::Scroll)
                .ok_or(TimelineParseError::InvalidSyntax)
        } else if name.eq_ignore_ascii_case("view") {
            ViewFunction::parse(value)
                .map(Self::View)
                .ok_or(TimelineParseError::InvalidSyntax)
        } else {
            Err(TimelineParseError::InvalidSyntax)
        }
    }

    /// Parses the comma-separated `animation-timeline` list.
    ///
    /// # Errors
    /// Returns [`TimelineParseError::Empty`] for an empty list and
    /// [`TimelineParseError::InvalidSyntax`] if any item is off-grammar.
    pub fn parse_list(values: &[ComponentValue]) -> Result<Vec<Self>, TimelineParseError> {
        comma_parts(values)?.into_iter().map(Self::parse).collect()
    }

    /// Name referenced by a named timeline, if this item is one.
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::Named(name) => Some(name),
            Self::Auto | Self::None | Self::Scroll(_) | Self::View(_) => None,
        }
    }
}

/// One computed `scroll-timeline-name`/`view-timeline-name` list item.
///
/// Spec: CSS Scroll-driven Animations Level 1 §2.3.1 and §3.4.1
/// (`[ none | <dashed-ident> ]#`). Names are case-sensitive, as CSS idents are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimelineName {
    /// The `none` keyword; the corresponding list slot declares no timeline.
    None,
    /// A dashed identifier such as `--my-timeline`.
    Named(String),
}

impl TimelineName {
    /// Parses one name list item.
    ///
    /// # Errors
    /// Returns [`TimelineParseError::InvalidSyntax`] unless the item is `none` or a
    /// `<dashed-ident>`.
    pub fn parse(values: &[ComponentValue]) -> Result<Self, TimelineParseError> {
        let ident = only_ident(values).ok_or(TimelineParseError::InvalidSyntax)?;
        if ident.eq_ignore_ascii_case("none") {
            Ok(Self::None)
        } else if is_dashed_ident(ident) {
            Ok(Self::Named(ident.to_owned()))
        } else {
            Err(TimelineParseError::InvalidSyntax)
        }
    }

    /// Name declared by this slot, if any.
    #[must_use]
    pub fn as_name(&self) -> Option<&str> {
        match self {
            Self::Named(name) => Some(name),
            Self::None => None,
        }
    }
}

/// A named scroll progress timeline declared on a scroll container.
///
/// Spec: CSS Scroll-driven Animations Level 1 §2.3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrollTimeline {
    /// Author-visible name referenced by `animation-timeline`.
    pub name: String,
    /// Axis of the observed scroll position.
    pub axis: ScrollAxis,
}

/// A named view progress timeline declared on a view progress subject.
///
/// Spec: CSS Scroll-driven Animations Level 1 §3.4.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewTimeline {
    /// Author-visible name referenced by `animation-timeline`.
    pub name: String,
    /// Axis of the observed scroll position.
    pub axis: ScrollAxis,
    /// Adjustment of the scrollport's visibility range.
    pub inset: ViewTimelineInset,
}

/// Parses a `scroll-timeline-name` list.
///
/// # Errors
/// Returns an error for an empty or off-grammar list.
pub fn parse_scroll_timeline_name(
    values: &[ComponentValue],
) -> Result<Vec<TimelineName>, TimelineParseError> {
    comma_parts(values)?
        .into_iter()
        .map(TimelineName::parse)
        .collect()
}

/// Parses a `scroll-timeline-axis` list (`[ block | inline | x | y ]#`).
///
/// # Errors
/// Returns an error for an empty or off-grammar list.
pub fn parse_scroll_timeline_axis(
    values: &[ComponentValue],
) -> Result<Vec<ScrollAxis>, TimelineParseError> {
    comma_parts(values)?
        .into_iter()
        .map(ScrollAxis::parse)
        .collect()
}

/// Parses a `view-timeline-name` list.
///
/// # Errors
/// Returns an error for an empty or off-grammar list.
pub fn parse_view_timeline_name(
    values: &[ComponentValue],
) -> Result<Vec<TimelineName>, TimelineParseError> {
    parse_scroll_timeline_name(values)
}

/// Parses a `view-timeline-axis` list (`[ block | inline | x | y ]#`).
///
/// # Errors
/// Returns an error for an empty or off-grammar list.
pub fn parse_view_timeline_axis(
    values: &[ComponentValue],
) -> Result<Vec<ScrollAxis>, TimelineParseError> {
    parse_scroll_timeline_axis(values)
}

/// Parses a `view-timeline-inset` list of `[ auto | <length-percentage> ]{1,2}` items.
///
/// # Errors
/// Returns an error for an empty list or an item with an invalid shape.
pub fn parse_view_timeline_inset(
    values: &[ComponentValue],
) -> Result<Vec<ViewTimelineInset>, TimelineParseError> {
    let mut insets = Vec::new();
    for part in comma_parts(values)? {
        insets.push(ViewTimelineInset::parse(part)?);
    }
    Ok(insets)
}

/// Expands coordinated `scroll-timeline-name`/`scroll-timeline-axis` lists.
///
/// Spec: CSS Scroll-driven Animations Level 1 §2.3 (coordinating list property group) and
/// CSS Values and Units Level 4 §A: a shorter list repeats as a whole until it matches the
/// coordinating base list length, and an absent axis list uses the `block` initial value.
#[must_use]
pub fn compute_scroll_timelines(
    names: &[TimelineName],
    axes: &[ScrollAxis],
) -> Vec<ScrollTimeline> {
    names
        .iter()
        .enumerate()
        .filter_map(|(index, name)| {
            let TimelineName::Named(name) = name else {
                return None;
            };
            Some(ScrollTimeline {
                name: name.clone(),
                axis: axis_at(axes, index),
            })
        })
        .collect()
}

/// Expands coordinated `view-timeline-name`/`-axis`/`-inset` lists.
///
/// Spec: CSS Scroll-driven Animations Level 1 §3.4; list repetition as for
/// [`compute_scroll_timelines`]. An absent inset list uses `auto auto`.
#[must_use]
pub fn compute_view_timelines(
    names: &[TimelineName],
    axes: &[ScrollAxis],
    insets: &[ViewTimelineInset],
) -> Vec<ViewTimeline> {
    names
        .iter()
        .enumerate()
        .filter_map(|(index, name)| {
            let TimelineName::Named(name) = name else {
                return None;
            };
            Some(ViewTimeline {
                name: name.clone(),
                axis: axis_at(axes, index),
                inset: inset_at(insets, index),
            })
        })
        .collect()
}

/// Parses the `scroll-timeline` shorthand (`[ <name> <axis>? ]#`).
///
/// `none` items declare no timeline and are dropped from the returned list.
///
/// # Errors
/// Returns an error for an empty or off-grammar list.
pub fn parse_scroll_timeline(
    values: &[ComponentValue],
) -> Result<Vec<ScrollTimeline>, TimelineParseError> {
    let mut timelines = Vec::new();
    for part in comma_parts(values)? {
        let chunks = whitespace_chunks(trim_whitespace_slice(part));
        let [name_chunk, rest @ ..] = chunks.as_slice() else {
            return Err(TimelineParseError::InvalidSyntax);
        };
        let name = TimelineName::parse(name_chunk)?;
        let axis = match rest {
            [] => ScrollAxis::Block,
            [axis_chunk] => ScrollAxis::parse(axis_chunk)?,
            _ => return Err(TimelineParseError::InvalidSyntax),
        };
        if let TimelineName::Named(name) = name {
            timelines.push(ScrollTimeline { name, axis });
        }
    }
    Ok(timelines)
}

/// Parses the `view-timeline` shorthand (`[ <name> [ <axis> || <inset> ]? ]#`).
///
/// `none` items declare no timeline and are dropped from the returned list.
///
/// # Errors
/// Returns an error for an empty or off-grammar list.
pub fn parse_view_timeline(
    values: &[ComponentValue],
) -> Result<Vec<ViewTimeline>, TimelineParseError> {
    let mut timelines = Vec::new();
    for part in comma_parts(values)? {
        let chunks = whitespace_chunks(trim_whitespace_slice(part));
        let [name_chunk, rest @ ..] = chunks.as_slice() else {
            return Err(TimelineParseError::InvalidSyntax);
        };
        let name = TimelineName::parse(name_chunk)?;
        let mut axis = ScrollAxis::Block;
        let mut axis_seen = false;
        let mut inset_chunks = Vec::new();
        for chunk in rest {
            if let Some(parsed) = only_ident(chunk).and_then(axis_from_ident) {
                if axis_seen {
                    return Err(TimelineParseError::InvalidSyntax);
                }
                axis = parsed;
                axis_seen = true;
            } else {
                inset_chunks.push(*chunk);
            }
        }
        let inset = ViewTimelineInset::from_chunks(&inset_chunks)?;
        if let TimelineName::Named(name) = name {
            timelines.push(ViewTimeline { name, axis, inset });
        }
    }
    Ok(timelines)
}

/// A predefined named timeline range.
///
/// Spec: CSS Scroll-driven Animations Level 1 §3.1 and Appendix A
/// (`<timeline-range-name>`). `scroll` is a range of the underlying scroll container and is
/// not an `animation-range` name, so it is not modelled here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimelineRange {
    /// Full range of the view progress timeline.
    Cover,
    /// Range where the box is fully contained by, or fully covers, the visibility range.
    Contain,
    /// Range where the box enters the visibility range.
    Entry,
    /// Range where the box exits the visibility range.
    Exit,
    /// Range where the box crosses the end edge of the visibility range.
    EntryCrossing,
    /// Range where the box crosses the start edge of the visibility range.
    ExitCrossing,
    /// Full range of the scroll container underlying a view progress timeline.
    ///
    /// Unlike the other ranges, this is not determined by the subject and scrollport
    /// geometry alone; supply it with [`TimelineRangeMap::with_container_scroll_range`].
    Scroll,
}

impl TimelineRange {
    /// Parses a `<timeline-range-name>` identifier.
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

    /// Canonical keyword for this range.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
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

/// One computed `animation-range-start`/`animation-range-end` list item.
///
/// Spec: CSS Scroll-driven Animations Level 1 Appendix A. Omitting the percentage after a
/// range name is canonicalized to `0%` for a start and `100%` for an end.
#[derive(Debug, Clone, PartialEq)]
pub enum RangeBound {
    /// `normal`: the start or end of the whole timeline.
    Normal,
    /// A bare `<length-percentage>` measured from the start of the whole timeline.
    Overall(LengthPercentage),
    /// A named timeline range plus an offset within it.
    Named {
        /// Named range the offset is measured in.
        range: TimelineRange,
        /// Offset from the start of `range`.
        offset: LengthPercentage,
    },
}

impl RangeBound {
    fn parse(values: &[ComponentValue], is_end: bool) -> Result<Self, TimelineParseError> {
        let trimmed = trim_whitespace_slice(values);
        if trimmed.is_empty() {
            return Err(TimelineParseError::Empty);
        }
        let default_offset = if is_end { 100.0 } else { 0.0 };
        match whitespace_chunks(trimmed).as_slice() {
            [only] => {
                if let Some(ident) = only_ident(only) {
                    if ident.eq_ignore_ascii_case("normal") {
                        Ok(Self::Normal)
                    } else if let Some(range) = TimelineRange::from_ident(ident) {
                        Ok(Self::Named {
                            range,
                            offset: LengthPercentage::Percentage(default_offset),
                        })
                    } else {
                        Err(TimelineParseError::InvalidSyntax)
                    }
                } else if let Some(offset) = length_percentage(only) {
                    Ok(Self::Overall(offset))
                } else {
                    Err(TimelineParseError::InvalidSyntax)
                }
            }
            [name_chunk, offset_chunk] => {
                let ident = only_ident(name_chunk).ok_or(TimelineParseError::InvalidSyntax)?;
                let range =
                    TimelineRange::from_ident(ident).ok_or(TimelineParseError::InvalidSyntax)?;
                let offset =
                    length_percentage(offset_chunk).ok_or(TimelineParseError::InvalidSyntax)?;
                Ok(Self::Named { range, offset })
            }
            _ => Err(TimelineParseError::InvalidSyntax),
        }
    }

    fn resolve_point(
        &self,
        map: &TimelineRangeMap,
        ctx: &ValueContext,
        normal: f64,
    ) -> Option<f64> {
        match self {
            Self::Normal => Some(normal),
            Self::Overall(offset) => resolve_offset(map.overall(), offset, ctx),
            Self::Named { range, offset } => resolve_offset(map.range(*range)?, offset, ctx),
        }
    }

    /// Resolves this bound as the start of an attachment range, in CSS px.
    ///
    /// `normal` resolves to the start of the timeline; a named range that the timeline
    /// does not define yields `None`.
    #[must_use]
    pub fn resolve_start(&self, map: &TimelineRangeMap, ctx: &ValueContext) -> Option<f64> {
        self.resolve_point(map, ctx, map.overall().0)
    }

    /// Resolves this bound as the end of an attachment range, in CSS px.
    ///
    /// `normal` resolves to the end of the timeline; a named range that the timeline does
    /// not define yields `None`.
    #[must_use]
    pub fn resolve_end(&self, map: &TimelineRangeMap, ctx: &ValueContext) -> Option<f64> {
        self.resolve_point(map, ctx, map.overall().1)
    }
}

/// Computed `animation-range-start`/`animation-range-end` pair for one animation.
///
/// Spec: CSS Scroll-driven Animations Level 1 Appendix A.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationRange {
    /// Start of the attachment range.
    pub start: RangeBound,
    /// End of the attachment range.
    pub end: RangeBound,
}

impl AnimationRange {
    /// Resolves the attachment range to scroll offsets in CSS px.
    ///
    /// Returns `None` when the timeline is inactive (its cover range has no length) or
    /// when a bound names a range the timeline does not define, such as `entry` on a
    /// scroll progress timeline. Percentages resolve against the named range's length, or
    /// against the whole timeline for [`RangeBound::Overall`].
    #[must_use]
    pub fn resolve(&self, map: &TimelineRangeMap, ctx: &ValueContext) -> Option<AttachmentRange> {
        if !map.is_active() {
            return None;
        }
        Some(AttachmentRange {
            start: self.start.resolve_start(map, ctx)?,
            end: self.end.resolve_end(map, ctx)?,
        })
    }
}

/// Resolved attachment range as scroll offsets in CSS px along the timeline axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AttachmentRange {
    /// Start of the attachment range.
    pub start: f64,
    /// End of the attachment range.
    pub end: f64,
}

impl AttachmentRange {
    /// Expresses the range as progress fractions of the whole timeline.
    ///
    /// Returns `None` for a timeline of zero length.
    #[must_use]
    pub fn progress(self, map: &TimelineRangeMap) -> Option<(f64, f64)> {
        let (start, end) = map.overall();
        let length = end - start;
        if length <= 0.0 || length.is_nan() {
            return None;
        }
        Some(((self.start - start) / length, (self.end - start) / length))
    }
}

/// Physical scroll offsets of a timeline's named ranges, in CSS px.
///
/// Spec: CSS Scroll-driven Animations Level 1 §2.1 (scroll progress timelines) and §3.1
/// (view progress timeline ranges). A scroll progress timeline only has `cover` and
/// `contain`; they coincide with the full scroll range. A view progress timeline defines
/// the six visibility-based ranges from the scrollport size, the subject size, the
/// subject's start offset in the scrollport's coordinate space, and the resolved
/// visibility-range insets. Its `scroll` range additionally needs the scroll container's
/// own scroll offsets, supplied by [`TimelineRangeMap::with_container_scroll_range`].
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineRangeMap {
    cover: (f64, f64),
    contain: (f64, f64),
    entry: Option<(f64, f64)>,
    exit: Option<(f64, f64)>,
    entry_crossing: Option<(f64, f64)>,
    exit_crossing: Option<(f64, f64)>,
    scroll: Option<(f64, f64)>,
}

impl TimelineRangeMap {
    /// Geometry of a scroll progress timeline over `[offset_start, offset_end]`.
    #[must_use]
    pub fn scroll(offset_start: f64, offset_end: f64) -> Self {
        let cover = (offset_start, offset_end);
        Self {
            cover,
            contain: cover,
            entry: None,
            exit: None,
            entry_crossing: None,
            exit_crossing: None,
            scroll: Some(cover),
        }
    }

    /// Geometry of a view progress timeline.
    ///
    /// `subject_start` is the subject's start border edge in the scrollport coordinate
    /// space at scroll offset zero; `insets` is the resolved `(start, end)` visibility-range
    /// inset pair. See CSS Scroll-driven Animations Level 1 §3.1.
    #[must_use]
    pub fn view(
        scrollport_size: f64,
        subject_size: f64,
        subject_start: f64,
        insets: (f64, f64),
    ) -> Self {
        let (inset_start, inset_end) = insets;
        let visible_start = inset_start;
        let visible_end = scrollport_size - inset_end;
        let cover = (
            subject_start - visible_end,
            subject_start + subject_size - visible_start,
        );
        let contain_a = subject_start - visible_start;
        let contain_b = subject_start + subject_size - visible_end;
        let contain = (contain_a.min(contain_b), contain_a.max(contain_b));
        Self {
            cover,
            contain,
            entry: Some((cover.0, contain.0)),
            exit: Some((contain.1, cover.1)),
            entry_crossing: Some((cover.0, contain_b)),
            exit_crossing: Some((contain_a, cover.1)),
            scroll: None,
        }
    }

    /// Supplies the scroll container's own scroll offsets for the `scroll` range.
    ///
    /// Spec: CSS Scroll-driven Animations Level 1 §3.1 — the `scroll` range covers the full
    /// range of the scroll container underlying the view progress timeline, which the
    /// subject/scrollport geometry cannot express on its own.
    #[must_use]
    pub fn with_container_scroll_range(self, offsets: (f64, f64)) -> Self {
        Self {
            scroll: Some(offsets),
            ..self
        }
    }

    /// Scroll offsets of `range`, or `None` if the timeline does not define it.
    #[must_use]
    pub fn range(&self, range: TimelineRange) -> Option<(f64, f64)> {
        match range {
            TimelineRange::Cover => Some(self.cover),
            TimelineRange::Contain => Some(self.contain),
            TimelineRange::Entry => self.entry,
            TimelineRange::Exit => self.exit,
            TimelineRange::EntryCrossing => self.entry_crossing,
            TimelineRange::ExitCrossing => self.exit_crossing,
            TimelineRange::Scroll => self.scroll,
        }
    }

    /// Scroll offsets of the whole timeline, which is the `cover` range.
    #[must_use]
    pub fn overall(&self) -> (f64, f64) {
        self.cover
    }

    /// Whether the timeline has a non-zero range.
    ///
    /// Spec: CSS Scroll-driven Animations Level 1 §2.1 and §3.2 — a timeline is inactive
    /// when its 0% and 100% positions coincide.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.cover.1 > self.cover.0
    }
}

/// Computed `timeline-scope` value.
///
/// Spec: CSS Scroll-driven Animations Level 1 Appendix B
/// (`none | all | <dashed-ident>#`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimelineScope {
    /// The `none` keyword.
    None,
    /// The `all` keyword.
    All,
    /// Explicitly scoped timeline names.
    Names(Vec<String>),
}

/// Parses a `timeline-scope` value.
///
/// # Errors
/// Returns [`TimelineParseError::Empty`] for an empty value and
/// [`TimelineParseError::InvalidSyntax`] for a non-dashed identifier in the name list.
pub fn parse_timeline_scope(
    values: &[ComponentValue],
) -> Result<TimelineScope, TimelineParseError> {
    let parts = comma_parts(values)?;
    if let [only] = parts.as_slice()
        && let Some(ident) = only_ident(only)
    {
        if ident.eq_ignore_ascii_case("none") {
            return Ok(TimelineScope::None);
        }
        if ident.eq_ignore_ascii_case("all") {
            return Ok(TimelineScope::All);
        }
    }
    let mut names = Vec::with_capacity(parts.len());
    for part in parts {
        let ident = only_ident(part).ok_or(TimelineParseError::InvalidSyntax)?;
        if !is_dashed_ident(ident) {
            return Err(TimelineParseError::InvalidSyntax);
        }
        names.push(ident.to_owned());
    }
    Ok(TimelineScope::Names(names))
}

/// Parses the `animation-range-start` list.
///
/// # Errors
/// Returns an error for an empty or off-grammar list.
pub fn parse_animation_range_start(
    values: &[ComponentValue],
) -> Result<Vec<RangeBound>, TimelineParseError> {
    comma_parts(values)?
        .into_iter()
        .map(|part| RangeBound::parse(part, false))
        .collect()
}

/// Parses the `animation-range-end` list.
///
/// # Errors
/// Returns an error for an empty or off-grammar list.
pub fn parse_animation_range_end(
    values: &[ComponentValue],
) -> Result<Vec<RangeBound>, TimelineParseError> {
    comma_parts(values)?
        .into_iter()
        .map(|part| RangeBound::parse(part, true))
        .collect()
}

/// Parses the `animation-range` shorthand (`[ <start> <end>? ]#`).
///
/// Follows the expansion rules and examples of CSS Scroll-driven Animations Level 1
/// Appendix A: an omitted end inherits the start's range name at `100%` when the start was
/// named, and is `normal` otherwise.
///
/// # Errors
/// Returns an error for an empty or off-grammar list.
pub fn parse_animation_range(
    values: &[ComponentValue],
) -> Result<Vec<AnimationRange>, TimelineParseError> {
    comma_parts(values)?
        .into_iter()
        .map(parse_animation_range_item)
        .collect()
}

fn parse_animation_range_item(
    values: &[ComponentValue],
) -> Result<AnimationRange, TimelineParseError> {
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() {
        return Err(TimelineParseError::Empty);
    }
    let chunks = whitespace_chunks(trimmed);
    let mut index;
    let start = if let Some(range) = range_name(chunks[0]) {
        index = 1;
        let mut offset = LengthPercentage::Percentage(0.0);
        if let Some(parsed) = chunks.get(index).and_then(|chunk| length_percentage(chunk)) {
            offset = parsed;
            index += 1;
        }
        RangeBound::Named { range, offset }
    } else if is_normal(chunks[0]) {
        index = 1;
        RangeBound::Normal
    } else if let Some(offset) = length_percentage(chunks[0]) {
        index = 1;
        RangeBound::Overall(offset)
    } else {
        return Err(TimelineParseError::InvalidSyntax);
    };

    let end = if index == chunks.len() {
        match &start {
            RangeBound::Named { range, .. } => RangeBound::Named {
                range: *range,
                offset: LengthPercentage::Percentage(100.0),
            },
            RangeBound::Normal | RangeBound::Overall(_) => RangeBound::Normal,
        }
    } else if let Some(range) = range_name(chunks[index]) {
        index += 1;
        let mut offset = LengthPercentage::Percentage(100.0);
        if let Some(parsed) = chunks.get(index).and_then(|chunk| length_percentage(chunk)) {
            offset = parsed;
            index += 1;
        }
        RangeBound::Named { range, offset }
    } else if is_normal(chunks[index]) {
        index += 1;
        RangeBound::Normal
    } else if let Some(offset) = length_percentage(chunks[index]) {
        index += 1;
        RangeBound::Overall(offset)
    } else {
        return Err(TimelineParseError::InvalidSyntax);
    };

    if index != chunks.len() {
        return Err(TimelineParseError::InvalidSyntax);
    }
    Ok(AnimationRange { start, end })
}

fn resolve_offset(
    segment: (f64, f64),
    offset: &LengthPercentage,
    ctx: &ValueContext,
) -> Option<f64> {
    let mut local = *ctx;
    local.percentage_basis = Some(segment.1 - segment.0);
    Some(segment.0 + offset.resolve(&local)?)
}

fn axis_at(axes: &[ScrollAxis], index: usize) -> ScrollAxis {
    if axes.is_empty() {
        ScrollAxis::Block
    } else {
        axes[index % axes.len()]
    }
}

fn inset_at(insets: &[ViewTimelineInset], index: usize) -> ViewTimelineInset {
    if insets.is_empty() {
        ViewTimelineInset::default()
    } else {
        insets[index % insets.len()].clone()
    }
}

fn axis_from_ident(ident: &str) -> Option<ScrollAxis> {
    match ident.to_ascii_lowercase().as_str() {
        "block" => Some(ScrollAxis::Block),
        "inline" => Some(ScrollAxis::Inline),
        "x" => Some(ScrollAxis::X),
        "y" => Some(ScrollAxis::Y),
        _ => None,
    }
}

fn scroller_from_ident(ident: &str) -> Option<Scroller> {
    match ident.to_ascii_lowercase().as_str() {
        "nearest" => Some(Scroller::Nearest),
        "root" => Some(Scroller::Root),
        "self" => Some(Scroller::SelfElement),
        _ => None,
    }
}

fn is_dashed_ident(ident: &str) -> bool {
    ident.starts_with("--")
}

fn is_normal(values: &[ComponentValue]) -> bool {
    only_ident(values).is_some_and(|ident| ident.eq_ignore_ascii_case("normal"))
}

fn range_name(values: &[ComponentValue]) -> Option<TimelineRange> {
    only_ident(values).and_then(TimelineRange::from_ident)
}

fn length_percentage(values: &[ComponentValue]) -> Option<LengthPercentage> {
    LengthPercentage::parse(trim_whitespace_slice(values)).ok()
}

fn ident_of(value: &ComponentValue) -> Option<&str> {
    match value {
        ComponentValue::PreservedToken(Token::Ident(ident)) => Some(ident.as_str()),
        _ => None,
    }
}

fn only_ident(values: &[ComponentValue]) -> Option<&str> {
    match trim_whitespace_slice(values) {
        [ComponentValue::PreservedToken(Token::Ident(ident))] => Some(ident.as_str()),
        _ => None,
    }
}

/// Splits a value list on top-level whitespace. Functions and blocks stay atomic.
fn whitespace_chunks(values: &[ComponentValue]) -> Vec<&[ComponentValue]> {
    let mut chunks = Vec::new();
    let mut start = None;
    for (index, value) in values.iter().enumerate() {
        let is_whitespace = matches!(value, ComponentValue::PreservedToken(Token::Whitespace));
        match (is_whitespace, start) {
            (false, None) => start = Some(index),
            (true, Some(begin)) => {
                chunks.push(&values[begin..index]);
                start = None;
            }
            _ => {}
        }
    }
    if let Some(begin) = start {
        chunks.push(&values[begin..]);
    }
    chunks
}

/// Splits a value list on top-level commas, rejecting empty input and empty items.
fn comma_parts(values: &[ComponentValue]) -> Result<Vec<&[ComponentValue]>, TimelineParseError> {
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() {
        return Err(TimelineParseError::Empty);
    }
    let parts = split_top_level_commas(trimmed);
    if parts
        .iter()
        .any(|part| trim_whitespace_slice(part).is_empty())
    {
        return Err(TimelineParseError::InvalidSyntax);
    }
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use ae_css::parser::{ComponentValue, parse_component_values_str};
    use ae_css::values::{LengthPercentage, LengthUnit, ValueContext};

    use super::{
        AnimationRange, AnimationTimeline, AttachmentRange, InsetValue, RangeBound, ScrollAxis,
        ScrollFunction, ScrollTimeline, Scroller, TimelineName, TimelineParseError, TimelineRange,
        TimelineRangeMap, TimelineScope, ViewFunction, ViewTimeline, ViewTimelineInset,
        compute_scroll_timelines, compute_view_timelines, parse_animation_range,
        parse_animation_range_end, parse_animation_range_start, parse_scroll_timeline,
        parse_scroll_timeline_axis, parse_scroll_timeline_name, parse_timeline_scope,
        parse_view_timeline, parse_view_timeline_inset,
    };

    fn values(css: &str) -> Vec<ComponentValue> {
        parse_component_values_str(css)
    }

    fn percent(value: f64) -> LengthPercentage {
        LengthPercentage::Percentage(value)
    }

    fn px(value: f64) -> LengthPercentage {
        LengthPercentage::Length(value, LengthUnit::Px)
    }

    fn timelines(css: &str) -> Result<Vec<AnimationTimeline>, TimelineParseError> {
        AnimationTimeline::parse_list(&values(css))
    }

    fn first_timeline(css: &str) -> AnimationTimeline {
        let mut parsed = timelines(css).unwrap_or_default();
        assert_eq!(parsed.len(), 1);
        parsed.remove(0)
    }

    fn first_range(css: &str) -> AnimationRange {
        let mut parsed = parse_animation_range(&values(css)).unwrap_or_default();
        assert_eq!(parsed.len(), 1);
        parsed.remove(0)
    }

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {expected}, got {actual}"
        );
    }

    fn assert_pair(actual: (f64, f64), expected: (f64, f64)) {
        assert_close(actual.0, expected.0);
        assert_close(actual.1, expected.1);
    }

    fn map_range(map: &TimelineRangeMap, range: TimelineRange) -> (f64, f64) {
        map.range(range).unwrap_or((f64::NAN, f64::NAN))
    }

    fn resolved_range(
        range: &AnimationRange,
        map: &TimelineRangeMap,
        ctx: &ValueContext,
    ) -> (f64, f64) {
        range
            .resolve(map, ctx)
            .map_or((f64::NAN, f64::NAN), |resolved| {
                (resolved.start, resolved.end)
            })
    }

    fn resolved_insets(inset: &ViewTimelineInset, scrollport: f64) -> (f64, f64) {
        inset
            .resolve(&ValueContext::default(), scrollport, (0.0, 0.0))
            .unwrap_or((f64::NAN, f64::NAN))
    }

    #[test]
    fn scroll_notation_applies_defaults_and_accepts_both_arguments() {
        assert_eq!(
            timelines("scroll()"),
            Ok(vec![AnimationTimeline::Scroll(ScrollFunction::default())])
        );
        for css in [
            "scroll(block)",
            "scroll(nearest)",
            "scroll(block nearest)",
            "scroll(nearest block)",
        ] {
            assert_eq!(timelines(css), timelines("scroll()"), "css: {css}");
        }
        assert_eq!(
            timelines("scroll(root x)"),
            Ok(vec![AnimationTimeline::Scroll(ScrollFunction {
                scroller: Scroller::Root,
                axis: ScrollAxis::X,
            })])
        );
        assert_eq!(
            timelines("scroll(self inline)"),
            Ok(vec![AnimationTimeline::Scroll(ScrollFunction {
                scroller: Scroller::SelfElement,
                axis: ScrollAxis::Inline,
            })])
        );
    }

    #[test]
    fn scroll_notation_rejects_conflicting_or_unknown_arguments() {
        for css in [
            "scroll(block inline)",
            "scroll(root self)",
            "scroll(sideways)",
            "scroll(block, inline)",
            "scroll(1px)",
            "scroll(-block)",
        ] {
            assert_eq!(
                timelines(css),
                Err(TimelineParseError::InvalidSyntax),
                "css: {css}"
            );
        }
    }

    #[test]
    fn view_notation_parses_axis_and_inset_forms() {
        assert_eq!(
            timelines("view()"),
            Ok(vec![AnimationTimeline::View(ViewFunction {
                axis: ScrollAxis::Block,
                inset: ViewTimelineInset::default(),
            })])
        );
        assert_eq!(
            timelines("view(inline 10%)"),
            Ok(vec![AnimationTimeline::View(ViewFunction {
                axis: ScrollAxis::Inline,
                inset: ViewTimelineInset {
                    start: InsetValue::Offset(percent(10.0)),
                    end: InsetValue::Offset(percent(10.0)),
                },
            })])
        );
        assert_eq!(
            timelines("view(10% 20% block)"),
            Ok(vec![AnimationTimeline::View(ViewFunction {
                axis: ScrollAxis::Block,
                inset: ViewTimelineInset {
                    start: InsetValue::Offset(percent(10.0)),
                    end: InsetValue::Offset(percent(20.0)),
                },
            })])
        );
        assert_eq!(
            timelines("view(auto 5px)"),
            Ok(vec![AnimationTimeline::View(ViewFunction {
                axis: ScrollAxis::Block,
                inset: ViewTimelineInset {
                    start: InsetValue::Auto,
                    end: InsetValue::Offset(px(5.0)),
                },
            })])
        );
    }

    #[test]
    fn view_notation_rejects_conflicting_axes_and_extra_insets() {
        for css in [
            "view(block inline)",
            "view(1px 2px 3px)",
            "view(block auto 5px 6px)",
            "view(diagonal)",
        ] {
            assert_eq!(
                timelines(css),
                Err(TimelineParseError::InvalidSyntax),
                "css: {css}"
            );
        }
    }

    #[test]
    fn animation_timeline_list_parses_every_item_form() {
        let items = timelines("auto, none, --my-timeline, scroll(root x), view(block 10%)")
            .unwrap_or_default();
        assert_eq!(items.len(), 5);
        assert_eq!(items[0], AnimationTimeline::Auto);
        assert_eq!(items[1], AnimationTimeline::None);
        assert_eq!(
            items[2],
            AnimationTimeline::Named("--my-timeline".to_owned())
        );
        assert_eq!(
            items[3],
            AnimationTimeline::Scroll(ScrollFunction {
                scroller: Scroller::Root,
                axis: ScrollAxis::X,
            })
        );
        assert!(matches!(items[4], AnimationTimeline::View(_)));
        assert_eq!(items[2].name(), Some("--my-timeline"));
        assert_eq!(items[0].name(), None);
    }

    #[test]
    fn animation_timeline_rejects_bad_names_and_empty_lists() {
        for css in ["timeline", "--t, plain", "other()", "scroll() scroll()"] {
            assert_eq!(
                timelines(css),
                Err(TimelineParseError::InvalidSyntax),
                "css: {css}"
            );
        }
        assert_eq!(timelines(""), Err(TimelineParseError::Empty));
        assert_eq!(
            timelines("--a, , --b"),
            Err(TimelineParseError::InvalidSyntax)
        );
    }

    #[test]
    fn scroll_timeline_longhands_use_coordinated_lists() {
        let names = parse_scroll_timeline_name(&values("--a, --b, none, --c")).unwrap_or_default();
        let axes = parse_scroll_timeline_axis(&values("inline")).unwrap_or_default();
        assert_eq!(
            compute_scroll_timelines(&names, &axes),
            vec![
                ScrollTimeline {
                    name: "--a".to_owned(),
                    axis: ScrollAxis::Inline,
                },
                ScrollTimeline {
                    name: "--b".to_owned(),
                    axis: ScrollAxis::Inline,
                },
                ScrollTimeline {
                    name: "--c".to_owned(),
                    axis: ScrollAxis::Inline,
                },
            ]
        );

        let names = parse_scroll_timeline_name(&values("--a, --b, --c")).unwrap_or_default();
        let axes = parse_scroll_timeline_axis(&values("inline, x")).unwrap_or_default();
        assert_eq!(
            compute_scroll_timelines(&names, &axes)
                .iter()
                .map(|timeline| timeline.axis)
                .collect::<Vec<_>>(),
            vec![ScrollAxis::Inline, ScrollAxis::X, ScrollAxis::Inline]
        );

        let names = parse_scroll_timeline_name(&values("--a, --b")).unwrap_or_default();
        assert_eq!(
            compute_scroll_timelines(&names, &[])
                .iter()
                .map(|timeline| timeline.axis)
                .collect::<Vec<_>>(),
            vec![ScrollAxis::Block, ScrollAxis::Block]
        );
    }

    #[test]
    fn scroll_timeline_longhands_reject_bad_items() {
        assert_eq!(
            parse_scroll_timeline_name(&values("not-dashed, --ok")),
            Err(TimelineParseError::InvalidSyntax)
        );
        assert_eq!(
            parse_scroll_timeline_name(&values("--a,")),
            Err(TimelineParseError::InvalidSyntax)
        );
        assert_eq!(
            parse_scroll_timeline_axis(&values("horizontal")),
            Err(TimelineParseError::InvalidSyntax)
        );
        assert_eq!(
            parse_scroll_timeline_name(&values("")),
            Err(TimelineParseError::Empty)
        );
    }

    #[test]
    fn scroll_timeline_shorthand_pairs_names_with_axes() {
        assert_eq!(
            parse_scroll_timeline(&values("--a inline, --b, none x")).unwrap_or_default(),
            vec![
                ScrollTimeline {
                    name: "--a".to_owned(),
                    axis: ScrollAxis::Inline,
                },
                ScrollTimeline {
                    name: "--b".to_owned(),
                    axis: ScrollAxis::Block,
                },
            ]
        );
        assert_eq!(
            parse_scroll_timeline(&values("--a 5px")),
            Err(TimelineParseError::InvalidSyntax)
        );
        assert_eq!(
            parse_scroll_timeline(&values("--a inline x")),
            Err(TimelineParseError::InvalidSyntax)
        );
    }

    #[test]
    fn view_timeline_shorthand_and_insets_compute_together() {
        let computed = parse_view_timeline(&values("--a block 10%, --b 5px 15%, --c inline"))
            .unwrap_or_default();
        assert_eq!(computed.len(), 3);
        assert_eq!(
            computed[0],
            ViewTimeline {
                name: "--a".to_owned(),
                axis: ScrollAxis::Block,
                inset: ViewTimelineInset {
                    start: InsetValue::Offset(percent(10.0)),
                    end: InsetValue::Offset(percent(10.0)),
                },
            }
        );
        assert_eq!(
            computed[1].inset,
            ViewTimelineInset {
                start: InsetValue::Offset(px(5.0)),
                end: InsetValue::Offset(percent(15.0)),
            }
        );
        assert_eq!(computed[2].axis, ScrollAxis::Inline);
        assert_eq!(computed[2].inset, ViewTimelineInset::default());

        let names = parse_scroll_timeline_name(&values("--a, --b, --c")).unwrap_or_default();
        let axes = parse_scroll_timeline_axis(&values("x")).unwrap_or_default();
        let insets = parse_view_timeline_inset(&values("auto, 10% 20%")).unwrap_or_default();
        let coordinated = compute_view_timelines(&names, &axes, &insets);
        assert_eq!(coordinated.len(), 3);
        assert_eq!(coordinated[0].inset, ViewTimelineInset::default());
        assert_eq!(
            coordinated[1].inset,
            ViewTimelineInset {
                start: InsetValue::Offset(percent(10.0)),
                end: InsetValue::Offset(percent(20.0)),
            }
        );
        assert_eq!(coordinated[2].inset, coordinated[0].inset);
        assert_eq!(coordinated[2].axis, ScrollAxis::X);
    }

    #[test]
    fn view_timeline_inset_resolution_uses_scrollport_and_scroll_padding() {
        let ctx = ValueContext::default();
        let auto_resolved = ViewTimelineInset::default()
            .resolve(&ctx, 400.0, (12.0, 8.0))
            .unwrap_or((f64::NAN, f64::NAN));
        assert_pair(auto_resolved, (12.0, 8.0));

        let inset = ViewTimelineInset {
            start: InsetValue::Offset(percent(10.0)),
            end: InsetValue::Offset(px(20.0)),
        };
        assert_pair(resolved_insets(&inset, 400.0), (40.0, 20.0));
    }

    #[test]
    fn view_timeline_inset_rejects_extra_values() {
        assert_eq!(
            ViewTimelineInset::parse(&values("10px 20px 30px")),
            Err(TimelineParseError::InvalidSyntax)
        );
        assert_eq!(
            parse_view_timeline_inset(&values("10px 20px, auto")).unwrap_or_default(),
            vec![
                ViewTimelineInset {
                    start: InsetValue::Offset(px(10.0)),
                    end: InsetValue::Offset(px(20.0)),
                },
                ViewTimelineInset::default(),
            ]
        );
        assert_eq!(
            parse_view_timeline_inset(&values("10px 20px 30px, auto")),
            Err(TimelineParseError::InvalidSyntax)
        );
        assert_eq!(
            ViewTimelineInset::parse(&values("")),
            Err(TimelineParseError::Empty)
        );
    }

    #[test]
    fn view_range_geometry_matches_spec_definitions() {
        // Small subject: entry/entry-crossing and exit/exit-crossing coincide.
        let small = TimelineRangeMap::view(500.0, 100.0, 600.0, (0.0, 0.0));
        assert_pair(map_range(&small, TimelineRange::Cover), (100.0, 700.0));
        assert_pair(map_range(&small, TimelineRange::Contain), (200.0, 600.0));
        assert_pair(map_range(&small, TimelineRange::Entry), (100.0, 200.0));
        assert_pair(map_range(&small, TimelineRange::Exit), (600.0, 700.0));
        assert_pair(
            map_range(&small, TimelineRange::EntryCrossing),
            (100.0, 200.0),
        );
        assert_pair(
            map_range(&small, TimelineRange::ExitCrossing),
            (600.0, 700.0),
        );

        // Large subject: crossing ranges span the containment boundaries.
        let large = TimelineRangeMap::view(400.0, 1000.0, 500.0, (0.0, 0.0));
        assert_pair(map_range(&large, TimelineRange::Cover), (100.0, 1500.0));
        assert_pair(map_range(&large, TimelineRange::Contain), (500.0, 1100.0));
        assert_pair(map_range(&large, TimelineRange::Entry), (100.0, 500.0));
        assert_pair(map_range(&large, TimelineRange::Exit), (1100.0, 1500.0));
        assert_pair(
            map_range(&large, TimelineRange::EntryCrossing),
            (100.0, 1100.0),
        );
        assert_pair(
            map_range(&large, TimelineRange::ExitCrossing),
            (500.0, 1500.0),
        );
        assert!(large.is_active());
    }

    #[test]
    fn view_range_geometry_applies_resolved_insets() {
        let inset = ViewTimelineInset {
            start: InsetValue::Offset(percent(10.0)),
            end: InsetValue::Offset(percent(25.0)),
        };
        // The visibility range is [40, 300] within the 400px scrollport.
        let map = TimelineRangeMap::view(400.0, 100.0, 500.0, resolved_insets(&inset, 400.0));
        assert_pair(map_range(&map, TimelineRange::Cover), (200.0, 560.0));
        assert_pair(map_range(&map, TimelineRange::Contain), (300.0, 460.0));
    }

    #[test]
    fn scroll_range_map_defines_only_cover_and_contain() {
        let map = TimelineRangeMap::scroll(0.0, 800.0);
        assert_pair(map.overall(), (0.0, 800.0));
        assert_pair(map_range(&map, TimelineRange::Cover), (0.0, 800.0));
        assert_pair(map_range(&map, TimelineRange::Contain), (0.0, 800.0));
        assert_pair(map_range(&map, TimelineRange::Scroll), (0.0, 800.0));
        assert_eq!(map.range(TimelineRange::Entry), None);
        assert_eq!(map.range(TimelineRange::ExitCrossing), None);
        assert!(map.is_active());
        assert!(!TimelineRangeMap::scroll(500.0, 500.0).is_active());
    }

    #[test]
    fn view_range_map_supplies_the_container_scroll_range_on_request() {
        let map = TimelineRangeMap::view(500.0, 100.0, 600.0, (0.0, 0.0));
        assert_eq!(map.range(TimelineRange::Scroll), None);
        let with_scroll = map.with_container_scroll_range((0.0, 2000.0));
        assert_pair(
            map_range(&with_scroll, TimelineRange::Scroll),
            (0.0, 2000.0),
        );

        let ctx = ValueContext::default();
        assert_pair(
            resolved_range(&first_range("scroll 10% scroll 90%"), &with_scroll, &ctx),
            (200.0, 1800.0),
        );
    }

    #[test]
    fn animation_range_longhands_canonicalize_defaults() {
        assert_eq!(
            parse_animation_range_start(&values("entry")),
            Ok(vec![RangeBound::Named {
                range: TimelineRange::Entry,
                offset: percent(0.0),
            }])
        );
        assert_eq!(
            parse_animation_range_end(&values("entry")),
            Ok(vec![RangeBound::Named {
                range: TimelineRange::Entry,
                offset: percent(100.0),
            }])
        );
        assert_eq!(
            parse_animation_range_start(&values("normal, 10%, exit 25%")),
            Ok(vec![
                RangeBound::Normal,
                RangeBound::Overall(percent(10.0)),
                RangeBound::Named {
                    range: TimelineRange::Exit,
                    offset: percent(25.0),
                },
            ])
        );
        assert_eq!(
            parse_animation_range_end(&values("10px")),
            Ok(vec![RangeBound::Overall(px(10.0))])
        );
        for css in ["sideways", "entry 10% 20%", "entry px", "10% 20%"] {
            assert_eq!(
                parse_animation_range_start(&values(css)),
                Err(TimelineParseError::InvalidSyntax),
                "css: {css}"
            );
        }
    }

    #[test]
    fn animation_range_shorthand_matches_spec_examples() {
        let cases = [
            (
                "entry 10% exit 90%",
                AnimationRange {
                    start: RangeBound::Named {
                        range: TimelineRange::Entry,
                        offset: percent(10.0),
                    },
                    end: RangeBound::Named {
                        range: TimelineRange::Exit,
                        offset: percent(90.0),
                    },
                },
            ),
            (
                "entry",
                AnimationRange {
                    start: RangeBound::Named {
                        range: TimelineRange::Entry,
                        offset: percent(0.0),
                    },
                    end: RangeBound::Named {
                        range: TimelineRange::Entry,
                        offset: percent(100.0),
                    },
                },
            ),
            (
                "entry exit",
                AnimationRange {
                    start: RangeBound::Named {
                        range: TimelineRange::Entry,
                        offset: percent(0.0),
                    },
                    end: RangeBound::Named {
                        range: TimelineRange::Exit,
                        offset: percent(100.0),
                    },
                },
            ),
            (
                "10%",
                AnimationRange {
                    start: RangeBound::Overall(percent(10.0)),
                    end: RangeBound::Normal,
                },
            ),
        ];
        for (css, expected) in cases {
            assert_eq!(first_range(css), expected, "css: {css}");
        }
    }

    #[test]
    fn animation_range_shorthand_matches_remaining_spec_examples() {
        let cases = [
            (
                "10% 90%",
                AnimationRange {
                    start: RangeBound::Overall(percent(10.0)),
                    end: RangeBound::Overall(percent(90.0)),
                },
            ),
            (
                "entry 10% exit",
                AnimationRange {
                    start: RangeBound::Named {
                        range: TimelineRange::Entry,
                        offset: percent(10.0),
                    },
                    end: RangeBound::Named {
                        range: TimelineRange::Exit,
                        offset: percent(100.0),
                    },
                },
            ),
            (
                "10% exit 90%",
                AnimationRange {
                    start: RangeBound::Overall(percent(10.0)),
                    end: RangeBound::Named {
                        range: TimelineRange::Exit,
                        offset: percent(90.0),
                    },
                },
            ),
            (
                "entry 10% 90%",
                AnimationRange {
                    start: RangeBound::Named {
                        range: TimelineRange::Entry,
                        offset: percent(10.0),
                    },
                    end: RangeBound::Overall(percent(90.0)),
                },
            ),
        ];
        for (css, expected) in cases {
            assert_eq!(first_range(css), expected, "css: {css}");
        }

        let list = parse_animation_range(&values("entry, exit 25%")).unwrap_or_default();
        assert_eq!(list.len(), 2);
        assert_eq!(
            list[1].start,
            RangeBound::Named {
                range: TimelineRange::Exit,
                offset: percent(25.0),
            }
        );
    }

    #[test]
    fn animation_range_shorthand_rejects_leftover_tokens() {
        for css in [
            "entry 10% 20% 30%",
            "entry exit 10% 20%",
            "10% entry 20% normal",
        ] {
            assert_eq!(
                parse_animation_range(&values(css)),
                Err(TimelineParseError::InvalidSyntax),
                "css: {css}"
            );
        }
        assert_eq!(
            parse_animation_range(&values("")),
            Err(TimelineParseError::Empty)
        );
    }

    #[test]
    fn animation_range_resolves_against_view_geometry() {
        let map = TimelineRangeMap::view(500.0, 100.0, 600.0, (0.0, 0.0));
        let ctx = ValueContext::default();

        assert_pair(
            resolved_range(&first_range("entry"), &map, &ctx),
            (100.0, 200.0),
        );
        assert_pair(
            resolved_range(&first_range("entry 50% entry 100%"), &map, &ctx),
            (150.0, 200.0),
        );
        assert_pair(
            resolved_range(&first_range("25% 75%"), &map, &ctx),
            (250.0, 550.0),
        );
        assert_pair(
            resolved_range(&first_range("cover 10% cover 90%"), &map, &ctx),
            (160.0, 640.0),
        );
        assert_pair(
            resolved_range(&first_range("contain"), &map, &ctx),
            (200.0, 600.0),
        );
        assert_pair(
            resolved_range(&first_range("-10% 110%"), &map, &ctx),
            (40.0, 760.0),
        );
        assert_pair(
            resolved_range(
                &first_range("entry calc(50% + 10px) entry 100%"),
                &map,
                &ctx,
            ),
            (160.0, 200.0),
        );
    }

    #[test]
    fn animation_range_resolution_respects_timeline_activity_and_ranges() {
        let ctx = ValueContext::default();
        assert_eq!(
            first_range("entry").resolve(&TimelineRangeMap::scroll(4.0, 4.0), &ctx),
            None
        );

        let scroll_map = TimelineRangeMap::scroll(0.0, 800.0);
        assert_pair(
            resolved_range(&first_range("cover 10% cover 90%"), &scroll_map, &ctx),
            (80.0, 720.0),
        );
        assert_pair(
            resolved_range(&first_range("normal normal"), &scroll_map, &ctx),
            (0.0, 800.0),
        );
        assert_eq!(
            first_range("entry").resolve(&scroll_map, &ctx),
            None,
            "scroll timelines have no entry range"
        );
    }

    #[test]
    fn attachment_range_progress_normalizes_against_cover() {
        let map = TimelineRangeMap::view(500.0, 100.0, 600.0, (0.0, 0.0));
        let ctx = ValueContext::default();
        let resolved = first_range("25% 75%")
            .resolve(&map, &ctx)
            .unwrap_or(AttachmentRange {
                start: f64::NAN,
                end: f64::NAN,
            });
        let progress = resolved.progress(&map).unwrap_or((f64::NAN, f64::NAN));
        assert_pair(progress, (0.25, 0.75));

        let collapsed = AttachmentRange {
            start: 20.0,
            end: 40.0,
        };
        assert_eq!(
            collapsed.progress(&TimelineRangeMap::scroll(7.0, 7.0)),
            None
        );
    }

    #[test]
    fn timeline_scope_parses_keywords_and_name_lists() {
        assert_eq!(
            parse_timeline_scope(&values("none")),
            Ok(TimelineScope::None)
        );
        assert_eq!(parse_timeline_scope(&values("all")), Ok(TimelineScope::All));
        assert_eq!(
            parse_timeline_scope(&values("--a, --b")),
            Ok(TimelineScope::Names(vec![
                "--a".to_owned(),
                "--b".to_owned(),
            ]))
        );
        assert_eq!(
            parse_timeline_scope(&values("--a, plain")),
            Err(TimelineParseError::InvalidSyntax)
        );
        assert_eq!(
            parse_timeline_scope(&values("none, --a")),
            Err(TimelineParseError::InvalidSyntax)
        );
        assert_eq!(
            parse_timeline_scope(&values("")),
            Err(TimelineParseError::Empty)
        );
    }

    #[test]
    fn timeline_names_preserve_case_and_expose_names() {
        assert_eq!(
            TimelineName::parse(&values("--My-Timeline")),
            Ok(TimelineName::Named("--My-Timeline".to_owned()))
        );
        assert_eq!(TimelineName::None.as_name(), None);
        assert_eq!(TimelineName::Named("--a".to_owned()).as_name(), Some("--a"));
    }

    #[test]
    fn keyword_enums_round_trip_their_canonical_spellings() {
        for axis in [
            ScrollAxis::Block,
            ScrollAxis::Inline,
            ScrollAxis::X,
            ScrollAxis::Y,
        ] {
            assert_eq!(ScrollAxis::parse(&values(axis.as_str())), Ok(axis));
        }
        for scroller in [Scroller::Nearest, Scroller::Root, Scroller::SelfElement] {
            assert_eq!(
                Scroller::parse(&values(scroller.as_str())),
                Ok(scroller),
                "scroller: {}",
                scroller.as_str()
            );
        }
        for range in [
            TimelineRange::Cover,
            TimelineRange::Contain,
            TimelineRange::Entry,
            TimelineRange::Exit,
            TimelineRange::EntryCrossing,
            TimelineRange::ExitCrossing,
            TimelineRange::Scroll,
        ] {
            assert_eq!(TimelineRange::from_ident(range.as_str()), Some(range));
        }
        assert_eq!(
            Scroller::parse(&values("viewport")),
            Err(TimelineParseError::InvalidSyntax)
        );
    }

    #[test]
    fn first_timeline_helper_keeps_single_items() {
        assert_eq!(first_timeline("none"), AnimationTimeline::None);
        assert_eq!(
            first_timeline("--x"),
            AnimationTimeline::Named("--x".to_owned())
        );
    }
}
