//! Container query evaluation: size, style, and scroll-state queries.
//!
//! Spec: W3C CSS Conditional Rules Level 5 §5.1 (`container-type`), §5.4 (query container
//! selection), §6.2 (style container features), and §6.3 (scroll-state container features).
//! A size feature is false until layout has recorded the query container's content box; a
//! style or scroll-state query needs the embedder to supply the container's computed style
//! or post-layout scroll state (see [`QueryContainerProvider`]).

use std::sync::Arc;

use ae_css::conditional::{ContainerCondition, ContainerQuery};
use ae_css::media::{MediaEnvironment, MediaFeature, evaluate_media_feature};
use ae_css::parser::{BlockKind, ComponentValue, trim_whitespace_slice};
use ae_css::tokenizer::Token;

use crate::computed::{ComputedStyle, PropertyValue, style_query_matches};
use crate::element::Element;

/// Content box of a size query container, measured by layout.
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerBox {
    /// Case-sensitive `container-name` identifiers.
    pub names: Vec<String>,
    /// Content-box inline size in CSS pixels (`width` in `horizontal-tb`).
    pub inline_size: f64,
    /// Content-box block size. `None` for `container-type: inline-size`, where
    /// block-axis features stay unknown.
    pub block_size: Option<f64>,
}

/// Query types an element is established as a container for.
///
/// Spec: CSS Conditional Rules Level 5 §5.1. `container-type: normal` makes every element a
/// style query container, so style queries only need a computed style, not a flag here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct ContainerCapabilities {
    /// `container-type: inline-size` or `size`: eligible for inline-axis size features.
    pub size_inline: bool,
    /// `container-type: size`: eligible for block-axis size features.
    pub size_block: bool,
    /// `container-type: scroll-state`: eligible for scroll-state features.
    pub scroll_state: bool,
    /// The element is a scroll container on its horizontal axis, so it is a query container
    /// for `scrollable` features that resolve to that axis.
    pub scroll_x: bool,
    /// The element is a scroll container on its vertical axis.
    pub scroll_y: bool,
}

impl ContainerCapabilities {
    const fn scrolls(self, axis: PhysicalAxis) -> bool {
        match axis {
            PhysicalAxis::X => self.scroll_x,
            PhysicalAxis::Y => self.scroll_y,
        }
    }
}

/// Post-layout physical scroll state of one scroll-state query container.
///
/// Spec: CSS Conditional Rules Level 5 §6.3.2–§6.3.4. Every flag is a physical measurement;
/// logical feature values are mapped through the container's `writing-mode`/`direction`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct ScrollState {
    /// `scrollable`: scrollable overflow past the top edge.
    pub scrollable_top: bool,
    /// `scrollable`: scrollable overflow past the right edge.
    pub scrollable_right: bool,
    /// `scrollable`: scrollable overflow past the bottom edge.
    pub scrollable_bottom: bool,
    /// `scrollable`: scrollable overflow past the left edge.
    pub scrollable_left: bool,
    /// `stuck`: the sticky box is shifted to stay inside the top edge.
    pub stuck_top: bool,
    /// `stuck`: shifted to stay inside the right edge.
    pub stuck_right: bool,
    /// `stuck`: shifted to stay inside the bottom edge.
    pub stuck_bottom: bool,
    /// `stuck`: shifted to stay inside the left edge.
    pub stuck_left: bool,
    /// `snapped`: a snap target on the horizontal axis.
    pub snapped_x: bool,
    /// `snapped`: a snap target on the vertical axis.
    pub snapped_y: bool,
}

impl ScrollState {
    const fn scrollable(self, edge: PhysicalEdge) -> bool {
        match edge {
            PhysicalEdge::Top => self.scrollable_top,
            PhysicalEdge::Right => self.scrollable_right,
            PhysicalEdge::Bottom => self.scrollable_bottom,
            PhysicalEdge::Left => self.scrollable_left,
        }
    }

    const fn any_scrollable(self) -> bool {
        self.scrollable_top
            || self.scrollable_right
            || self.scrollable_bottom
            || self.scrollable_left
    }

    const fn scrollable_on(self, axis: PhysicalAxis) -> bool {
        match axis {
            PhysicalAxis::X => self.scrollable_left || self.scrollable_right,
            PhysicalAxis::Y => self.scrollable_top || self.scrollable_bottom,
        }
    }

    const fn stuck(self, edge: PhysicalEdge) -> bool {
        match edge {
            PhysicalEdge::Top => self.stuck_top,
            PhysicalEdge::Right => self.stuck_right,
            PhysicalEdge::Bottom => self.stuck_bottom,
            PhysicalEdge::Left => self.stuck_left,
        }
    }

    const fn any_stuck(self) -> bool {
        self.stuck_top || self.stuck_right || self.stuck_bottom || self.stuck_left
    }

    const fn snapped_on(self, axis: PhysicalAxis) -> bool {
        match axis {
            PhysicalAxis::X => self.snapped_x,
            PhysicalAxis::Y => self.snapped_y,
        }
    }
}

/// Recorded state of one ancestor query container.
///
/// The style engine cannot read computed style, container names, or scroll state through
/// [`Element`], so an embedder that has them supplies a [`QueryContainerProvider`] returning
/// these snapshots. `names` is authoritative for matching; `size` keeps the geometry the
/// same provider handed to layout.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct QueryContainerSnapshot {
    /// Case-sensitive `container-name` identifiers.
    pub names: Vec<String>,
    /// Query types this element is established as a container for.
    pub capabilities: ContainerCapabilities,
    /// Laid-out content box when this is a size query container.
    pub size: Option<ContainerBox>,
    /// Computed style of the container element when style queries can be answered.
    pub style: Option<Arc<ComputedStyle>>,
    /// Snapshot of scroll state for a `container-type: scroll-state` element.
    pub scroll: Option<ScrollState>,
}

impl QueryContainerSnapshot {
    /// Snapshot for a size query container recorded by layout.
    #[must_use]
    pub fn from_size_box(size: ContainerBox) -> Self {
        Self {
            names: size.names.clone(),
            capabilities: ContainerCapabilities {
                size_inline: true,
                size_block: size.block_size.is_some(),
                ..ContainerCapabilities::default()
            },
            size: Some(size),
            style: None,
            scroll: None,
        }
    }

    /// Snapshot for a style query container (`container-type: normal`).
    #[must_use]
    pub fn from_computed_style(style: Arc<ComputedStyle>) -> Self {
        Self {
            style: Some(style),
            ..Self::default()
        }
    }
}

/// Supplies the recorded state of ancestor query containers.
///
/// Spec: CSS Conditional Rules Level 5 §5.4 — the query container is the nearest ancestor
/// that matches the query name (when given) and is established as a container for every
/// feature in the query. The default implementation exposes only the size boxes layout
/// records on [`Element`], so style and scroll-state queries stay unresolved until an
/// embedder supplies them.
pub trait QueryContainerProvider<E: Element> {
    /// Snapshot for `element`, or `None` when it is not a query container.
    fn query_container(&self, element: &E) -> Option<QueryContainerSnapshot> {
        element
            .query_container_box()
            .map(QueryContainerSnapshot::from_size_box)
    }
}

/// Provider backed only by the size boxes recorded on [`Element`].
#[derive(Debug, Clone, Copy, Default)]
pub struct ElementQueryContainers;

impl<E: Element> QueryContainerProvider<E> for ElementQueryContainers {}

/// Whether `query` matches an ancestor query container of `element`.
///
/// This is the layout-recorded size view of a tree without a style resolver. No
/// computed style or scroll state is reachable through [`Element`], so style and
/// scroll-state features stay false. Use [`query_matches_with`] with a
/// [`QueryContainerProvider`] that has those values.
#[must_use]
pub fn query_matches(element: &impl Element, query: &ContainerQuery) -> bool {
    query_matches_with(element, query, &ElementQueryContainers)
}

/// Whether `query` matches an ancestor query container of `element`, using `provider`.
///
/// Spec: CSS Conditional Rules Level 5 §5.4. The first ancestor that matches the query name
/// and is established as a valid container for *all* features in the condition wins; that
/// single container is then evaluated. Unknown or unsupported features make the query false
/// because no container is selected.
#[must_use]
pub fn query_matches_with<E: Element, P: QueryContainerProvider<E>>(
    element: &E,
    query: &ContainerQuery,
    provider: &P,
) -> bool {
    matches_from(element.query_container_parent(), query, provider)
}

fn matches_from<E: Element>(
    mut ancestor: Option<E>,
    query: &ContainerQuery,
    provider: &impl QueryContainerProvider<E>,
) -> bool {
    while let Some(current) = ancestor {
        if let Some(snapshot) = provider.query_container(&current) {
            let name_ok = query
                .name
                .as_ref()
                .is_none_or(|name| snapshot.names.iter().any(|candidate| candidate == name));
            if name_ok && container_is_eligible(&query.condition, &snapshot) {
                return condition_matches(&query.condition, &snapshot);
            }
        }
        ancestor = current.query_container_parent();
    }
    false
}

/// Spec: CSS Conditional Rules 5 §5.4. Resolve styles and geometry from the
/// same ancestor. Pseudo-elements start at their originating element.
pub(crate) struct ResolvedContainers<'a, E> {
    pub(crate) lookup: &'a dyn Fn(&E) -> Option<Arc<ComputedStyle>>,
    pub(crate) originating: Option<(&'a E, &'a Arc<ComputedStyle>)>,
}

impl<E: Element> ResolvedContainers<'_, E> {
    pub(crate) fn matches(&self, element: &E, query: &ContainerQuery) -> bool {
        let first = self
            .originating
            .map(|(origin, _)| origin.clone())
            .or_else(|| element.query_container_parent());
        matches_from(first, query, self)
    }
}

impl<E: Element> QueryContainerProvider<E> for ResolvedContainers<'_, E> {
    fn query_container(&self, element: &E) -> Option<QueryContainerSnapshot> {
        let style = self
            .originating
            .filter(|(origin, _)| *origin == element)
            .map(|(_, style)| Arc::clone(style))
            .or_else(|| (self.lookup)(element));
        let size = element.query_container_box();
        if style.is_none() && size.is_none() {
            return None;
        }
        let mut snapshot = size
            .map(QueryContainerSnapshot::from_size_box)
            .unwrap_or_default();
        if let Some(value) = style.as_ref().and_then(|style| style.get("container-name")) {
            snapshot.names = match value {
                PropertyValue::Keyword(name) if name != "none" => vec![name.clone()],
                PropertyValue::Tokens(values) => values
                    .iter()
                    .filter_map(|value| match value {
                        ComponentValue::PreservedToken(Token::Ident(name)) => Some(name.clone()),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            };
        }
        snapshot.style = style;
        Some(snapshot)
    }
}

/// Whether `snapshot` is established as a query container for every feature in `condition`.
///
/// Spec: CSS Conditional Rules Level 5 §5.4 — a container must be valid for all features,
/// including features inside negations and OR branches. An unknown feature selects nothing.
fn container_is_eligible(
    condition: &ContainerCondition,
    snapshot: &QueryContainerSnapshot,
) -> bool {
    match condition {
        ContainerCondition::Not(inner) => container_is_eligible(inner, snapshot),
        ContainerCondition::And(parts) | ContainerCondition::Or(parts) => parts
            .iter()
            .all(|part| container_is_eligible(part, snapshot)),
        ContainerCondition::Size(feature) => size_feature_is_eligible(feature, snapshot),
        ContainerCondition::Style(_) => snapshot.style.is_some(),
        ContainerCondition::ScrollState(values) => {
            snapshot.capabilities.scroll_state
                && snapshot.scroll.is_some()
                && scroll_state_query(values).is_some_and(|query| {
                    query.containers_eligible(snapshot.capabilities, snapshot.writing_mode())
                })
        }
        ContainerCondition::GeneralEnclosed => false,
    }
}

fn condition_matches(condition: &ContainerCondition, snapshot: &QueryContainerSnapshot) -> bool {
    match condition {
        ContainerCondition::Not(inner) => !condition_matches(inner, snapshot),
        ContainerCondition::And(parts) => {
            parts.iter().all(|part| condition_matches(part, snapshot))
        }
        ContainerCondition::Or(parts) => parts.iter().any(|part| condition_matches(part, snapshot)),
        ContainerCondition::Size(feature) => snapshot
            .size
            .as_ref()
            .is_some_and(|size| size_feature_matches(feature, size)),
        ContainerCondition::Style(query) => snapshot
            .style
            .as_deref()
            .is_some_and(|style| style_query_matches(style, query)),
        ContainerCondition::ScrollState(values) => {
            match (scroll_state_query(values), snapshot.scroll) {
                (Some(query), Some(scroll)) => {
                    query.matches(scroll, snapshot.writing_mode(), snapshot.direction())
                }
                _ => false,
            }
        }
        ContainerCondition::GeneralEnclosed => false,
    }
}

/// Physical axis a size feature queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SizeAxis {
    Inline,
    Block,
}

/// Size feature to axis mapping; `None` for features a container does not define.
///
/// Spec: CSS Conditional Rules Level 5 §6.1 — `width`/`inline-size` are inline-axis
/// features, `height`/`block-size` are block-axis, and `aspect-ratio`/`orientation` need
/// both axes (so they require `container-type: size`).
fn size_feature_axis(feature: &MediaFeature) -> Option<SizeAxis> {
    let name = feature_name(feature);
    let (_, base) = split_prefix(name);
    match base {
        "width" | "inline-size" => Some(SizeAxis::Inline),
        "height" | "block-size" | "aspect-ratio" | "orientation" => Some(SizeAxis::Block),
        _ => None,
    }
}

fn size_feature_is_eligible(feature: &MediaFeature, snapshot: &QueryContainerSnapshot) -> bool {
    let capabilities = snapshot.capabilities;
    snapshot.size.is_some()
        && match size_feature_axis(feature) {
            Some(SizeAxis::Inline) => capabilities.size_inline,
            Some(SizeAxis::Block) => capabilities.size_block,
            None => false,
        }
}

fn size_feature_matches(feature: &MediaFeature, size: &ContainerBox) -> bool {
    let name = feature_name(feature);
    let (prefix, base) = split_prefix(name);
    if block_axis(base) && size.block_size.is_none() {
        return false;
    }
    let mapped = match base {
        "inline-size" => "width",
        "block-size" => "height",
        other => other,
    };
    let feature = rename(feature, format!("{prefix}{mapped}"));
    let env = MediaEnvironment {
        width: size.inline_size,
        height: size.block_size.unwrap_or(0.0),
        ..MediaEnvironment::default()
    };
    evaluate_media_feature(&feature, &env).to_bool()
}

fn block_axis(base: &str) -> bool {
    matches!(
        base,
        "height" | "block-size" | "aspect-ratio" | "orientation"
    )
}

fn split_prefix(name: &str) -> (&str, &str) {
    if let Some(base) = name.strip_prefix("min-") {
        ("min-", base)
    } else if let Some(base) = name.strip_prefix("max-") {
        ("max-", base)
    } else {
        ("", name)
    }
}

fn feature_name(feature: &MediaFeature) -> &str {
    match feature {
        MediaFeature::Boolean { name }
        | MediaFeature::Plain { name, .. }
        | MediaFeature::Range { name, .. } => name,
    }
}

fn rename(feature: &MediaFeature, name: String) -> MediaFeature {
    match feature {
        MediaFeature::Boolean { .. } => MediaFeature::Boolean { name },
        MediaFeature::Plain { value, .. } => MediaFeature::Plain {
            name,
            value: value.clone(),
        },
        MediaFeature::Range {
            value_before,
            comparison,
            value_after,
            second,
            ..
        } => MediaFeature::Range {
            name,
            value_before: value_before.clone(),
            comparison: *comparison,
            value_after: value_after.clone(),
            second: second.clone(),
        },
    }
}

impl QueryContainerSnapshot {
    fn writing_mode(&self) -> WritingMode {
        match self
            .style
            .as_deref()
            .and_then(|style| style.get("writing-mode"))
        {
            Some(PropertyValue::Keyword(keyword)) => match keyword.as_str() {
                "vertical-rl" => WritingMode::VerticalRl,
                "vertical-lr" => WritingMode::VerticalLr,
                "sideways-rl" => WritingMode::SidewaysRl,
                "sideways-lr" => WritingMode::SidewaysLr,
                _ => WritingMode::HorizontalTb,
            },
            _ => WritingMode::HorizontalTb,
        }
    }

    fn direction(&self) -> Direction {
        match self
            .style
            .as_deref()
            .and_then(|style| style.get("direction"))
        {
            Some(PropertyValue::Keyword(keyword)) if keyword == "rtl" => Direction::Rtl,
            _ => Direction::Ltr,
        }
    }
}

/// Physical edge of a box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PhysicalEdge {
    Top,
    Right,
    Bottom,
    Left,
}

/// Physical axis of a box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PhysicalAxis {
    X,
    Y,
}

/// Logical edge used by scroll-state feature values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogicalEdge {
    BlockStart,
    InlineStart,
    BlockEnd,
    InlineEnd,
}

/// Logical axis used by `snapped`/`scrollable` axis values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogicalAxis {
    Block,
    Inline,
}

/// Writing mode of the query container (CSS Writing Modes 4 §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WritingMode {
    HorizontalTb,
    VerticalRl,
    VerticalLr,
    SidewaysRl,
    SidewaysLr,
}

impl WritingMode {
    const fn is_horizontal(self) -> bool {
        matches!(self, Self::HorizontalTb)
    }
}

/// Inline base direction of the query container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Ltr,
    Rtl,
}

const fn edge_axis(edge: PhysicalEdge) -> PhysicalAxis {
    match edge {
        PhysicalEdge::Top | PhysicalEdge::Bottom => PhysicalAxis::Y,
        PhysicalEdge::Right | PhysicalEdge::Left => PhysicalAxis::X,
    }
}

const fn logical_axis(axis: LogicalAxis, writing_mode: WritingMode) -> PhysicalAxis {
    match (axis, writing_mode.is_horizontal()) {
        (LogicalAxis::Block, true) | (LogicalAxis::Inline, false) => PhysicalAxis::Y,
        (LogicalAxis::Block, false) | (LogicalAxis::Inline, true) => PhysicalAxis::X,
    }
}

const fn block_start(writing_mode: WritingMode) -> PhysicalEdge {
    match writing_mode {
        WritingMode::HorizontalTb => PhysicalEdge::Top,
        WritingMode::VerticalRl | WritingMode::SidewaysRl => PhysicalEdge::Right,
        WritingMode::VerticalLr | WritingMode::SidewaysLr => PhysicalEdge::Left,
    }
}

const fn block_end(writing_mode: WritingMode) -> PhysicalEdge {
    match writing_mode {
        WritingMode::HorizontalTb => PhysicalEdge::Bottom,
        WritingMode::VerticalRl | WritingMode::SidewaysRl => PhysicalEdge::Left,
        WritingMode::VerticalLr | WritingMode::SidewaysLr => PhysicalEdge::Right,
    }
}

/// Spec: CSS Writing Modes 4 §6.4 (abstract-to-physical mappings).
const fn inline_start(writing_mode: WritingMode, direction: Direction) -> PhysicalEdge {
    match (writing_mode, direction) {
        (WritingMode::HorizontalTb, Direction::Ltr) => PhysicalEdge::Left,
        (WritingMode::HorizontalTb, Direction::Rtl) => PhysicalEdge::Right,
        (
            WritingMode::VerticalRl | WritingMode::VerticalLr | WritingMode::SidewaysRl,
            Direction::Ltr,
        )
        | (WritingMode::SidewaysLr, Direction::Rtl) => PhysicalEdge::Top,
        (
            WritingMode::VerticalRl | WritingMode::VerticalLr | WritingMode::SidewaysRl,
            Direction::Rtl,
        )
        | (WritingMode::SidewaysLr, Direction::Ltr) => PhysicalEdge::Bottom,
    }
}

/// Spec: CSS Writing Modes 4 §6.4 (abstract-to-physical mappings).
const fn inline_end(writing_mode: WritingMode, direction: Direction) -> PhysicalEdge {
    match (writing_mode, direction) {
        (WritingMode::HorizontalTb, Direction::Ltr) => PhysicalEdge::Right,
        (WritingMode::HorizontalTb, Direction::Rtl) => PhysicalEdge::Left,
        (
            WritingMode::VerticalRl | WritingMode::VerticalLr | WritingMode::SidewaysRl,
            Direction::Ltr,
        )
        | (WritingMode::SidewaysLr, Direction::Rtl) => PhysicalEdge::Bottom,
        (
            WritingMode::VerticalRl | WritingMode::VerticalLr | WritingMode::SidewaysRl,
            Direction::Rtl,
        )
        | (WritingMode::SidewaysLr, Direction::Ltr) => PhysicalEdge::Top,
    }
}

fn logical_edge(
    edge: LogicalEdge,
    writing_mode: WritingMode,
    direction: Direction,
) -> PhysicalEdge {
    match edge {
        LogicalEdge::BlockStart => block_start(writing_mode),
        LogicalEdge::BlockEnd => block_end(writing_mode),
        LogicalEdge::InlineStart => inline_start(writing_mode, direction),
        LogicalEdge::InlineEnd => inline_end(writing_mode, direction),
    }
}

/// Value of a `stuck` feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StuckValue {
    None,
    Any,
    Edge(PhysicalEdge),
    Logical(LogicalEdge),
}

/// Value of a `snapped` feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SnappedValue {
    None,
    Any,
    X,
    Y,
    Block,
    Inline,
    Both,
}

/// Value of a `scrollable` feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScrollableValue {
    None,
    Any,
    Edge(PhysicalEdge),
    Logical(LogicalEdge),
    X,
    Y,
    Block,
    Inline,
}

/// One `<scroll-state-feature>`.
///
/// Spec: CSS Conditional Rules Level 5 §6.3.2–§6.3.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScrollStateFeature {
    Stuck(StuckValue),
    Snapped(SnappedValue),
    Scrollable(ScrollableValue),
    Unknown,
}

/// Boolean combination of scroll-state features.
///
/// Spec: CSS Conditional Rules Level 5 §5.4 (`<scroll-state-query>`).
#[derive(Debug, Clone, PartialEq)]
enum ScrollStateQuery {
    Not(Box<Self>),
    And(Vec<Self>),
    Or(Vec<Self>),
    Feature(ScrollStateFeature),
}

impl ScrollStateQuery {
    /// Whether `snapshot` is a valid scroll-state container for every feature.
    fn containers_eligible(
        &self,
        capabilities: ContainerCapabilities,
        writing_mode: WritingMode,
    ) -> bool {
        match self {
            Self::Not(inner) => inner.containers_eligible(capabilities, writing_mode),
            Self::And(parts) | Self::Or(parts) => parts
                .iter()
                .all(|part| part.containers_eligible(capabilities, writing_mode)),
            Self::Feature(feature) => feature.containers_eligible(capabilities, writing_mode),
        }
    }

    fn matches(&self, state: ScrollState, writing_mode: WritingMode, direction: Direction) -> bool {
        match self {
            Self::Not(inner) => !inner.matches(state, writing_mode, direction),
            Self::And(parts) => parts
                .iter()
                .all(|part| part.matches(state, writing_mode, direction)),
            Self::Or(parts) => parts
                .iter()
                .any(|part| part.matches(state, writing_mode, direction)),
            Self::Feature(feature) => feature.matches(state, writing_mode, direction),
        }
    }
}

impl ScrollStateFeature {
    fn containers_eligible(
        self,
        capabilities: ContainerCapabilities,
        writing_mode: WritingMode,
    ) -> bool {
        match self {
            Self::Stuck(_) | Self::Snapped(_) => true,
            Self::Scrollable(value) => match value {
                ScrollableValue::None | ScrollableValue::Any => true,
                ScrollableValue::Edge(edge) => capabilities.scrolls(edge_axis(edge)),
                ScrollableValue::Logical(edge) => {
                    capabilities.scrolls(logical_edge_axis(edge, writing_mode))
                }
                ScrollableValue::X => capabilities.scroll_x,
                ScrollableValue::Y => capabilities.scroll_y,
                ScrollableValue::Block => {
                    capabilities.scrolls(logical_axis(LogicalAxis::Block, writing_mode))
                }
                ScrollableValue::Inline => {
                    capabilities.scrolls(logical_axis(LogicalAxis::Inline, writing_mode))
                }
            },
            Self::Unknown => false,
        }
    }

    fn matches(self, state: ScrollState, writing_mode: WritingMode, direction: Direction) -> bool {
        match self {
            Self::Stuck(value) => match value {
                StuckValue::None => !state.any_stuck(),
                StuckValue::Any => state.any_stuck(),
                StuckValue::Edge(edge) => state.stuck(edge),
                StuckValue::Logical(edge) => {
                    state.stuck(logical_edge(edge, writing_mode, direction))
                }
            },
            Self::Snapped(value) => match value {
                SnappedValue::None => !state.snapped_x && !state.snapped_y,
                SnappedValue::Any => state.snapped_x || state.snapped_y,
                SnappedValue::X => state.snapped_x,
                SnappedValue::Y => state.snapped_y,
                SnappedValue::Block => {
                    state.snapped_on(logical_axis(LogicalAxis::Block, writing_mode))
                }
                SnappedValue::Inline => {
                    state.snapped_on(logical_axis(LogicalAxis::Inline, writing_mode))
                }
                SnappedValue::Both => state.snapped_x && state.snapped_y,
            },
            Self::Scrollable(value) => match value {
                ScrollableValue::None => !state.any_scrollable(),
                ScrollableValue::Any => state.any_scrollable(),
                ScrollableValue::Edge(edge) => state.scrollable(edge),
                ScrollableValue::Logical(edge) => {
                    state.scrollable(logical_edge(edge, writing_mode, direction))
                }
                ScrollableValue::X => state.scrollable_on(PhysicalAxis::X),
                ScrollableValue::Y => state.scrollable_on(PhysicalAxis::Y),
                ScrollableValue::Block => {
                    state.scrollable_on(logical_axis(LogicalAxis::Block, writing_mode))
                }
                ScrollableValue::Inline => {
                    state.scrollable_on(logical_axis(LogicalAxis::Inline, writing_mode))
                }
            },
            Self::Unknown => false,
        }
    }
}

const fn logical_edge_axis(edge: LogicalEdge, writing_mode: WritingMode) -> PhysicalAxis {
    match edge {
        LogicalEdge::BlockStart | LogicalEdge::BlockEnd => {
            logical_axis(LogicalAxis::Block, writing_mode)
        }
        LogicalEdge::InlineStart | LogicalEdge::InlineEnd => {
            logical_axis(LogicalAxis::Inline, writing_mode)
        }
    }
}

/// Parses the contents of `scroll-state(...)`.
///
/// Spec: CSS Conditional Rules Level 5 §5.4 (`<scroll-state-query>`). Both the bare feature
/// form (`scroll-state(stuck: top)`) and the parenthesised boolean form are accepted.
fn scroll_state_query(values: &[ComponentValue]) -> Option<ScrollStateQuery> {
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() {
        return None;
    }
    let mut parser = ScrollStateParser::new(trimmed);
    let query = parser.parse_query()?;
    parser.skip_ws();
    parser.is_eof().then_some(query)
}

struct ScrollStateParser<'a> {
    values: &'a [ComponentValue],
    pos: usize,
}

impl<'a> ScrollStateParser<'a> {
    const fn new(values: &'a [ComponentValue]) -> Self {
        Self { values, pos: 0 }
    }

    fn peek(&self) -> Option<&'a ComponentValue> {
        self.values.get(self.pos)
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.values.len()
    }

    fn skip_ws(&mut self) {
        while matches!(
            self.peek(),
            Some(ComponentValue::PreservedToken(Token::Whitespace))
        ) {
            self.pos += 1;
        }
    }

    fn peek_keyword(&self, keyword: &str) -> bool {
        matches!(
            self.peek(),
            Some(ComponentValue::PreservedToken(Token::Ident(ident)))
                if ident.eq_ignore_ascii_case(keyword)
        )
    }

    fn eat_keyword(&mut self, keyword: &str) -> bool {
        self.skip_ws();
        if self.peek_keyword(keyword) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn take_ident(&mut self) -> Option<String> {
        self.skip_ws();
        match self.peek()? {
            ComponentValue::PreservedToken(Token::Ident(ident)) => {
                let ident = ident.to_ascii_lowercase();
                self.pos += 1;
                Some(ident)
            }
            _ => None,
        }
    }

    fn parse_query(&mut self) -> Option<ScrollStateQuery> {
        self.skip_ws();
        if self.eat_keyword("not") {
            let inner = self.parse_in_parens()?;
            return Some(ScrollStateQuery::Not(Box::new(inner)));
        }
        let first = self.parse_in_parens()?;
        self.skip_ws();
        if self.is_eof() {
            return Some(first);
        }
        let is_and = self.peek_keyword("and");
        let is_or = self.peek_keyword("or");
        if !is_and && !is_or {
            return None;
        }
        let mut parts = vec![first];
        loop {
            let consumed = if is_and {
                self.eat_keyword("and")
            } else {
                self.eat_keyword("or")
            };
            if !consumed {
                break;
            }
            parts.push(self.parse_in_parens()?);
            self.skip_ws();
            if self.is_eof() {
                break;
            }
            let same = if is_and {
                self.peek_keyword("and")
            } else {
                self.peek_keyword("or")
            };
            if !same {
                if self.peek_keyword("and") || self.peek_keyword("or") {
                    return None;
                }
                break;
            }
        }
        Some(if is_and {
            ScrollStateQuery::And(parts)
        } else {
            ScrollStateQuery::Or(parts)
        })
    }

    fn parse_in_parens(&mut self) -> Option<ScrollStateQuery> {
        self.skip_ws();
        if let Some(ComponentValue::SimpleBlock {
            kind: BlockKind::Paren,
            value,
        }) = self.peek()
        {
            let inner = value.clone();
            self.pos += 1;
            let mut nested = ScrollStateParser::new(&inner);
            if let Some(query) = nested.parse_query() {
                nested.skip_ws();
                if nested.is_eof() {
                    return Some(query);
                }
            }
            let feature = parse_scroll_state_feature(&inner).unwrap_or(ScrollStateFeature::Unknown);
            return Some(ScrollStateQuery::Feature(feature));
        }
        if matches!(self.peek(), Some(ComponentValue::Function { .. })) {
            self.pos += 1;
            return Some(ScrollStateQuery::Feature(ScrollStateFeature::Unknown));
        }
        self.parse_feature()
    }

    fn parse_feature(&mut self) -> Option<ScrollStateQuery> {
        let name = self.take_ident()?;
        self.skip_ws();
        let value = if matches!(
            self.peek(),
            Some(ComponentValue::PreservedToken(Token::Colon))
        ) {
            self.pos += 1;
            Some(self.take_ident()?)
        } else {
            None
        };
        Some(ScrollStateQuery::Feature(scroll_state_feature(
            &name,
            value.as_deref(),
        )))
    }
}

/// Parses one bare `<scroll-state-feature>` (no enclosing parentheses).
fn parse_scroll_state_feature(values: &[ComponentValue]) -> Option<ScrollStateFeature> {
    let trimmed = trim_whitespace_slice(values);
    let mut parser = ScrollStateParser::new(trimmed);
    let ScrollStateQuery::Feature(feature) = parser.parse_feature()? else {
        return None;
    };
    parser.skip_ws();
    parser.is_eof().then_some(feature)
}

fn scroll_state_feature(name: &str, value: Option<&str>) -> ScrollStateFeature {
    match name {
        "stuck" => match value {
            None => ScrollStateFeature::Stuck(StuckValue::Any),
            Some(value) => {
                stuck_value(value).map_or(ScrollStateFeature::Unknown, ScrollStateFeature::Stuck)
            }
        },
        "snapped" => match value {
            None => ScrollStateFeature::Snapped(SnappedValue::Any),
            Some(value) => snapped_value(value)
                .map_or(ScrollStateFeature::Unknown, ScrollStateFeature::Snapped),
        },
        "scrollable" => match value {
            None => ScrollStateFeature::Scrollable(ScrollableValue::Any),
            Some(value) => scrollable_value(value)
                .map_or(ScrollStateFeature::Unknown, ScrollStateFeature::Scrollable),
        },
        _ => ScrollStateFeature::Unknown,
    }
}

fn stuck_value(value: &str) -> Option<StuckValue> {
    Some(match value {
        "none" => StuckValue::None,
        "top" => StuckValue::Edge(PhysicalEdge::Top),
        "right" => StuckValue::Edge(PhysicalEdge::Right),
        "bottom" => StuckValue::Edge(PhysicalEdge::Bottom),
        "left" => StuckValue::Edge(PhysicalEdge::Left),
        "block-start" => StuckValue::Logical(LogicalEdge::BlockStart),
        "inline-start" => StuckValue::Logical(LogicalEdge::InlineStart),
        "block-end" => StuckValue::Logical(LogicalEdge::BlockEnd),
        "inline-end" => StuckValue::Logical(LogicalEdge::InlineEnd),
        _ => return None,
    })
}

fn snapped_value(value: &str) -> Option<SnappedValue> {
    Some(match value {
        "none" => SnappedValue::None,
        "x" => SnappedValue::X,
        "y" => SnappedValue::Y,
        "block" => SnappedValue::Block,
        "inline" => SnappedValue::Inline,
        "both" => SnappedValue::Both,
        _ => return None,
    })
}

fn scrollable_value(value: &str) -> Option<ScrollableValue> {
    Some(match value {
        "none" => ScrollableValue::None,
        "top" => ScrollableValue::Edge(PhysicalEdge::Top),
        "right" => ScrollableValue::Edge(PhysicalEdge::Right),
        "bottom" => ScrollableValue::Edge(PhysicalEdge::Bottom),
        "left" => ScrollableValue::Edge(PhysicalEdge::Left),
        "block-start" => ScrollableValue::Logical(LogicalEdge::BlockStart),
        "inline-start" => ScrollableValue::Logical(LogicalEdge::InlineStart),
        "block-end" => ScrollableValue::Logical(LogicalEdge::BlockEnd),
        "inline-end" => ScrollableValue::Logical(LogicalEdge::InlineEnd),
        "x" => ScrollableValue::X,
        "y" => ScrollableValue::Y,
        "block" => ScrollableValue::Block,
        "inline" => ScrollableValue::Inline,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::rc::Rc;
    use std::sync::Arc;

    use ae_css::MediaEnvironment;
    use ae_css::conditional::{ContainerQuery, parse_container_query};
    use ae_css::parser::parse_component_values_str;
    use ae_css::stylesheet::Stylesheet;
    use ae_css::values::{LengthPercentage, LengthUnit};

    use crate::computed::{ComputedStyle, PropertyValue};
    use crate::element::{TestElement, TestTree};
    use crate::resolver::StyleResolver;

    use super::{
        ContainerBox, ContainerCapabilities, ElementQueryContainers, QueryContainerProvider,
        QueryContainerSnapshot, ScrollState, query_matches, query_matches_with,
    };

    fn env() -> MediaEnvironment {
        MediaEnvironment {
            width: 1280.0,
            height: 720.0,
            ..MediaEnvironment::default()
        }
    }

    #[derive(Default)]
    struct TestContainers {
        containers: HashMap<usize, QueryContainerSnapshot>,
    }

    impl TestContainers {
        fn with(mut self, element: &TestElement, snapshot: QueryContainerSnapshot) -> Self {
            self.containers.insert(element.index(), snapshot);
            self
        }
    }

    impl QueryContainerProvider<TestElement> for TestContainers {
        fn query_container(&self, element: &TestElement) -> Option<QueryContainerSnapshot> {
            self.containers.get(&element.index()).cloned()
        }
    }

    fn chain() -> (Rc<TestTree>, TestElement, TestElement, TestElement) {
        let tree = Rc::new(TestTree::new());
        let outer = tree.add("div", None);
        let inner = tree.add("div", Some(outer));
        let child = tree.add("div", Some(inner));
        tree.element(outer).set_id("outer");
        tree.element(inner).set_id("inner");
        tree.element(child).set_id("child");
        (
            Rc::clone(&tree),
            tree.element(outer),
            tree.element(inner),
            tree.element(child),
        )
    }

    fn size_snapshot(names: &[&str], inline: f64, block: Option<f64>) -> QueryContainerSnapshot {
        QueryContainerSnapshot::from_size_box(ContainerBox {
            names: names.iter().map(|name| (*name).to_owned()).collect(),
            inline_size: inline,
            block_size: block,
        })
    }

    fn style_snapshot(names: &[&str], style: Arc<ComputedStyle>) -> QueryContainerSnapshot {
        QueryContainerSnapshot {
            names: names.iter().map(|name| (*name).to_owned()).collect(),
            style: Some(style),
            ..QueryContainerSnapshot::default()
        }
    }

    fn resolved_style(element: &TestElement, css: &str) -> Arc<ComputedStyle> {
        let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], env());
        resolver.resolve(element)
    }

    fn keyword_style(entries: &[(&str, &str)]) -> Arc<ComputedStyle> {
        let mut style = ComputedStyle::default();
        for (name, value) in entries {
            style.properties.insert(
                (*name).to_owned(),
                PropertyValue::Keyword((*value).to_owned()),
            );
        }
        Arc::new(style)
    }

    fn matches_with(child: &TestElement, text: &str, containers: &TestContainers) -> Option<bool> {
        let values = parse_component_values_str(text);
        let query: ContainerQuery = parse_container_query(&values).ok()?;
        Some(query_matches_with(child, &query, containers))
    }

    fn matches_recorded(child: &TestElement, text: &str) -> Option<bool> {
        let values = parse_component_values_str(text);
        let query: ContainerQuery = parse_container_query(&values).ok()?;
        Some(query_matches(child, &query))
    }

    fn width_px(style: &ComputedStyle) -> Option<f64> {
        match style.get("width") {
            Some(PropertyValue::LengthPercentage(LengthPercentage::Length(px, LengthUnit::Px))) => {
                Some(*px)
            }
            _ => None,
        }
    }

    fn resolve_child(css: &str, size: Option<ContainerBox>) -> Arc<ComputedStyle> {
        let tree = Rc::new(TestTree::new());
        let parent = tree.add("div", None);
        let child = tree.add("div", Some(parent));
        tree.element(parent).set_id("box");
        tree.element(child).set_id("child");
        tree.element(parent).set_query_container(size);
        let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], env());
        resolver.resolve(&tree.element(child))
    }

    const CSS: &str = "
        #child { width: 10px; }
        @container (min-width: 200px) { #child { width: 80px; } }
        @container (min-height: 40px) { #child { height: 5px; } }
        @container wide (min-width: 200px) { #child { width: 7px; } }
    ";

    #[test]
    fn size_query_is_false_until_a_container_box_exists() {
        let before = resolve_child(CSS, None);
        assert_eq!(width_px(&before), Some(10.0));
        assert!(before.get("height").is_none());

        let narrow = resolve_child(
            CSS,
            Some(ContainerBox {
                names: vec!["wide".to_owned()],
                inline_size: 100.0,
                block_size: Some(80.0),
            }),
        );
        assert_eq!(width_px(&narrow), Some(10.0));

        let wide = resolve_child(
            CSS,
            Some(ContainerBox {
                names: Vec::new(),
                inline_size: 250.0,
                block_size: None,
            }),
        );
        assert_eq!(width_px(&wide), Some(80.0));
        assert!(wide.get("height").is_none());
    }

    #[test]
    fn named_container_and_block_axis_use_the_recorded_box() {
        let named = resolve_child(
            CSS,
            Some(ContainerBox {
                names: vec!["wide".to_owned()],
                inline_size: 250.0,
                block_size: Some(80.0),
            }),
        );
        assert_eq!(width_px(&named), Some(7.0));

        let height = resolve_child(
            CSS,
            Some(ContainerBox {
                names: Vec::new(),
                inline_size: 10.0,
                block_size: Some(80.0),
            }),
        );
        assert_eq!(
            height.get("height"),
            Some(&PropertyValue::LengthPercentage(LengthPercentage::Length(
                5.0,
                LengthUnit::Px,
            )))
        );
    }

    #[test]
    fn block_axis_query_skips_inline_size_container_to_outer_size_container() {
        let (_tree, outer, inner, child) = chain();
        let containers = TestContainers::default()
            .with(&outer, size_snapshot(&[], 500.0, Some(400.0)))
            .with(&inner, size_snapshot(&[], 100.0, None));

        // The inner container is inline-size only, so a block-axis feature cannot select it
        // (CSS Conditional 5 §5.4); the outer `container-type: size` container answers.
        assert_eq!(
            matches_with(&child, "(min-height: 300px)", &containers),
            Some(true)
        );
        assert_eq!(
            matches_with(&child, "(min-height: 450px)", &containers),
            Some(false)
        );
        // Inline-axis features still select the nearest container.
        assert_eq!(
            matches_with(&child, "(min-width: 50px)", &containers),
            Some(true)
        );
        assert_eq!(
            matches_with(&child, "(min-width: 150px)", &containers),
            Some(false)
        );
    }

    #[test]
    fn named_queries_select_the_nearest_matching_eligible_container() {
        let (_tree, outer, inner, child) = chain();
        let containers = TestContainers::default()
            .with(&outer, size_snapshot(&["page"], 800.0, Some(600.0)))
            .with(&inner, size_snapshot(&["card"], 200.0, None));

        assert_eq!(
            matches_with(&child, "page (min-width: 700px)", &containers),
            Some(true)
        );
        assert_eq!(
            matches_with(&child, "card (min-width: 150px)", &containers),
            Some(true)
        );
        // A name match on a container that is not valid for the feature selects nothing
        // rather than falling through to a differently named ancestor.
        assert_eq!(
            matches_with(&child, "card (min-height: 100px)", &containers),
            Some(false)
        );
    }

    #[test]
    fn style_query_uses_the_nearest_style_container() {
        let (_tree, outer, inner, child) = chain();
        let css = "
            #outer { --theme: light; }
            #inner { --theme: dark; color: red; }
        ";
        let containers = TestContainers::default()
            .with(&outer, style_snapshot(&[], resolved_style(&outer, css)))
            .with(
                &inner,
                style_snapshot(&["card"], resolved_style(&inner, css)),
            );

        assert_eq!(
            matches_with(&child, "style(--theme: dark)", &containers),
            Some(true)
        );
        assert_eq!(
            matches_with(&child, "style(--theme: light)", &containers),
            Some(false)
        );
        assert_eq!(
            matches_with(&child, "card style(--theme: dark)", &containers),
            Some(true)
        );
        assert_eq!(
            matches_with(&child, "style(color: red)", &containers),
            Some(true)
        );
        assert_eq!(
            matches_with(&child, "style(color: blue)", &containers),
            Some(false)
        );
        assert_eq!(
            matches_with(&child, "style(--missing: 1)", &containers),
            Some(false)
        );
    }

    #[test]
    fn style_query_skips_ancestors_without_a_computed_style() {
        let (_tree, outer, inner, child) = chain();
        let css = "#outer { --mode: compact; }";
        let containers = TestContainers::default()
            .with(&outer, style_snapshot(&[], resolved_style(&outer, css)))
            .with(&inner, size_snapshot(&[], 100.0, None));

        // The inner element is not a style query container in this snapshot, so the nearest
        // ancestor that can answer style features is the outer one.
        assert_eq!(
            matches_with(&child, "style(--mode: compact)", &containers),
            Some(true)
        );
    }

    #[test]
    fn mixed_query_requires_one_container_that_is_eligible_for_every_feature() {
        let (_tree, outer, inner, child) = chain();
        let css = "
            #outer { --compact: false; }
            #inner { --compact: true; }
        ";
        let containers = TestContainers::default()
            .with(
                &outer,
                QueryContainerSnapshot {
                    names: vec!["page".to_owned()],
                    style: Some(resolved_style(&outer, css)),
                    ..size_snapshot(&["page"], 800.0, Some(600.0))
                },
            )
            .with(
                &inner,
                QueryContainerSnapshot {
                    style: Some(resolved_style(&inner, css)),
                    ..size_snapshot(&["card"], 200.0, None)
                },
            );

        // Inline size + style both hold on the inner container.
        assert_eq!(
            matches_with(
                &child,
                "card (min-width: 150px) and style(--compact: true)",
                &containers
            ),
            Some(true)
        );
        // The inner container cannot answer block size, so the block-size + style query
        // selects the outer container, where `--compact` is false; feature results from
        // different containers are never merged.
        assert_eq!(
            matches_with(
                &child,
                "(min-height: 500px) and style(--compact: true)",
                &containers
            ),
            Some(false)
        );
    }

    #[test]
    fn scroll_state_queries_use_recorded_state_and_scroll_axes() {
        let (_tree, outer, inner, child) = chain();
        let inner_state = ScrollState {
            scrollable_right: true,
            stuck_right: true,
            snapped_x: true,
            ..ScrollState::default()
        };
        let outer_state = ScrollState {
            scrollable_bottom: true,
            stuck_top: true,
            ..ScrollState::default()
        };
        let containers = TestContainers::default()
            .with(
                &outer,
                QueryContainerSnapshot {
                    names: vec!["vertical".to_owned()],
                    capabilities: ContainerCapabilities {
                        scroll_state: true,
                        scroll_x: true,
                        scroll_y: true,
                        ..ContainerCapabilities::default()
                    },
                    scroll: Some(outer_state),
                    ..QueryContainerSnapshot::default()
                },
            )
            .with(
                &inner,
                QueryContainerSnapshot {
                    names: vec!["horizontal".to_owned()],
                    capabilities: ContainerCapabilities {
                        scroll_state: true,
                        scroll_x: true,
                        ..ContainerCapabilities::default()
                    },
                    scroll: Some(inner_state),
                    ..QueryContainerSnapshot::default()
                },
            );

        assert_eq!(
            matches_with(&child, "scroll-state(scrollable: x)", &containers),
            Some(true)
        );
        // The inner element is not a scroll container on the block axis, so the query picks
        // the outer scroll-state container (CSS Conditional 5 §5.1).
        assert_eq!(
            matches_with(&child, "scroll-state(scrollable: y)", &containers),
            Some(true)
        );
        assert_eq!(
            matches_with(&child, "scroll-state(scrollable: none)", &containers),
            Some(false)
        );
        // `stuck` applies to the nearest scroll-state container, not a further one.
        assert_eq!(
            matches_with(&child, "scroll-state(stuck: top)", &containers),
            Some(false)
        );
        assert_eq!(
            matches_with(&child, "vertical scroll-state(stuck: top)", &containers),
            Some(true)
        );
        assert_eq!(
            matches_with(&child, "scroll-state(snapped: x)", &containers),
            Some(true)
        );
        assert_eq!(
            matches_with(&child, "scroll-state(snapped: inline)", &containers),
            Some(true)
        );
        assert_eq!(
            matches_with(&child, "scroll-state(snapped: both)", &containers),
            Some(false)
        );
        assert_eq!(
            matches_with(
                &child,
                "scroll-state((stuck: right) and (scrollable: x))",
                &containers
            ),
            Some(true)
        );
        assert_eq!(
            matches_with(&child, "scroll-state(not (stuck: right))", &containers),
            Some(false)
        );
    }

    #[test]
    fn scroll_state_logical_values_follow_writing_mode_and_direction() {
        let (_tree, _outer, inner, child) = chain();
        let state = ScrollState {
            scrollable_top: true,
            stuck_right: true,
            snapped_x: true,
            ..ScrollState::default()
        };
        let vertical = TestContainers::default().with(
            &inner,
            QueryContainerSnapshot {
                capabilities: ContainerCapabilities {
                    scroll_state: true,
                    scroll_x: true,
                    scroll_y: true,
                    ..ContainerCapabilities::default()
                },
                style: Some(keyword_style(&[("writing-mode", "vertical-rl")])),
                scroll: Some(state),
                ..QueryContainerSnapshot::default()
            },
        );
        // In `vertical-rl` the block axis is horizontal and its start edge is the right one.
        assert_eq!(
            matches_with(&child, "scroll-state(stuck: block-start)", &vertical),
            Some(true)
        );
        assert_eq!(
            matches_with(&child, "scroll-state(stuck: inline-start)", &vertical),
            Some(false)
        );
        assert_eq!(
            matches_with(&child, "scroll-state(scrollable: inline)", &vertical),
            Some(true)
        );
        assert_eq!(
            matches_with(&child, "scroll-state(snapped: block)", &vertical),
            Some(true)
        );

        let rtl = TestContainers::default().with(
            &inner,
            QueryContainerSnapshot {
                capabilities: ContainerCapabilities {
                    scroll_state: true,
                    scroll_x: true,
                    scroll_y: true,
                    ..ContainerCapabilities::default()
                },
                style: Some(keyword_style(&[("direction", "rtl")])),
                scroll: Some(state),
                ..QueryContainerSnapshot::default()
            },
        );
        // In `horizontal-tb` with `direction: rtl` the inline-start edge is the right one.
        assert_eq!(
            matches_with(&child, "scroll-state(stuck: inline-start)", &rtl),
            Some(true)
        );
        assert_eq!(
            matches_with(&child, "scroll-state(scrollable: inline-end)", &rtl),
            Some(false)
        );
    }

    #[test]
    fn unsupported_features_select_no_container() {
        let (_tree, _outer, inner, child) = chain();
        let containers = TestContainers::default().with(
            &inner,
            QueryContainerSnapshot {
                style: Some(keyword_style(&[("color", "red")])),
                ..size_snapshot(&[], 200.0, Some(100.0))
            },
        );

        assert_eq!(
            matches_with(&child, "(unknown-feature: 1)", &containers),
            Some(false)
        );
        assert_eq!(
            matches_with(
                &child,
                "(min-width: 10px) or (unknown-feature: 1)",
                &containers
            ),
            Some(false)
        );
        assert_eq!(
            matches_with(&child, "style(unknown-property: 1)", &containers),
            Some(false)
        );
        assert_eq!(
            matches_with(&child, "scroll-state(unknown: x)", &containers),
            Some(false)
        );
    }

    #[test]
    fn element_only_fallback_answers_size_and_reports_style_unknown() {
        let (_tree, outer, _inner, child) = chain();
        outer.set_query_container(Some(ContainerBox {
            names: vec!["box".to_owned()],
            inline_size: 250.0,
            block_size: Some(80.0),
        }));

        assert_eq!(matches_recorded(&child, "(min-width: 200px)"), Some(true));
        assert_eq!(
            matches_recorded(&child, "box (min-height: 40px)"),
            Some(true)
        );
        assert_eq!(matches_recorded(&child, "style(--x: 1)"), Some(false));
        assert_eq!(
            matches_recorded(&child, "scroll-state(stuck: top)"),
            Some(false)
        );

        // The explicit fallback provider is equivalent to `query_matches`.
        let values = parse_component_values_str("(min-width: 200px)");
        let query = parse_container_query(&values).ok();
        assert!(query.as_ref().is_some_and(|query| {
            query_matches_with(&child, query, &ElementQueryContainers)
                == query_matches(&child, query)
        }));
    }

    #[test]
    fn size_snapshot_derives_axis_capabilities_from_the_box() {
        let inline_only = size_snapshot(&["card"], 100.0, None);
        assert!(inline_only.capabilities.size_inline);
        assert!(!inline_only.capabilities.size_block);
        assert!(!inline_only.capabilities.scroll_state);

        let both = size_snapshot(&["card"], 100.0, Some(50.0));
        assert!(both.capabilities.size_inline);
        assert!(both.capabilities.size_block);
        assert_eq!(both.names, vec!["card".to_owned()]);
    }
}
