//! Flow-relative box properties resolved onto their physical longhands.
//!
//! Spec: CSS Logical Properties and Values Level 1 §4 — the logical and physical longhands of
//! one logical property group share a computed value, and that value comes from the
//! declaration that wins the cascade, so declaration order decides conflicts between them.
//! CSS Writing Modes Level 4 §6.2 defines the flow-relative directions and §6.4 the
//! abstract-to-physical mappings; §7.2 maps the logical dimensions onto `width`/`height`.
//!
//! Only margins, paddings, insets, and sizes are modelled here. Border, corner-radius, and
//! scroll-margin/padding groups follow the same side mapping and can reuse [`Flow`].

use std::collections::BTreeMap;

use ae_css::parser::parse_component_values_str;

use crate::anchor::{Axis, Direction, PhysicalSide, WritingMode};
use crate::cascade::whitespace_groups;
use crate::computed::{ComputedStyle, PropertyValue, compute_value};
use crate::properties::validate_declaration_value;

/// Flow-relative axis of a box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LogicalAxis {
    /// Line-stacking direction (`block-size`).
    Block,
    /// Text-advance direction (`inline-size`).
    Inline,
}

/// Flow-relative edge of a box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LogicalEdge {
    /// `block-start`.
    BlockStart,
    /// `block-end`.
    BlockEnd,
    /// `inline-start`.
    InlineStart,
    /// `inline-end`.
    InlineEnd,
}

impl LogicalEdge {
    /// Axis this edge lies on.
    #[must_use]
    pub const fn axis(self) -> LogicalAxis {
        match self {
            Self::BlockStart | Self::BlockEnd => LogicalAxis::Block,
            Self::InlineStart | Self::InlineEnd => LogicalAxis::Inline,
        }
    }

    /// Whether this is the start edge of its axis.
    #[must_use]
    pub const fn is_start(self) -> bool {
        matches!(self, Self::BlockStart | Self::InlineStart)
    }
}

/// Which physical size longhand a logical size maps onto.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SizeBound {
    /// `inline-size`/`block-size`.
    Preferred,
    /// `min-inline-size`/`min-block-size`.
    Minimum,
    /// `max-inline-size`/`max-block-size`.
    Maximum,
}

/// The element's own computed flow direction, used to map logical to physical sides.
///
/// Spec: CSS Logical Properties and Values Level 1 §4 — a box's own computed
/// `writing-mode`/`direction` map its flow-relative properties. CSS Writing Modes Level 4
/// §6.2 and §6.4 define which physical side each flow direction starts on.
/// `text-orientation` does not affect the mapping of box sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Flow {
    /// Computed `writing-mode`.
    pub writing_mode: WritingMode,
    /// Computed `direction`.
    pub direction: Direction,
}

impl Flow {
    /// The initial flow: `horizontal-tb` with `direction: ltr`.
    #[must_use]
    pub const fn horizontal_tb() -> Self {
        Self {
            writing_mode: WritingMode::HorizontalTb,
            direction: Direction::Ltr,
        }
    }

    /// Creates a flow from its computed `writing-mode` and `direction`.
    #[must_use]
    pub const fn new(writing_mode: WritingMode, direction: Direction) -> Self {
        Self {
            writing_mode,
            direction,
        }
    }

    /// Reads computed `writing-mode`/`direction` from a style, defaulting to the initial
    /// values for absent or unrecognised keywords.
    #[must_use]
    pub fn from_style(style: &ComputedStyle) -> Self {
        let writing_mode = match style.get("writing-mode") {
            Some(PropertyValue::Keyword(keyword)) => WritingMode::parse_keyword(keyword),
            _ => None,
        }
        .unwrap_or(WritingMode::HorizontalTb);
        let direction = match style.get("direction") {
            Some(PropertyValue::Keyword(keyword)) => Direction::parse_keyword(keyword),
            _ => None,
        }
        .unwrap_or(Direction::Ltr);
        Self::new(writing_mode, direction)
    }

    /// Physical axis the block direction runs along.
    #[must_use]
    pub const fn block_axis(self) -> Axis {
        self.writing_mode.block_axis()
    }

    /// Physical axis the inline direction runs along.
    #[must_use]
    pub const fn inline_axis(self) -> Axis {
        self.writing_mode.inline_axis()
    }

    /// Physical side a logical edge resolves to in this flow.
    #[must_use]
    pub const fn physical_side(self, edge: LogicalEdge) -> PhysicalSide {
        match edge {
            LogicalEdge::BlockStart => self.writing_mode.block_start_side(),
            LogicalEdge::BlockEnd => self.writing_mode.block_start_side().opposite(),
            LogicalEdge::InlineStart => self.writing_mode.inline_start_side(self.direction),
            LogicalEdge::InlineEnd => self
                .writing_mode
                .inline_start_side(self.direction)
                .opposite(),
        }
    }
}

/// A flow-relative box longhand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LogicalLonghand {
    /// `margin-block-start`, `margin-block-end`, `margin-inline-start`, `margin-inline-end`.
    Margin(LogicalEdge),
    /// `padding-block-start`, `padding-block-end`, `padding-inline-start`,
    /// `padding-inline-end`.
    Padding(LogicalEdge),
    /// `inset-block-start`, `inset-block-end`, `inset-inline-start`, `inset-inline-end`.
    Inset(LogicalEdge),
    /// `inline-size`, `block-size`, `min-*`, and `max-*`.
    Size {
        /// Axis the size measures along.
        axis: LogicalAxis,
        /// Which size longhand is written.
        bound: SizeBound,
    },
}

impl LogicalLonghand {
    /// Parses a logical box longhand name, ASCII case-insensitively.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        let name = name.to_ascii_lowercase();
        Some(match name.as_str() {
            "margin-block-start" => Self::Margin(LogicalEdge::BlockStart),
            "margin-block-end" => Self::Margin(LogicalEdge::BlockEnd),
            "margin-inline-start" => Self::Margin(LogicalEdge::InlineStart),
            "margin-inline-end" => Self::Margin(LogicalEdge::InlineEnd),
            "padding-block-start" => Self::Padding(LogicalEdge::BlockStart),
            "padding-block-end" => Self::Padding(LogicalEdge::BlockEnd),
            "padding-inline-start" => Self::Padding(LogicalEdge::InlineStart),
            "padding-inline-end" => Self::Padding(LogicalEdge::InlineEnd),
            "inset-block-start" => Self::Inset(LogicalEdge::BlockStart),
            "inset-block-end" => Self::Inset(LogicalEdge::BlockEnd),
            "inset-inline-start" => Self::Inset(LogicalEdge::InlineStart),
            "inset-inline-end" => Self::Inset(LogicalEdge::InlineEnd),
            "inline-size" => Self::Size {
                axis: LogicalAxis::Inline,
                bound: SizeBound::Preferred,
            },
            "block-size" => Self::Size {
                axis: LogicalAxis::Block,
                bound: SizeBound::Preferred,
            },
            "min-inline-size" => Self::Size {
                axis: LogicalAxis::Inline,
                bound: SizeBound::Minimum,
            },
            "min-block-size" => Self::Size {
                axis: LogicalAxis::Block,
                bound: SizeBound::Minimum,
            },
            "max-inline-size" => Self::Size {
                axis: LogicalAxis::Inline,
                bound: SizeBound::Maximum,
            },
            "max-block-size" => Self::Size {
                axis: LogicalAxis::Block,
                bound: SizeBound::Maximum,
            },
            _ => return None,
        })
    }

    /// The CSS property name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Margin(edge) => match edge {
                LogicalEdge::BlockStart => "margin-block-start",
                LogicalEdge::BlockEnd => "margin-block-end",
                LogicalEdge::InlineStart => "margin-inline-start",
                LogicalEdge::InlineEnd => "margin-inline-end",
            },
            Self::Padding(edge) => match edge {
                LogicalEdge::BlockStart => "padding-block-start",
                LogicalEdge::BlockEnd => "padding-block-end",
                LogicalEdge::InlineStart => "padding-inline-start",
                LogicalEdge::InlineEnd => "padding-inline-end",
            },
            Self::Inset(edge) => match edge {
                LogicalEdge::BlockStart => "inset-block-start",
                LogicalEdge::BlockEnd => "inset-block-end",
                LogicalEdge::InlineStart => "inset-inline-start",
                LogicalEdge::InlineEnd => "inset-inline-end",
            },
            Self::Size { axis, bound } => match (axis, bound) {
                (LogicalAxis::Inline, SizeBound::Preferred) => "inline-size",
                (LogicalAxis::Block, SizeBound::Preferred) => "block-size",
                (LogicalAxis::Inline, SizeBound::Minimum) => "min-inline-size",
                (LogicalAxis::Block, SizeBound::Minimum) => "min-block-size",
                (LogicalAxis::Inline, SizeBound::Maximum) => "max-inline-size",
                (LogicalAxis::Block, SizeBound::Maximum) => "max-block-size",
            },
        }
    }

    /// The physical longhand this logical longhand shares its computed value with.
    ///
    /// Spec: CSS Writing Modes Level 4 §6.4 (side mapping) and §7.2 (the inline dimension is
    /// `width` in horizontal writing and `height` in vertical writing).
    #[must_use]
    pub const fn physical(self, flow: Flow) -> PhysicalLonghand {
        match self {
            Self::Margin(edge) => PhysicalLonghand::Margin(flow.physical_side(edge)),
            Self::Padding(edge) => PhysicalLonghand::Padding(flow.physical_side(edge)),
            Self::Inset(edge) => PhysicalLonghand::Inset(flow.physical_side(edge)),
            Self::Size { axis, bound } => PhysicalLonghand::Size {
                axis: match axis {
                    LogicalAxis::Block => flow.block_axis(),
                    LogicalAxis::Inline => flow.inline_axis(),
                },
                bound,
            },
        }
    }
}

/// A physical box longhand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PhysicalLonghand {
    /// `margin-top`, `margin-right`, `margin-bottom`, `margin-left`.
    Margin(PhysicalSide),
    /// `padding-top`, `padding-right`, `padding-bottom`, `padding-left`.
    Padding(PhysicalSide),
    /// `top`, `right`, `bottom`, `left`.
    Inset(PhysicalSide),
    /// `width`, `height`, and their `min-`/`max-` variants.
    Size {
        /// Physical axis the size measures along.
        axis: Axis,
        /// Which size longhand is written.
        bound: SizeBound,
    },
}

impl PhysicalLonghand {
    /// Parses a physical box longhand name, ASCII case-insensitively.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        let name = name.to_ascii_lowercase();
        Some(match name.as_str() {
            "margin-top" => Self::Margin(PhysicalSide::Top),
            "margin-right" => Self::Margin(PhysicalSide::Right),
            "margin-bottom" => Self::Margin(PhysicalSide::Bottom),
            "margin-left" => Self::Margin(PhysicalSide::Left),
            "padding-top" => Self::Padding(PhysicalSide::Top),
            "padding-right" => Self::Padding(PhysicalSide::Right),
            "padding-bottom" => Self::Padding(PhysicalSide::Bottom),
            "padding-left" => Self::Padding(PhysicalSide::Left),
            "top" => Self::Inset(PhysicalSide::Top),
            "right" => Self::Inset(PhysicalSide::Right),
            "bottom" => Self::Inset(PhysicalSide::Bottom),
            "left" => Self::Inset(PhysicalSide::Left),
            "width" => Self::size(Axis::Horizontal, SizeBound::Preferred),
            "height" => Self::size(Axis::Vertical, SizeBound::Preferred),
            "min-width" => Self::size(Axis::Horizontal, SizeBound::Minimum),
            "min-height" => Self::size(Axis::Vertical, SizeBound::Minimum),
            "max-width" => Self::size(Axis::Horizontal, SizeBound::Maximum),
            "max-height" => Self::size(Axis::Vertical, SizeBound::Maximum),
            _ => return None,
        })
    }

    const fn size(axis: Axis, bound: SizeBound) -> Self {
        Self::Size { axis, bound }
    }

    /// The CSS property name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Margin(side) => match side {
                PhysicalSide::Top => "margin-top",
                PhysicalSide::Right => "margin-right",
                PhysicalSide::Bottom => "margin-bottom",
                PhysicalSide::Left => "margin-left",
            },
            Self::Padding(side) => match side {
                PhysicalSide::Top => "padding-top",
                PhysicalSide::Right => "padding-right",
                PhysicalSide::Bottom => "padding-bottom",
                PhysicalSide::Left => "padding-left",
            },
            Self::Inset(side) => match side {
                PhysicalSide::Top => "top",
                PhysicalSide::Right => "right",
                PhysicalSide::Bottom => "bottom",
                PhysicalSide::Left => "left",
            },
            Self::Size { axis, bound } => match (axis, bound) {
                (Axis::Horizontal, SizeBound::Preferred) => "width",
                (Axis::Vertical, SizeBound::Preferred) => "height",
                (Axis::Horizontal, SizeBound::Minimum) => "min-width",
                (Axis::Vertical, SizeBound::Minimum) => "min-height",
                (Axis::Horizontal, SizeBound::Maximum) => "max-width",
                (Axis::Vertical, SizeBound::Maximum) => "max-height",
            },
        }
    }
}

/// Logical property group a shorthand writes into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoxGroup {
    Margin,
    Padding,
    Inset,
}

impl BoxGroup {
    const fn longhand(self, edge: LogicalEdge) -> LogicalLonghand {
        match self {
            Self::Margin => LogicalLonghand::Margin(edge),
            Self::Padding => LogicalLonghand::Padding(edge),
            Self::Inset => LogicalLonghand::Inset(edge),
        }
    }
}

/// A logical longhand or two-edge logical shorthand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogicalDeclaration {
    Longhand(LogicalLonghand),
    Shorthand { group: BoxGroup, axis: LogicalAxis },
}

fn parse_logical(name: &str) -> Option<LogicalDeclaration> {
    if let Some(longhand) = LogicalLonghand::parse(name) {
        return Some(LogicalDeclaration::Longhand(longhand));
    }
    let name = name.to_ascii_lowercase();
    let (group, axis) = match name.as_str() {
        "margin-block" => (BoxGroup::Margin, LogicalAxis::Block),
        "margin-inline" => (BoxGroup::Margin, LogicalAxis::Inline),
        "padding-block" => (BoxGroup::Padding, LogicalAxis::Block),
        "padding-inline" => (BoxGroup::Padding, LogicalAxis::Inline),
        "inset-block" => (BoxGroup::Inset, LogicalAxis::Block),
        "inset-inline" => (BoxGroup::Inset, LogicalAxis::Inline),
        _ => return None,
    };
    Some(LogicalDeclaration::Shorthand { group, axis })
}

fn axis_edges(axis: LogicalAxis) -> (LogicalEdge, LogicalEdge) {
    match axis {
        LogicalAxis::Block => (LogicalEdge::BlockStart, LogicalEdge::BlockEnd),
        LogicalAxis::Inline => (LogicalEdge::InlineStart, LogicalEdge::InlineEnd),
    }
}

/// Physical longhands a logical longhand or two-edge logical shorthand maps onto, in
/// start-then-end order.
///
/// Returns `None` for every property outside the margin, padding, inset, and size groups.
///
/// Spec: CSS Logical Properties and Values Level 1 §4.2–§4.4 — `margin-block`,
/// `margin-inline`, `padding-block`, `padding-inline`, `inset-block`, and `inset-inline` are
/// two-edge shorthands whose first value is the start edge.
#[must_use]
pub fn physical_longhands(name: &str, flow: Flow) -> Option<Vec<PhysicalLonghand>> {
    Some(match parse_logical(name)? {
        LogicalDeclaration::Longhand(logical) => vec![logical.physical(flow)],
        LogicalDeclaration::Shorthand { group, axis } => {
            let (start, end) = axis_edges(axis);
            vec![
                group.longhand(start).physical(flow),
                group.longhand(end).physical(flow),
            ]
        }
    })
}

/// Box declarations resolved into physical longhands.
///
/// Both names of each logical/physical pair answer with the shared computed value, matching
/// the CSSOM requirement that computed values agree for paired properties.
///
/// Spec: CSS Logical Properties and Values Level 1 §4.
#[derive(Debug, Clone, PartialEq)]
pub struct LogicalBoxStyle {
    flow: Flow,
    values: BTreeMap<String, PropertyValue>,
}

impl LogicalBoxStyle {
    /// Resolves box declarations given in cascade order.
    ///
    /// A declaration later in the sequence wins for the physical longhand it maps onto, so a
    /// logical declaration followed by its physical counterpart keeps the physical value and
    /// vice versa. A two-edge shorthand contributes its start component to the start edge and
    /// its end component to the end edge; a single component applies to both. A shorthand
    /// whose component is invalid for the physical longhand it maps onto is invalid at
    /// computed-value time and writes neither longhand. Declarations outside the margin,
    /// padding, inset, and size groups are ignored.
    ///
    /// Spec: CSS Logical Properties and Values Level 1 §4 (shared computed value), §4.2–§4.4
    /// (two-edge shorthands).
    #[must_use]
    pub fn new<'a>(
        declarations: impl IntoIterator<Item = (&'a str, &'a PropertyValue)>,
        flow: Flow,
    ) -> Self {
        let mut values = BTreeMap::new();
        for (name, value) in declarations {
            match parse_logical(name) {
                Some(LogicalDeclaration::Longhand(logical)) => {
                    values.insert(logical.physical(flow).name().to_owned(), value.clone());
                }
                Some(LogicalDeclaration::Shorthand { group, axis }) => {
                    let (start, end) = axis_edges(axis);
                    let start = group.longhand(start).physical(flow);
                    let end = group.longhand(end).physical(flow);
                    if let Some([first, second]) = pair_values(start, end, value) {
                        values.insert(start.name().to_owned(), first);
                        values.insert(end.name().to_owned(), second);
                    }
                }
                None => {
                    if let Some(physical) = PhysicalLonghand::parse(name) {
                        values.insert(physical.name().to_owned(), value.clone());
                    }
                }
            }
        }
        Self { flow, values }
    }

    /// The flow the declarations were resolved under.
    #[must_use]
    pub const fn flow(&self) -> Flow {
        self.flow
    }

    /// The shared computed value for a logical or physical box longhand.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&PropertyValue> {
        let physical = LogicalLonghand::parse(name)
            .map(|logical| logical.physical(self.flow))
            .or_else(|| PhysicalLonghand::parse(name))?;
        self.values.get(physical.name())
    }

    /// Number of physical longhands that were set.
    #[must_use]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Whether no physical longhand was set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Physical longhands in property-name order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &PropertyValue)> {
        self.values
            .iter()
            .map(|(name, value)| (name.as_str(), value))
    }
}

/// Splits a two-edge shorthand value into the start and end physical computed values.
///
/// The value is already `var()`-substituted, so its shape is final: one component applies to
/// both edges, two components map start then end. Each component must satisfy the grammar of
/// the physical longhand it lands on.
fn pair_values(
    start: PhysicalLonghand,
    end: PhysicalLonghand,
    value: &PropertyValue,
) -> Option<[PropertyValue; 2]> {
    match value {
        PropertyValue::Tokens(values) => {
            let groups = whitespace_groups(values);
            let (first, second) = match groups.as_slice() {
                [only] => (*only, *only),
                [first, second] => (*first, *second),
                _ => return None,
            };
            if !validate_declaration_value(start.name(), first)
                || !validate_declaration_value(end.name(), second)
            {
                return None;
            }
            Some([
                compute_value(start.name(), first),
                compute_value(end.name(), second),
            ])
        }
        PropertyValue::Keyword(keyword) => {
            let tokens = parse_component_values_str(keyword);
            if validate_declaration_value(start.name(), &tokens)
                && validate_declaration_value(end.name(), &tokens)
            {
                Some([value.clone(), value.clone()])
            } else {
                None
            }
        }
        // Typed values come from a longhand grammar that the shorthand shares.
        _ => Some([value.clone(), value.clone()]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(name: &str, css: &str) -> PropertyValue {
        compute_value(name, &parse_component_values_str(css))
    }

    fn ltr() -> Flow {
        Flow::new(WritingMode::HorizontalTb, Direction::Ltr)
    }

    fn rtl() -> Flow {
        Flow::new(WritingMode::HorizontalTb, Direction::Rtl)
    }

    fn vertical_rl() -> Flow {
        Flow::new(WritingMode::VerticalRl, Direction::Ltr)
    }

    fn vertical_lr() -> Flow {
        Flow::new(WritingMode::VerticalLr, Direction::Rtl)
    }

    fn physical(name: &str, flow: Flow) -> &'static str {
        LogicalLonghand::parse(name).map_or("<not a logical longhand>", |logical| {
            logical.physical(flow).name()
        })
    }

    #[test]
    fn horizontal_flow_maps_edges_through_direction() {
        assert_eq!(LogicalEdge::BlockStart.axis(), LogicalAxis::Block);
        assert_eq!(LogicalEdge::InlineEnd.axis(), LogicalAxis::Inline);
        assert!(LogicalEdge::BlockStart.is_start());
        assert!(!LogicalEdge::BlockEnd.is_start());
        assert_eq!(
            ltr().physical_side(LogicalEdge::BlockStart),
            PhysicalSide::Top
        );
        assert_eq!(
            ltr().physical_side(LogicalEdge::InlineStart),
            PhysicalSide::Left
        );
        assert_eq!(
            ltr().physical_side(LogicalEdge::InlineEnd),
            PhysicalSide::Right
        );
        assert_eq!(
            rtl().physical_side(LogicalEdge::BlockStart),
            PhysicalSide::Top
        );
        assert_eq!(
            rtl().physical_side(LogicalEdge::InlineStart),
            PhysicalSide::Right
        );
        assert_eq!(
            rtl().physical_side(LogicalEdge::InlineEnd),
            PhysicalSide::Left
        );
        assert!(!ltr().writing_mode.is_vertical());
        assert_eq!(ltr().block_axis(), Axis::Vertical);
        assert_eq!(ltr().inline_axis(), Axis::Horizontal);
    }

    #[test]
    fn longhands_map_under_horizontal_and_vertical_flows() {
        assert_eq!(physical("margin-inline-start", ltr()), "margin-left");
        assert_eq!(physical("margin-inline-start", rtl()), "margin-right");
        assert_eq!(physical("margin-block-start", ltr()), "margin-top");
        assert_eq!(physical("padding-block-end", ltr()), "padding-bottom");
        assert_eq!(physical("inset-inline-end", rtl()), "left");
        assert_eq!(physical("inline-size", ltr()), "width");
        assert_eq!(physical("block-size", ltr()), "height");
        assert_eq!(physical("min-inline-size", ltr()), "min-width");
        assert_eq!(physical("max-block-size", ltr()), "max-height");

        // Vertical writing modes swap the axes: inline runs down the physical Y axis.
        assert_eq!(physical("inline-size", vertical_rl()), "height");
        assert_eq!(physical("block-size", vertical_rl()), "width");
        assert_eq!(
            physical("margin-block-start", vertical_rl()),
            "margin-right"
        );
        assert_eq!(physical("margin-inline-start", vertical_rl()), "margin-top");
        assert_eq!(
            physical("padding-inline-end", vertical_rl()),
            "padding-bottom"
        );
        assert_eq!(physical("inset-block-end", vertical_rl()), "left");
        assert_eq!(physical("inset-inline-end", vertical_rl()), "bottom");
        assert_eq!(physical("margin-block-start", vertical_lr()), "margin-left");
        assert_eq!(physical("margin-inline-end", vertical_lr()), "margin-top");
        assert_eq!(physical("min-inline-size", vertical_lr()), "min-height");
        assert_eq!(physical("max-block-size", vertical_lr()), "max-width");
    }

    #[test]
    fn logical_names_round_trip() {
        for name in [
            "margin-block-start",
            "margin-inline-end",
            "padding-block-end",
            "padding-inline-start",
            "inset-block-start",
            "inset-inline-end",
            "inline-size",
            "block-size",
            "min-inline-size",
            "min-block-size",
            "max-inline-size",
            "max-block-size",
        ] {
            assert_eq!(
                LogicalLonghand::parse(name).map(LogicalLonghand::name),
                Some(name)
            );
        }
        for name in [
            "margin-top",
            "margin-right",
            "margin-bottom",
            "margin-left",
            "padding-top",
            "right",
            "left",
            "width",
            "height",
            "min-width",
            "max-height",
        ] {
            assert_eq!(
                PhysicalLonghand::parse(name).map(PhysicalLonghand::name),
                Some(name)
            );
        }
        assert_eq!(LogicalLonghand::parse("margin-top"), None);
        assert_eq!(PhysicalLonghand::parse("margin-inline-start"), None);
        assert_eq!(physical_longhands("color", ltr()), None);
    }

    #[test]
    fn shorthands_map_start_then_end() {
        let names = |name: &str, flow: Flow| -> Vec<&'static str> {
            physical_longhands(name, flow)
                .unwrap_or_default()
                .into_iter()
                .map(PhysicalLonghand::name)
                .collect()
        };
        assert_eq!(
            names("margin-inline", ltr()),
            ["margin-left", "margin-right"]
        );
        assert_eq!(
            names("margin-inline", rtl()),
            ["margin-right", "margin-left"]
        );
        assert_eq!(
            names("padding-block", vertical_rl()),
            ["padding-right", "padding-left"]
        );
        assert_eq!(names("inset-block", vertical_rl()), ["right", "left"]);
        assert_eq!(names("inset-inline", vertical_lr()), ["bottom", "top"]);
    }

    #[test]
    fn paired_properties_share_the_cascade_winner() {
        // Spec: CSS Logical Properties Level 1 §4 — the example is reproduced verbatim.
        let first = value("margin-inline-start", "1px");
        let second = value("margin-left", "2px");
        let third = value("margin-inline-end", "3px");
        let declarations = [
            ("margin-inline-start", &first),
            ("margin-left", &second),
            ("margin-inline-end", &third),
        ];

        let style = LogicalBoxStyle::new(declarations, ltr());
        assert_eq!(style.get("margin-left"), Some(&second));
        assert_eq!(style.get("margin-inline-start"), Some(&second));
        assert_eq!(style.get("margin-right"), Some(&third));
        assert_eq!(style.get("margin-inline-end"), Some(&third));

        let style = LogicalBoxStyle::new(declarations, rtl());
        assert_eq!(style.get("margin-left"), Some(&third));
        assert_eq!(style.get("margin-inline-end"), Some(&third));
        assert_eq!(style.get("margin-right"), Some(&first));
        assert_eq!(style.get("margin-inline-start"), Some(&first));
    }

    #[test]
    fn shorthands_expand_and_replicate_single_components() {
        let pair = value("margin-inline", "10px 20px");
        let style = LogicalBoxStyle::new([("margin-inline", &pair)], ltr());
        assert_eq!(
            style.get("margin-left"),
            Some(&value("margin-left", "10px"))
        );
        assert_eq!(
            style.get("margin-right"),
            Some(&value("margin-right", "20px"))
        );
        // The logical shorthand itself has no single computed value.
        assert_eq!(style.get("margin-inline"), None);

        let style = LogicalBoxStyle::new([("margin-inline", &pair)], rtl());
        assert_eq!(
            style.get("margin-right"),
            Some(&value("margin-right", "10px"))
        );
        assert_eq!(
            style.get("margin-left"),
            Some(&value("margin-left", "20px"))
        );

        let single = value("padding-block", "5px");
        let style = LogicalBoxStyle::new([("padding-block", &single)], ltr());
        assert_eq!(style.get("padding-top"), Some(&value("padding-top", "5px")));
        assert_eq!(
            style.get("padding-bottom"),
            Some(&value("padding-bottom", "5px"))
        );

        let block = value("inset-block", "1px 2px");
        let style = LogicalBoxStyle::new([("inset-block", &block)], vertical_rl());
        assert_eq!(style.get("right"), Some(&value("top", "1px")));
        assert_eq!(style.get("left"), Some(&value("top", "2px")));
    }

    #[test]
    fn invalid_shorthand_components_write_no_longhand() {
        let overlong = value("margin-inline", "1px 2px 3px");
        assert!(LogicalBoxStyle::new([("margin-inline", &overlong)], ltr()).is_empty());

        let corrupted = value("margin-inline", "1px nonsense");
        assert!(LogicalBoxStyle::new([("margin-inline", &corrupted)], ltr()).is_empty());

        // `padding` does not accept `auto`; `inset` does.
        let auto = value("padding-inline", "auto");
        assert!(LogicalBoxStyle::new([("padding-inline", &auto)], ltr()).is_empty());
        let style = LogicalBoxStyle::new([("inset-inline", &auto)], ltr());
        assert_eq!(style.get("left"), Some(&auto));
        assert_eq!(style.get("right"), Some(&auto));
    }

    #[test]
    fn non_box_declarations_are_ignored() {
        let color = value("color", "red");
        let style = LogicalBoxStyle::new([("color", &color)], ltr());
        assert!(style.is_empty());
        assert_eq!(style.len(), 0);
        assert_eq!(style.get("color"), None);
        assert_eq!(style.get("margin-left"), None);
        assert_eq!(style.flow(), ltr());
        assert_eq!(style.iter().count(), 0);
    }

    #[test]
    fn flow_is_read_from_computed_style() {
        let mut style = ComputedStyle::default();
        assert_eq!(Flow::from_style(&style), Flow::horizontal_tb());
        style.properties.insert(
            "writing-mode".to_owned(),
            value("writing-mode", "vertical-rl"),
        );
        style
            .properties
            .insert("direction".to_owned(), value("direction", "rtl"));
        assert_eq!(
            Flow::from_style(&style),
            Flow::new(WritingMode::VerticalRl, Direction::Rtl)
        );
        // Unrecognised keywords fall back to the initial flow.
        style.properties.insert(
            "writing-mode".to_owned(),
            PropertyValue::Keyword("bogus".to_owned()),
        );
        assert_eq!(
            Flow::from_style(&style),
            Flow::new(WritingMode::HorizontalTb, Direction::Rtl)
        );
    }
}
