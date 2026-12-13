#![forbid(unsafe_code)]

//! Anchor positioning: placing absolutely positioned boxes against a named
//! anchor box.
//!
//! Spec: CSS Anchor Positioning 1 §2.1–§2.4 (anchor names, the default anchor
//! element, and target-anchor selection), §3.1 (the `position-area` grid and
//! its area-specific default alignment), §3.2 (the `anchor()` function), and
//! §5.1 (the `anchor-size()` function).
//!
//! The solver works on already-laid-out geometry: a [`PhysicalRect`] for the
//! positioned box's containing block and one for the anchor's border box, in
//! the same coordinate space. Selecting which element is the target anchor is
//! the caller's job ([`AnchorSet`] models names that are visible to the box).
//!
//! Only `horizontal-tb` is modeled. The used-value resolver rejects every
//! other `writing-mode` (`crates/ae-layout/src/used.rs`), so logical sides and
//! sizes map to their physical horizontal-axis equivalents and block-start is
//! always the top side. Inline `start`/`end` and percentages still follow
//! `direction`, because a right-to-left containing block flips those sides.

use ae_text::BaseDirection;

use crate::error::LayoutError;
use crate::fragment::PhysicalRect;

/// The physical axis an inset or size keyword acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhysicalAxis {
    /// The `left`/`right` axis.
    Horizontal,
    /// The `top`/`bottom` axis.
    Vertical,
}

/// One of the four inset properties that accept `anchor()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsetProperty {
    /// `top`.
    Top,
    /// `right`.
    Right,
    /// `bottom`.
    Bottom,
    /// `left`.
    Left,
}

impl InsetProperty {
    /// The axis this property resolves against.
    #[must_use]
    pub const fn axis(self) -> PhysicalAxis {
        match self {
            Self::Top | Self::Bottom => PhysicalAxis::Vertical,
            Self::Left | Self::Right => PhysicalAxis::Horizontal,
        }
    }

    /// True when the inset is measured from the physical start edge.
    ///
    /// `left` and `top` are always measured from the physical left and top
    /// edges, whatever `direction` is (CSS 2.2 §9.3.1).
    #[must_use]
    pub const fn is_start_edge(self) -> bool {
        matches!(self, Self::Top | Self::Left)
    }

    const fn inside_side(self) -> PhysicalSide {
        match self {
            Self::Top => PhysicalSide::Top,
            Self::Right => PhysicalSide::Right,
            Self::Bottom => PhysicalSide::Bottom,
            Self::Left => PhysicalSide::Left,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PhysicalSide {
    Top,
    Right,
    Bottom,
    Left,
}

impl PhysicalSide {
    const fn axis(self) -> PhysicalAxis {
        match self {
            Self::Top | Self::Bottom => PhysicalAxis::Vertical,
            Self::Left | Self::Right => PhysicalAxis::Horizontal,
        }
    }

    fn position(self, rect: PhysicalRect) -> f64 {
        match self {
            Self::Top => rect.y,
            Self::Right => rect.x + rect.width,
            Self::Bottom => rect.y + rect.height,
            Self::Left => rect.x,
        }
    }

    const fn opposite(self) -> Self {
        match self {
            Self::Top => Self::Bottom,
            Self::Right => Self::Left,
            Self::Bottom => Self::Top,
            Self::Left => Self::Right,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Right => "right",
            Self::Bottom => "bottom",
            Self::Left => "left",
        }
    }
}

/// The two `direction` values an `anchor()` lookup reads.
///
/// Spec: CSS Anchor Positioning 1 §3.2. `start` and `end` resolve against the
/// containing block, while `self-start` and `self-end` resolve against the
/// positioned box. They are the same in the common case where `direction` is
/// inherited, but not when the box overrides it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Directions {
    /// `direction` of the positioned box's containing block.
    pub containing_block: BaseDirection,
    /// `direction` of the positioned box itself.
    pub box_direction: BaseDirection,
}

/// The `<anchor-side>` argument of `anchor()`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AnchorSide {
    /// `top`.
    Top,
    /// `right`.
    Right,
    /// `bottom`.
    Bottom,
    /// `left`.
    Left,
    /// `center`, equivalent to `50%`.
    Center,
    /// `start`, resolved against the containing block's direction.
    Start,
    /// `end`, resolved against the containing block's direction.
    End,
    /// `self-start`, resolved against the positioned box's direction.
    SelfStart,
    /// `self-end`, resolved against the positioned box's direction.
    SelfEnd,
    /// `inside`, the anchor side matching the inset property.
    Inside,
    /// `outside`, the anchor side opposite the inset property.
    Outside,
    /// A `<percentage>` between the start and end sides, 0–100.
    Percent(f64),
}

/// Resolves `anchor(<side>)` in one inset property to a used length.
///
/// The result is the distance from the containing block's edge that
/// `property` names to the requested side of the anchor's border box, so
/// assigning it to that property lines the two edges up (CSS Anchor
/// Positioning 1 §3.2). A physical keyword on the other axis is invalid
/// (§3.2.1) and reports [`LayoutError::Unsupported`].
///
/// `directions` supplies the containing block's `direction` for `start`,
/// `end`, and `<percentage>`, and the positioned box's own `direction` for
/// `self-start` and `self-end`. The horizontal axis is the only flipped one.
///
/// # Errors
/// Returns [`LayoutError::Unsupported`] when a physical side is used in an
/// inset property on the other axis.
pub fn anchor_inset(
    property: InsetProperty,
    side: AnchorSide,
    containing_block: PhysicalRect,
    anchor: PhysicalRect,
    directions: Directions,
) -> Result<f64, LayoutError> {
    let axis = property.axis();
    let position = match side {
        AnchorSide::Top => physical_position(PhysicalSide::Top, axis, anchor)?,
        AnchorSide::Right => physical_position(PhysicalSide::Right, axis, anchor)?,
        AnchorSide::Bottom => physical_position(PhysicalSide::Bottom, axis, anchor)?,
        AnchorSide::Left => physical_position(PhysicalSide::Left, axis, anchor)?,
        AnchorSide::Center => axis_center(anchor, axis),
        AnchorSide::Start | AnchorSide::End => {
            logical_position(side, anchor, axis, directions.containing_block)
        }
        AnchorSide::SelfStart | AnchorSide::SelfEnd => {
            logical_position(side, anchor, axis, directions.box_direction)
        }
        AnchorSide::Inside | AnchorSide::Outside => {
            let inside = property.inside_side();
            let physical = if matches!(side, AnchorSide::Inside) {
                inside
            } else {
                inside.opposite()
            };
            physical.position(anchor)
        }
        AnchorSide::Percent(percent) => {
            axis_percent(anchor, axis, directions.containing_block, percent)
        }
    };
    Ok(inset_from_edge(position, property, containing_block))
}

fn physical_position(
    side: PhysicalSide,
    axis: PhysicalAxis,
    anchor: PhysicalRect,
) -> Result<f64, LayoutError> {
    if side.axis() != axis {
        return Err(LayoutError::unsupported("anchor()", side.name()));
    }
    Ok(side.position(anchor))
}

fn logical_position(
    side: AnchorSide,
    rect: PhysicalRect,
    axis: PhysicalAxis,
    direction: BaseDirection,
) -> f64 {
    if matches!(side, AnchorSide::Start | AnchorSide::SelfStart) {
        axis_start(rect, axis, direction)
    } else {
        axis_end(rect, axis, direction)
    }
}

fn axis_center(rect: PhysicalRect, axis: PhysicalAxis) -> f64 {
    match axis {
        PhysicalAxis::Vertical => rect.y + rect.height / 2.0,
        PhysicalAxis::Horizontal => rect.x + rect.width / 2.0,
    }
}

fn axis_start(rect: PhysicalRect, axis: PhysicalAxis, direction: BaseDirection) -> f64 {
    match axis {
        PhysicalAxis::Vertical => rect.y,
        PhysicalAxis::Horizontal => {
            if matches!(direction, BaseDirection::Ltr) {
                rect.x
            } else {
                rect.x + rect.width
            }
        }
    }
}

fn axis_end(rect: PhysicalRect, axis: PhysicalAxis, direction: BaseDirection) -> f64 {
    match axis {
        PhysicalAxis::Vertical => rect.y + rect.height,
        PhysicalAxis::Horizontal => {
            if matches!(direction, BaseDirection::Ltr) {
                rect.x + rect.width
            } else {
                rect.x
            }
        }
    }
}

fn axis_percent(
    rect: PhysicalRect,
    axis: PhysicalAxis,
    direction: BaseDirection,
    percent: f64,
) -> f64 {
    match axis {
        PhysicalAxis::Vertical => rect.y + percent / 100.0 * rect.height,
        PhysicalAxis::Horizontal => {
            if matches!(direction, BaseDirection::Ltr) {
                rect.x + percent / 100.0 * rect.width
            } else {
                rect.x + rect.width - percent / 100.0 * rect.width
            }
        }
    }
}

fn inset_from_edge(position: f64, property: InsetProperty, containing_block: PhysicalRect) -> f64 {
    let (start, end) = match property.axis() {
        PhysicalAxis::Vertical => (
            containing_block.y,
            containing_block.y + containing_block.height,
        ),
        PhysicalAxis::Horizontal => (
            containing_block.x,
            containing_block.x + containing_block.width,
        ),
    };
    if property.is_start_edge() {
        position - start
    } else {
        end - position
    }
}

/// The `<anchor-size>` argument of `anchor-size()`.
///
/// Spec: CSS Anchor Positioning 1 §5.1. This engine is `horizontal-tb` only,
/// so the logical keywords resolve as `inline` → width and `block` → height.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorSize {
    /// `width`.
    Width,
    /// `height`.
    Height,
    /// `inline`.
    Inline,
    /// `block`.
    Block,
    /// `self-inline`.
    SelfInline,
    /// `self-block`.
    SelfBlock,
}

/// Resolves `anchor-size(<size>)` to the border-box length of the anchor.
///
/// A physical keyword is always valid, even in the other axis: unlike
/// `anchor()`, `anchor-size()` does not restrict the keyword to the property's
/// axis (CSS Anchor Positioning 1 §5.1). The optional fallback argument is
/// resolved by the caller.
#[must_use]
pub fn anchor_size(anchor: PhysicalRect, size: AnchorSize) -> f64 {
    match size {
        AnchorSize::Width | AnchorSize::Inline | AnchorSize::SelfInline => anchor.width,
        AnchorSize::Height | AnchorSize::Block | AnchorSize::SelfBlock => anchor.height,
    }
}

/// A named anchor element's border box, in the containing block's space.
///
/// Spec: CSS Anchor Positioning 1 §2.1 and §2.3. `anchor-name` may repeat, so
/// one name can identify several elements.
#[derive(Debug, Clone, PartialEq)]
pub struct AnchorBox {
    /// The `<dashed-ident>` declared by `anchor-name`, including its `--`.
    pub name: String,
    /// The anchor's border box.
    pub rect: PhysicalRect,
}

impl AnchorBox {
    /// Creates one visible anchor candidate.
    #[must_use]
    pub fn new(name: impl Into<String>, rect: PhysicalRect) -> Self {
        Self {
            name: name.into(),
            rect,
        }
    }
}

/// Named anchors visible to one positioned box, in flat-tree order.
///
/// Spec: CSS Anchor Positioning 1 §2.3. When several candidates share a name,
/// the nearest ancestor wins; otherwise the last one in tree order wins.
/// Callers that can tell which candidates are ancestors insert the nearest
/// ancestor after every other match, or insert only candidates that are
/// acceptable, and [`Self::find`] returns the last match.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AnchorSet {
    anchors: Vec<AnchorBox>,
}

impl AnchorSet {
    /// Collects anchor candidates. Later entries win a name lookup.
    #[must_use]
    pub fn new(anchors: impl IntoIterator<Item = AnchorBox>) -> Self {
        Self {
            anchors: anchors.into_iter().collect(),
        }
    }

    /// Appends one candidate. It becomes the last match for its name.
    pub fn insert(&mut self, anchor: AnchorBox) {
        self.anchors.push(anchor);
    }

    /// Returns the last candidate with `name`, or `None` when no candidate
    /// matches.
    #[must_use]
    pub fn find(&self, name: &str) -> Option<&AnchorBox> {
        self.anchors.iter().rev().find(|anchor| anchor.name == name)
    }
}

/// A border-box size in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BoxSize {
    /// Border-box width.
    pub width: f64,
    /// Border-box height.
    pub height: f64,
}

impl BoxSize {
    /// Creates a size. Negative inputs are clamped to zero.
    #[must_use]
    pub fn new(width: f64, height: f64) -> Self {
        Self {
            width: width.max(0.0),
            height: height.max(0.0),
        }
    }
}

/// The basic physical `position-area` keywords.
///
/// Spec: CSS Anchor Positioning 1 §3.1.2. A single keyword keeps the other
/// axis spanning all three tracks (`top` is `top span-all`), which is why a
/// box above its anchor is also centered on it by default. The `span-*`
/// keywords beyond that implicit span-all are not modeled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionArea {
    /// `top` (the block-start track, spanning the inline axis).
    Top,
    /// `bottom` (the block-end track, spanning the inline axis).
    Bottom,
    /// `left` (the inline-start track, spanning the block axis).
    Left,
    /// `right` (the inline-end track, spanning the block axis).
    Right,
    /// `top left`.
    TopLeft,
    /// `top right`.
    TopRight,
    /// `bottom left`.
    BottomLeft,
    /// `bottom right`.
    BottomRight,
    /// `center`.
    Center,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AreaTrack {
    Start,
    Center,
    End,
    SpanAll,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AreaAlign {
    Start,
    Center,
    End,
    AnchorCenter,
}

impl PositionArea {
    const fn tracks(self) -> (AreaTrack, AreaTrack) {
        match self {
            Self::Top => (AreaTrack::Start, AreaTrack::SpanAll),
            Self::Bottom => (AreaTrack::End, AreaTrack::SpanAll),
            Self::Left => (AreaTrack::SpanAll, AreaTrack::Start),
            Self::Right => (AreaTrack::SpanAll, AreaTrack::End),
            Self::TopLeft => (AreaTrack::Start, AreaTrack::Start),
            Self::TopRight => (AreaTrack::Start, AreaTrack::End),
            Self::BottomLeft => (AreaTrack::End, AreaTrack::Start),
            Self::BottomRight => (AreaTrack::End, AreaTrack::End),
            Self::Center => (AreaTrack::Center, AreaTrack::Center),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Interval {
    start: f64,
    size: f64,
}

/// Places a known-size border box in a basic `position-area` region.
///
/// The selected region of the 3×3 position-area grid becomes the box's
/// containing block, so auto insets resolve to zero and the area-specific
/// default alignment (§4.1) aligns the box within it: the start track aligns
/// the box's end edge to the anchor, the end track aligns its start edge, the
/// center track centers on the anchor, and a span-all track uses
/// `anchor-center`. When the box fits the original containing block but its
/// aligned position would leave it, it shifts back inside the containing
/// block (§4.1's safe overflow shift).
///
/// This models the all-`auto` inset case (§3.1). Explicit inset properties
/// would offset the box inside the selected region and are left to the
/// absolute solver. Margins are not part of `size`; callers that need margins
/// add them.
#[must_use]
pub fn place_in_position_area(
    containing_block: PhysicalRect,
    anchor: PhysicalRect,
    area: PositionArea,
    size: BoxSize,
) -> PhysicalRect {
    let (block_track, inline_track) = area.tracks();
    let block = area_interval(
        containing_block.y,
        containing_block.height,
        anchor.y,
        anchor.height,
        block_track,
    );
    let inline = area_interval(
        containing_block.x,
        containing_block.width,
        anchor.x,
        anchor.width,
        inline_track,
    );
    let y = align_in_area(
        block,
        default_alignment(block_track),
        containing_block.y,
        containing_block.height,
        anchor.y,
        anchor.height,
        size.height,
    );
    let x = align_in_area(
        inline,
        default_alignment(inline_track),
        containing_block.x,
        containing_block.width,
        anchor.x,
        anchor.width,
        size.width,
    );
    PhysicalRect::new(x, y, size.width, size.height)
}

/// Places a box against the named anchor using a basic `position-area`.
///
/// Spec: CSS Anchor Positioning 1 §2.3 and §3.1. Returns `None` when no
/// visible candidate has `name`; `position-area` has no effect without a
/// default anchor, so the caller keeps whatever position it already had.
#[must_use]
pub fn place_against_named_anchor(
    containing_block: PhysicalRect,
    anchors: &AnchorSet,
    name: &str,
    area: PositionArea,
    size: BoxSize,
) -> Option<PhysicalRect> {
    anchors
        .find(name)
        .map(|anchor| place_in_position_area(containing_block, anchor.rect, area, size))
}

/// The four resolved edges of an `anchor()`-positioned box. `None` is `auto`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AnchorInsets {
    /// Resolved `top`.
    pub top: Option<f64>,
    /// Resolved `right`.
    pub right: Option<f64>,
    /// Resolved `bottom`.
    pub bottom: Option<f64>,
    /// Resolved `left`.
    pub left: Option<f64>,
}

/// Places a known-size border box from resolved inset lengths.
///
/// This is the placement step after [`anchor_inset`]: the containing block is
/// the inset-modified containing block, and a start-edge inset wins when both
/// edges on an axis are present because the box already has a size. Stretching
/// and shrink-to-fit stay with the absolute solver (CSS 2.2 §10.3.7 and
/// §10.6.4); pass a resolved size here.
#[must_use]
pub fn place_with_insets(
    containing_block: PhysicalRect,
    size: BoxSize,
    insets: AnchorInsets,
) -> PhysicalRect {
    let x = match (insets.left, insets.right) {
        (Some(left), _) => containing_block.x + left,
        (None, Some(right)) => containing_block.x + containing_block.width - right - size.width,
        (None, None) => containing_block.x,
    };
    let y = match (insets.top, insets.bottom) {
        (Some(top), _) => containing_block.y + top,
        (None, Some(bottom)) => containing_block.y + containing_block.height - bottom - size.height,
        (None, None) => containing_block.y,
    };
    PhysicalRect::new(x, y, size.width, size.height)
}

/// The position-area grid track in one axis.
///
/// Spec: CSS Anchor Positioning 1 §3.1.1. The four grid lines are the start of
/// the containing block or anchor (whichever is more start-ward), the anchor's
/// start edge, the anchor's end edge, and the end of the containing block or
/// anchor (whichever is more end-ward).
fn area_interval(
    cb_start: f64,
    cb_size: f64,
    anchor_start: f64,
    anchor_size: f64,
    track: AreaTrack,
) -> Interval {
    let cb_end = cb_start + cb_size;
    let anchor_end = anchor_start + anchor_size;
    let (start, end) = match track {
        AreaTrack::Start => (cb_start.min(anchor_start), anchor_start),
        AreaTrack::Center => (anchor_start, anchor_end),
        AreaTrack::End => (anchor_end, cb_end.max(anchor_end)),
        AreaTrack::SpanAll => (cb_start.min(anchor_start), cb_end.max(anchor_end)),
    };
    Interval {
        start,
        size: (end - start).max(0.0),
    }
}

const fn default_alignment(track: AreaTrack) -> AreaAlign {
    match track {
        AreaTrack::Start => AreaAlign::End,
        AreaTrack::Center => AreaAlign::Center,
        AreaTrack::End => AreaAlign::Start,
        AreaTrack::SpanAll => AreaAlign::AnchorCenter,
    }
}

fn align_in_area(
    interval: Interval,
    align: AreaAlign,
    cb_start: f64,
    cb_size: f64,
    anchor_start: f64,
    anchor_size: f64,
    box_size: f64,
) -> f64 {
    let aligned = match align {
        AreaAlign::Start => interval.start,
        AreaAlign::End => interval.start + interval.size - box_size,
        AreaAlign::Center => interval.start + (interval.size - box_size) / 2.0,
        AreaAlign::AnchorCenter => anchor_start + (anchor_size - box_size) / 2.0,
    };
    if box_size <= cb_size {
        aligned.clamp(cb_start, cb_start + cb_size - box_size)
    } else {
        aligned
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use ae_css::parse_component_values_str;
    use ae_style::computed::{ComputedStyle, compute_value};
    use ae_text::{FontSet, builtin_face};

    use super::*;
    use crate::constraint::ConstraintSpace;
    use crate::fragment::Fragment;
    use crate::tree::{ElementNode, Node, layout};

    fn rect(x: f64, y: f64, width: f64, height: f64) -> PhysicalRect {
        PhysicalRect::new(x, y, width, height)
    }

    fn near(label: &str, actual: f64, expected: f64) -> Result<(), String> {
        if (actual - expected).abs() <= 0.01 {
            Ok(())
        } else {
            Err(format!("{label}: {actual} != {expected}"))
        }
    }

    fn near_rect(label: &str, actual: PhysicalRect, expected: PhysicalRect) -> Result<(), String> {
        near(&format!("{label} x"), actual.x, expected.x)?;
        near(&format!("{label} y"), actual.y, expected.y)?;
        near(&format!("{label} width"), actual.width, expected.width)?;
        near(&format!("{label} height"), actual.height, expected.height)
    }

    fn styles(pairs: &[(&str, &str)]) -> ComputedStyle {
        let mut properties = HashMap::new();
        for (name, value) in pairs {
            properties.insert(
                (*name).to_owned(),
                compute_value(name, &parse_component_values_str(value)),
            );
        }
        ComputedStyle {
            properties,
            custom_properties: HashMap::new(),
            had_invalid_var: false,
            ..ComputedStyle::default()
        }
    }

    fn fonts() -> Result<FontSet, String> {
        Ok(FontSet::new(vec![
            builtin_face().map_err(|err| err.to_string())?,
        ]))
    }

    fn element<'a>(style: &'a ComputedStyle, children: Vec<Node<'a>>) -> ElementNode<'a> {
        ElementNode {
            name: "",
            style,
            node: None,
            first_line: None,
            marker: None,
            children,
        }
    }

    fn collect<'a>(fragment: &'a Fragment, out: &mut Vec<&'a Fragment>) {
        out.push(fragment);
        for child in &fragment.children {
            collect(child, out);
        }
    }

    fn find_rect(fragment: &Fragment, width: f64, height: f64) -> Result<PhysicalRect, String> {
        let mut all = Vec::new();
        collect(fragment, &mut all);
        all.into_iter()
            .find(|item| {
                (item.rect.width - width).abs() <= 0.01 && (item.rect.height - height).abs() <= 0.01
            })
            .map(|item| item.rect)
            .ok_or_else(|| format!("missing {width}x{height} box"))
    }

    fn find_rect_at(fragment: &Fragment, wanted: PhysicalRect) -> Result<PhysicalRect, String> {
        let mut all = Vec::new();
        collect(fragment, &mut all);
        all.into_iter()
            .find(|item| {
                (item.rect.x - wanted.x).abs() <= 0.01
                    && (item.rect.y - wanted.y).abs() <= 0.01
                    && (item.rect.width - wanted.width).abs() <= 0.01
                    && (item.rect.height - wanted.height).abs() <= 0.01
            })
            .map(|item| item.rect)
            .ok_or_else(|| format!("missing box at {wanted:?}"))
    }

    const ANCHOR: PhysicalRect = PhysicalRect {
        x: 30.0,
        y: 40.0,
        width: 80.0,
        height: 20.0,
    };

    const LTR: Directions = Directions {
        containing_block: BaseDirection::Ltr,
        box_direction: BaseDirection::Ltr,
    };

    const RTL: Directions = Directions {
        containing_block: BaseDirection::Rtl,
        box_direction: BaseDirection::Rtl,
    };

    #[test]
    fn anchor_inset_aligns_physical_edges() -> Result<(), String> {
        let cb = rect(0.0, 0.0, 200.0, 100.0);
        let cases = [
            (InsetProperty::Left, AnchorSide::Left, 30.0),
            (InsetProperty::Left, AnchorSide::Right, 110.0),
            (InsetProperty::Right, AnchorSide::Left, 170.0),
            (InsetProperty::Right, AnchorSide::Right, 90.0),
            (InsetProperty::Top, AnchorSide::Top, 40.0),
            (InsetProperty::Top, AnchorSide::Bottom, 60.0),
            (InsetProperty::Bottom, AnchorSide::Top, 60.0),
            (InsetProperty::Bottom, AnchorSide::Bottom, 40.0),
            (InsetProperty::Left, AnchorSide::Center, 70.0),
            (InsetProperty::Right, AnchorSide::Center, 130.0),
            (InsetProperty::Top, AnchorSide::Center, 50.0),
            (InsetProperty::Bottom, AnchorSide::Center, 50.0),
        ];
        for (property, side, expected) in cases {
            let resolved =
                anchor_inset(property, side, cb, ANCHOR, LTR).map_err(|err| err.to_string())?;
            near(&format!("{property:?} {side:?}"), resolved, expected)?;
        }
        Ok(())
    }

    #[test]
    fn anchor_inset_resolves_logical_sides_per_direction() -> Result<(), String> {
        let cb = rect(0.0, 0.0, 200.0, 100.0);
        let mixed = Directions {
            containing_block: BaseDirection::Ltr,
            box_direction: BaseDirection::Rtl,
        };
        let cases = [
            (InsetProperty::Left, AnchorSide::Start, LTR, 30.0),
            (InsetProperty::Left, AnchorSide::End, LTR, 110.0),
            (InsetProperty::Left, AnchorSide::Start, RTL, 110.0),
            (InsetProperty::Left, AnchorSide::End, RTL, 30.0),
            (InsetProperty::Right, AnchorSide::Start, LTR, 170.0),
            (InsetProperty::Right, AnchorSide::End, LTR, 90.0),
            (InsetProperty::Top, AnchorSide::Start, RTL, 40.0),
            (InsetProperty::Top, AnchorSide::End, RTL, 60.0),
            (InsetProperty::Top, AnchorSide::SelfStart, LTR, 40.0),
            (InsetProperty::Top, AnchorSide::SelfEnd, LTR, 60.0),
            (InsetProperty::Left, AnchorSide::SelfStart, mixed, 110.0),
            (InsetProperty::Left, AnchorSide::SelfEnd, mixed, 30.0),
            (InsetProperty::Left, AnchorSide::Start, mixed, 30.0),
        ];
        for (property, side, directions, expected) in cases {
            let resolved = anchor_inset(property, side, cb, ANCHOR, directions)
                .map_err(|err| err.to_string())?;
            near(
                &format!("{property:?} {side:?} {directions:?}"),
                resolved,
                expected,
            )?;
        }
        Ok(())
    }

    #[test]
    fn anchor_inset_resolves_inside_outside_and_percentages() -> Result<(), String> {
        let cb = rect(0.0, 0.0, 200.0, 100.0);
        let cases = [
            (InsetProperty::Left, AnchorSide::Inside, 30.0),
            (InsetProperty::Left, AnchorSide::Outside, 110.0),
            (InsetProperty::Right, AnchorSide::Inside, 90.0),
            (InsetProperty::Right, AnchorSide::Outside, 170.0),
            (InsetProperty::Top, AnchorSide::Inside, 40.0),
            (InsetProperty::Top, AnchorSide::Outside, 60.0),
            (InsetProperty::Bottom, AnchorSide::Inside, 40.0),
            (InsetProperty::Bottom, AnchorSide::Outside, 60.0),
            (InsetProperty::Left, AnchorSide::Percent(25.0), 50.0),
            (InsetProperty::Right, AnchorSide::Percent(25.0), 150.0),
            (InsetProperty::Top, AnchorSide::Percent(25.0), 45.0),
            (InsetProperty::Bottom, AnchorSide::Percent(25.0), 55.0),
        ];
        for (property, side, expected) in cases {
            let resolved =
                anchor_inset(property, side, cb, ANCHOR, LTR).map_err(|err| err.to_string())?;
            near(&format!("{property:?} {side:?}"), resolved, expected)?;
        }
        let rtl_percent = anchor_inset(
            InsetProperty::Left,
            AnchorSide::Percent(25.0),
            cb,
            ANCHOR,
            RTL,
        )
        .map_err(|err| err.to_string())?;
        near("rtl left 25%", rtl_percent, 90.0)
    }

    #[test]
    fn anchor_inset_rejects_a_physical_side_on_the_other_axis() -> Result<(), String> {
        let cb = rect(0.0, 0.0, 200.0, 100.0);
        for (property, side, name) in [
            (InsetProperty::Left, AnchorSide::Top, "top"),
            (InsetProperty::Right, AnchorSide::Bottom, "bottom"),
            (InsetProperty::Top, AnchorSide::Left, "left"),
            (InsetProperty::Bottom, AnchorSide::Right, "right"),
        ] {
            let err = anchor_inset(property, side, cb, ANCHOR, LTR)
                .err()
                .ok_or_else(|| format!("{property:?} {side:?} resolved"))?;
            match err {
                LayoutError::Unsupported {
                    property: got,
                    value,
                } if got == "anchor()" && value == name => {}
                other => return Err(format!("{other:?}")),
            }
        }
        Ok(())
    }

    #[test]
    fn anchor_size_maps_physical_and_logical_keywords() -> Result<(), String> {
        let cases = [
            (AnchorSize::Width, 80.0),
            (AnchorSize::Inline, 80.0),
            (AnchorSize::SelfInline, 80.0),
            (AnchorSize::Height, 20.0),
            (AnchorSize::Block, 20.0),
            (AnchorSize::SelfBlock, 20.0),
        ];
        for (size, expected) in cases {
            near(&format!("{size:?}"), anchor_size(ANCHOR, size), expected)?;
        }
        Ok(())
    }

    #[test]
    fn anchor_set_returns_the_last_visible_candidate() -> Result<(), String> {
        let first = AnchorBox::new("--tip", rect(10.0, 20.0, 30.0, 40.0));
        let last = AnchorBox::new("--tip", rect(50.0, 60.0, 70.0, 80.0));
        let mut anchors = AnchorSet::new([first.clone()]);
        anchors.insert(last.clone());
        let found = anchors
            .find("--tip")
            .ok_or_else(|| String::from("missing --tip"))?;
        if found != &last {
            return Err(format!("found {found:?}"));
        }
        if anchors.find("--missing").is_some() {
            return Err(String::from("unexpected --missing"));
        }
        Ok(())
    }

    #[test]
    fn position_area_single_keywords_center_on_the_cross_axis() -> Result<(), String> {
        let cb = rect(0.0, 0.0, 200.0, 200.0);
        let anchor = rect(100.0, 50.0, 80.0, 40.0);
        let cases = [
            (PositionArea::Top, rect(90.0, 30.0, 100.0, 20.0)),
            (PositionArea::Bottom, rect(90.0, 90.0, 100.0, 20.0)),
            (PositionArea::Left, rect(80.0, 60.0, 20.0, 20.0)),
            (PositionArea::Right, rect(180.0, 60.0, 20.0, 20.0)),
            (PositionArea::Center, rect(120.0, 60.0, 40.0, 20.0)),
        ];
        for (area, expected) in cases {
            let placed = place_in_position_area(
                cb,
                anchor,
                area,
                BoxSize::new(expected.width, expected.height),
            );
            near_rect(&format!("{area:?}"), placed, expected)?;
        }
        Ok(())
    }

    #[test]
    fn position_area_corners_align_both_edges() -> Result<(), String> {
        let cb = rect(0.0, 0.0, 200.0, 200.0);
        let anchor = rect(80.0, 50.0, 80.0, 40.0);
        let size = BoxSize::new(40.0, 20.0);
        let cases = [
            (PositionArea::TopLeft, rect(40.0, 30.0, 40.0, 20.0)),
            (PositionArea::TopRight, rect(160.0, 30.0, 40.0, 20.0)),
            (PositionArea::BottomLeft, rect(40.0, 90.0, 40.0, 20.0)),
            (PositionArea::BottomRight, rect(160.0, 90.0, 40.0, 20.0)),
        ];
        for (area, expected) in cases {
            near_rect(
                &format!("{area:?}"),
                place_in_position_area(cb, anchor, area, size),
                expected,
            )?;
        }
        Ok(())
    }

    #[test]
    fn position_area_shifts_back_inside_the_containing_block() -> Result<(), String> {
        let cb = rect(0.0, 0.0, 120.0, 120.0);
        let anchor = rect(10.0, 10.0, 20.0, 20.0);
        let placed =
            place_in_position_area(cb, anchor, PositionArea::Top, BoxSize::new(100.0, 20.0));
        near_rect("top", placed, rect(0.0, 0.0, 100.0, 20.0))?;
        let wide = place_in_position_area(cb, anchor, PositionArea::Left, BoxSize::new(80.0, 20.0));
        near_rect("left", wide, rect(0.0, 10.0, 80.0, 20.0))
    }

    #[test]
    fn place_with_insets_prefers_the_start_edge() -> Result<(), String> {
        let cb = rect(0.0, 0.0, 200.0, 100.0);
        let size = BoxSize::new(30.0, 40.0);
        near_rect(
            "start edges",
            place_with_insets(
                cb,
                size,
                AnchorInsets {
                    top: Some(10.0),
                    left: Some(20.0),
                    ..AnchorInsets::default()
                },
            ),
            rect(20.0, 10.0, 30.0, 40.0),
        )?;
        near_rect(
            "end edges",
            place_with_insets(
                cb,
                size,
                AnchorInsets {
                    bottom: Some(10.0),
                    right: Some(20.0),
                    ..AnchorInsets::default()
                },
            ),
            rect(150.0, 50.0, 30.0, 40.0),
        )?;
        near_rect(
            "no insets",
            place_with_insets(cb, size, AnchorInsets::default()),
            rect(0.0, 0.0, 30.0, 40.0),
        )?;
        near_rect(
            "both inline edges",
            place_with_insets(
                cb,
                size,
                AnchorInsets {
                    left: Some(20.0),
                    right: Some(20.0),
                    ..AnchorInsets::default()
                },
            ),
            rect(20.0, 0.0, 30.0, 40.0),
        )
    }

    #[test]
    fn anchor_functions_place_against_a_laid_out_anchor() -> Result<(), String> {
        let root_style = styles(&[("display", "block"), ("height", "200px")]);
        let spacer_style = styles(&[("display", "block"), ("height", "50px")]);
        let anchor_style = styles(&[
            ("display", "block"),
            ("width", "80px"),
            ("height", "40px"),
            ("margin-left", "100px"),
        ]);
        let root = element(
            &root_style,
            vec![
                Node::Element(element(&spacer_style, Vec::new())),
                Node::Element(element(&anchor_style, Vec::new())),
            ],
        );
        let tree = layout(&root, &fonts()?, &ConstraintSpace::horizontal(200.0))
            .map_err(|err| err.to_string())?;
        let root_rect = tree.fragment_tree.root.rect;
        near_rect("root", root_rect, rect(0.0, 0.0, 200.0, 200.0))?;
        let anchor = find_rect(&tree.fragment_tree.root, 80.0, 40.0)?;
        near_rect("anchor", anchor, rect(100.0, 50.0, 80.0, 40.0))?;

        let left = anchor_inset(
            InsetProperty::Left,
            AnchorSide::Right,
            root_rect,
            anchor,
            LTR,
        )
        .map_err(|err| err.to_string())?;
        let top = anchor_inset(InsetProperty::Top, AnchorSide::Top, root_rect, anchor, LTR)
            .map_err(|err| err.to_string())?;
        near("anchor(left, right)", left, 180.0)?;
        near("anchor(top, top)", top, 50.0)?;

        let size = BoxSize::new(
            anchor_size(anchor, AnchorSize::Inline),
            anchor_size(anchor, AnchorSize::Block),
        );
        near("anchor-size inline", size.width, 80.0)?;
        near("anchor-size block", size.height, 40.0)?;

        let placed = place_with_insets(
            root_rect,
            size,
            AnchorInsets {
                top: Some(top),
                left: Some(left),
                ..AnchorInsets::default()
            },
        );
        near_rect("placed", placed, rect(180.0, 50.0, 80.0, 40.0))?;

        let left_px = format!("{left}px");
        let top_px = format!("{top}px");
        let width = size.width;
        let height = size.height;
        let width_px = format!("{width}px");
        let height_px = format!("{height}px");
        let tooltip_style = styles(&[
            ("position", "absolute"),
            ("left", &left_px),
            ("top", &top_px),
            ("width", &width_px),
            ("height", &height_px),
        ]);
        let placed_root = element(
            &root_style,
            vec![
                Node::Element(element(&spacer_style, Vec::new())),
                Node::Element(element(&anchor_style, Vec::new())),
                Node::Element(element(&tooltip_style, Vec::new())),
            ],
        );
        let placed_tree = layout(&placed_root, &fonts()?, &ConstraintSpace::horizontal(200.0))
            .map_err(|err| err.to_string())?;
        let tooltip = find_rect_at(&placed_tree.fragment_tree.root, placed)?;
        near_rect("laid out tooltip", tooltip, placed)
    }

    #[test]
    fn named_anchor_position_area_matches_the_anchor_box() -> Result<(), String> {
        let anchors = AnchorSet::new([AnchorBox::new("--tip", rect(100.0, 50.0, 80.0, 40.0))]);
        let cb = rect(0.0, 0.0, 200.0, 200.0);
        let placed = place_against_named_anchor(
            cb,
            &anchors,
            "--tip",
            PositionArea::Top,
            BoxSize::new(100.0, 20.0),
        )
        .ok_or_else(|| String::from("missing --tip"))?;
        near_rect("named top", placed, rect(90.0, 30.0, 100.0, 20.0))?;
        if place_against_named_anchor(
            cb,
            &anchors,
            "--missing",
            PositionArea::Top,
            BoxSize::new(100.0, 20.0),
        )
        .is_some()
        {
            return Err(String::from("unexpected --missing"));
        }
        Ok(())
    }
}
