#![forbid(unsafe_code)]

//! Immutable fragments in the root border-box coordinate space.
//!
//! Spec: CSS Display 3 §2 (box tree) and CSS 2.2 §9.4 (normal flow).

use ae_base::NodeSlot;

use crate::exclusion::FloatSide;

/// A border box in CSS pixels. `y` grows downward.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhysicalRect {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Border-box width.
    pub width: f64,
    /// Border-box height.
    pub height: f64,
}

impl PhysicalRect {
    pub(crate) fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// One shaped glyph in the same coordinate space as its fragment.
#[derive(Debug, Clone, PartialEq)]
pub struct PositionedGlyph {
    /// Font glyph id, or `u32::MAX` when the font had no cmap entry.
    pub glyph_id: u32,
    /// UTF-8 byte index in the shaped string.
    pub cluster: u32,
    /// Ink origin on the baseline.
    pub x: f64,
    /// Baseline, `y` down.
    pub y: f64,
    /// Horizontal advance in CSS pixels.
    pub advance: f64,
    /// The cluster was kept even though the font does not cover it.
    pub missing: bool,
}

/// What a fragment generated.
#[derive(Debug, Clone, PartialEq)]
pub enum FragmentKind {
    /// A block container's border box.
    Block,
    /// Anonymous block wrapped around inline content (CSS 2.2 §9.2.1.1).
    AnonymousBlock,
    /// A float's border box. The exclusion uses the unshifted margin box.
    Float {
        /// Which side the float was placed on.
        side: FloatSide,
    },
    /// A line box, shortened by floats.
    Line,
    /// Glyphs for one text run on a line.
    Text,
    /// An atomic inline-block.
    InlineBlock,
    /// A flex container's border box.
    Flex,
    /// A grid container's border box.
    Grid,
    /// A table wrapper's border box.
    Table,
    /// A table row.
    TableRow,
    /// A table cell.
    TableCell,
    /// A `MathML` layout box (`display: math`).
    Math,
    /// A fraction bar or radical rule inside a `MathML` box.
    MathRule,
    /// A column rule drawn in the gap between column boxes.
    ///
    /// The rule takes no space and may be wider than the gap. It is a child of
    /// the multicol container, inserted before that segment's column content so
    /// the columns paint over it (CSS Multicol 1 §4).
    ColumnRule,
    /// An inline that establishes an opacity or filter group around an
    /// out-of-flow descendant.
    ///
    /// The inline generates no box. Layout keeps the float in the block
    /// formatting context and records the ancestor here so paint can install
    /// the ancestor's effect without painting a box decoration.
    ///
    /// Spec: CSS Color 3 §3.2. Opacity applies to the element and its
    /// descendants, including a float whose containing block is an ancestor
    /// of the inline.
    Effect,
}

/// One box, line, or text run. Children are in the same coordinate space.
#[derive(Debug, Clone, PartialEq)]
pub struct Fragment {
    /// Box kind.
    pub kind: FragmentKind,
    /// Border box, or the line/text ink box.
    pub rect: PhysicalRect,
    /// Descendants.
    pub children: Vec<Fragment>,
    /// Glyphs for [`FragmentKind::Text`]. Empty otherwise.
    pub glyphs: Vec<PositionedGlyph>,
    /// Originating DOM element, or `None` for a fragment with no governing
    /// element.
    ///
    /// Set on the box an element generates, on the text runs shaped from its
    /// own character data (so a run names the inline element whose style shaped
    /// it, not an ancestor), and on a column rule (the multicol container).
    /// Line boxes, anonymous blocks, and `MathML` rules stay `None`. A split box
    /// keeps the same slot in every fragment it produces.
    pub node: Option<NodeSlot>,
    /// Resolved sticky insets, when this box is `position: sticky`.
    pub(crate) sticky: Option<StickyInsets>,
    /// Border widths. The padding edge is the border box inset by these.
    pub(crate) border: SideEdges,
    /// `overflow` other than `visible` on a non-root box. It is the sticky scrollport.
    pub(crate) scrollport: bool,
    /// Containing block whose clip this out-of-flow box keeps.
    ///
    /// Set when the box is parented under an opacity or filter ancestor so it
    /// stays in that group. Paint drops clips between the box and this element:
    /// those clips do not apply when the containing block is an ancestor of the
    /// clip (CSS 2.2 §11.1.1). `None` keeps the clip inherited from the parent
    /// fragment.
    pub clip_from: Option<NodeSlot>,
}

/// Physical border widths. Zero is the initial value.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct SideEdges {
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub left: f64,
}

/// Sticky insets and margins, in CSS pixels. `None` is `auto`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct StickyInsets {
    pub top: Option<f64>,
    pub right: Option<f64>,
    pub bottom: Option<f64>,
    pub left: Option<f64>,
    pub margin_top: f64,
    pub margin_right: f64,
    pub margin_bottom: f64,
    pub margin_left: f64,
}

impl Fragment {
    pub(crate) fn new(kind: FragmentKind, rect: PhysicalRect, node: Option<NodeSlot>) -> Self {
        Self {
            kind,
            rect,
            children: Vec::new(),
            glyphs: Vec::new(),
            node,
            sticky: None,
            border: SideEdges::default(),
            scrollport: false,
            clip_from: None,
        }
    }

    /// Line boxes directly inside this fragment, in flow order.
    ///
    /// Spec: CSS 2.2 §9.4.2. A block container's own lines are its direct line
    /// children; lines of a nested block belong to that block.
    pub fn line_boxes(&self) -> impl Iterator<Item = &Self> {
        self.children
            .iter()
            .filter(|child| matches!(child.kind, FragmentKind::Line))
    }

    /// Number of line boxes this fragment placed directly.
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.line_boxes().count()
    }

    /// Block end of the `count`-th direct line box, in this fragment's border-box
    /// space (`y` measured from the border-box top).
    ///
    /// Returns `None` when fewer than `count` lines were placed. Fragmentation uses
    /// this to pull a line back into the next fragmentainer for `widows`.
    #[must_use]
    pub fn line_block_end(&self, count: usize) -> Option<f64> {
        self.line_boxes()
            .nth(count.checked_sub(1)?)
            .map(|line| line.rect.y + line.rect.height)
    }
}

/// The root fragment of one layout fragment.
#[derive(Debug, Clone, PartialEq)]
pub struct FragmentTree {
    /// Root border box. Its origin is `(0, 0)` before relative offsets.
    pub root: Fragment,
}

pub(crate) fn translate(fragment: &mut Fragment, dx: f64, dy: f64) {
    if dx.abs() <= f64::EPSILON && dy.abs() <= f64::EPSILON {
        return;
    }
    fragment.rect.x += dx;
    fragment.rect.y += dy;
    for glyph in &mut fragment.glyphs {
        glyph.x += dx;
        glyph.y += dy;
    }
    for child in &mut fragment.children {
        translate(child, dx, dy);
    }
}
