#![forbid(unsafe_code)]

//! Immutable fragments in the root border-box coordinate space.
//!
//! Spec: CSS Display 3 §2 (box tree) and CSS 2.2 §9.4 (normal flow).

use std::num::NonZeroU32;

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
    /// The face that shaped this glyph (`None` if synthetic).
    pub face_index: Option<FaceIndex>,
    /// The cluster was kept even though the font does not cover it, packed
    /// into the sign bit of the glyph's size scale so a glyph stays 40 bytes.
    size_and_missing: u32,
}

impl PositionedGlyph {
    /// Builds a positioned glyph, packing its missing flag and size scale
    /// into one word.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        glyph_id: u32,
        cluster: u32,
        x: f64,
        y: f64,
        advance: f64,
        missing: bool,
        face_index: Option<FaceIndex>,
        size_scale: f64,
    ) -> Self {
        #[allow(clippy::cast_possible_truncation)]
        let scale = size_scale as f32;
        let bits = if scale.is_finite() && scale > 0.0 {
            scale.to_bits() & 0x7fff_ffff
        } else {
            1.0_f32.to_bits()
        };
        let size_and_missing = bits | if missing { 0x8000_0000 } else { 0 };
        Self {
            glyph_id,
            cluster,
            x,
            y,
            advance,
            face_index,
            size_and_missing,
        }
    }

    /// The cluster was kept even though the font does not cover it.
    #[must_use]
    pub const fn missing(&self) -> bool {
        self.size_and_missing & 0x8000_0000 != 0
    }

    /// Size the glyph was shaped at over the element's computed `font-size`:
    /// `1.0` unless `font-size-adjust`, `size-adjust`, or a synthesized small
    /// capital, subscript, or superscript changed it.
    #[must_use]
    pub fn size_scale(&self) -> f32 {
        f32::from_bits(self.size_and_missing & 0x7fff_ffff)
    }
}

/// An index into the [`ae_text::FontSet`], in four bytes: a page holds one for
/// every glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FaceIndex(NonZeroU32);

impl FaceIndex {
    /// `None` when `index` is past what any font set can hold.
    #[must_use]
    pub fn new(index: usize) -> Option<Self> {
        let past = u32::try_from(index).ok()?.checked_add(1)?;
        NonZeroU32::new(past).map(Self)
    }

    /// The index in the font set.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0.get() as usize - 1
    }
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
    /// A table row group's border box (`thead`, `tbody`, `tfoot`).
    TableRowGroup,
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
    /// A non-replaced inline element split around in-flow block children
    /// (CSS 2.2 §9.2.1.1). Wraps the block fragments its DOM descendants place
    /// so paint installs the inline element's transform context and grouping
    /// boundary (CSS Transforms 2 §4).
    InlineBoundary,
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
    /// Pseudo-element producing this box or text alongside its DOM origin.
    pub box_pseudo: Option<ae_style::computed::BoxPseudo>,
    /// Baseline distance from the line box's top. Kept relative across translation.
    pub(crate) line_ascent: f64,
    /// Anonymous text generated by a list item outside its principal box.
    pub(crate) outside_marker: bool,
    /// Resolved sticky insets, when this box is `position: sticky`.
    pub(crate) sticky: Option<StickyInsets>,
    /// Border widths. The padding edge is the border box inset by these.
    pub border: SideEdges,
    /// Static legend cutout relative to the fieldset, before relative shifts.
    pub(crate) legend: Option<Box<PhysicalRect>>,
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
    /// Font content-area vertical `(y, height)` for [`FragmentKind::Text`] inline
    /// background painting (CSS 2.2 §10.6.1), independent of `line-height`.
    pub inline_content_box: Option<(f64, f64)>,
    /// Center X positions (CSS pixels) of emphasis-eligible clusters in this
    /// text fragment (CSS Text Decoration 4 §3.4 `text-emphasis-skip`).
    pub emphasis_marks: Vec<f64>,
    /// Overridden font size (CSS pixels) for an `initial-letter` fragment
    /// (CSS Inline 3 §2), ignoring declared `font-size`.
    pub initial_letter_font_size: Option<f64>,
    /// Nearest positioned DOM ancestor whose paint layer owns this hoisted
    /// float fragment (CSS 2.2 Appendix E step 8).
    paint_group: Option<NodeSlot>,
}

/// Physical border widths. Zero is the initial value.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SideEdges {
    /// Top border width in CSS pixels.
    pub top: f64,
    /// Right border width in CSS pixels.
    pub right: f64,
    /// Bottom border width in CSS pixels.
    pub bottom: f64,
    /// Left border width in CSS pixels.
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
    /// WHATWG HTML §15.3.12. The painted fieldset border passes through
    /// the middle of the rendered legend and excludes its static bounds.
    #[must_use]
    pub fn fieldset_border(&self) -> Option<(PhysicalRect, PhysicalRect)> {
        let mut gap = **self.legend.as_ref()?;
        let mut border = self.rect;
        let shift = ((gap.height - self.border.top) / 2.0).max(0.0);
        border.y += shift;
        border.height = (border.height - shift).max(0.0);
        gap.x += self.rect.x;
        gap.y += self.rect.y;
        Some((border, gap))
    }

    /// Top-left padding edge in the same physical coordinate space as this
    /// fragment's border box. CSS Box Model §2 and CSSOM View §7.
    #[must_use]
    pub fn padding_origin(&self) -> (f64, f64) {
        (
            self.rect.x + self.border.left,
            self.rect.y + self.border.top,
        )
    }

    pub(crate) fn new(kind: FragmentKind, rect: PhysicalRect, node: Option<NodeSlot>) -> Self {
        Self {
            kind,
            rect,
            children: Vec::new(),
            glyphs: Vec::new(),
            node,
            box_pseudo: None,
            line_ascent: 0.0,
            outside_marker: false,
            sticky: None,
            border: SideEdges::default(),
            legend: None,
            scrollport: false,
            clip_from: None,
            inline_content_box: None,
            emphasis_marks: Vec::new(),
            initial_letter_font_size: None,
            paint_group: None,
        }
    }

    /// Sets the positioned ancestor slot whose paint layer owns this float.
    pub(crate) fn set_paint_group(&mut self, group: Option<NodeSlot>) {
        self.paint_group = group;
    }

    /// Positioned DOM ancestor whose paint layer owns this hoisted float.
    #[must_use]
    pub fn paint_group(&self) -> Option<NodeSlot> {
        self.paint_group
    }

    /// Line-box ascent of the line that shaped this run, in CSS pixels.
    ///
    /// Transposed vertical layout uses this to place upright glyph ink into
    /// the physical column in paint.
    #[must_use]
    pub fn line_ascent(&self) -> f64 {
        self.line_ascent
    }

    /// Whether this is the text of a marker outside its list item. It has no
    /// node or pseudo-element of its own to tell it from the item's text.
    #[must_use]
    pub fn is_outside_marker(&self) -> bool {
        self.outside_marker
    }

    /// Whether this fragment contains a shaped outside marker. Its ink
    /// replaces the list-style-type shape, including custom styles named disc.
    #[must_use]
    pub fn has_marker_text(&self) -> bool {
        self.children
            .first()
            .is_some_and(|first| first.outside_marker)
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

impl Drop for Fragment {
    fn drop(&mut self) {
        // Iterative drop so deeply nested fragment trees never overflow the call stack.
        let mut stack = std::mem::take(&mut self.children);
        while let Some(mut child) = stack.pop() {
            stack.append(&mut child.children);
        }
    }
}

/// The root fragment of one layout fragment.
#[derive(Debug, Clone, PartialEq)]
pub struct FragmentTree {
    /// Root border box. Its origin is `(0, 0)` before relative offsets.
    pub root: Fragment,
}

impl FragmentTree {
    /// Shifts every fragment and glyph by `(dx, dy)` CSS pixels.
    ///
    /// Used by a viewport-scrolled paint: layout stays in root border-box
    /// coordinates and the paint translates the whole tree by the negative
    /// scroll offset, so sticky boxes already shifted by
    /// [`ConstraintSpace::scroll_block`](crate::ConstraintSpace) land at their
    /// scroll-adjusted viewport position. Every fragment is in the same
    /// coordinate space, so one whole-tree shift is the whole job.
    pub fn translate(&mut self, dx: f64, dy: f64) {
        translate(&mut self.root, dx, dy);
    }

    /// Scrollable overflow bottom edge of the document in CSS pixels.
    ///
    /// Spec: CSS Overflow 3 §2.2 & CSSOM View §6 (`scrollHeight`) — includes
    /// overflowing descendants of boxes with visible overflow (such as
    /// `html, body { height: 100%; }` whose children extend past the viewport),
    /// while clipping traversal at non-root scroll containers (`scrollport`).
    #[must_use]
    pub fn scrollable_overflow_height(&self) -> f64 {
        let mut max_y = (self.root.rect.y + self.root.rect.height).max(0.0);
        let mut stack = vec![(&self.root, true)];
        while let Some((frag, is_root)) = stack.pop() {
            let bottom = frag.rect.y + frag.rect.height;
            if bottom.is_finite() && bottom > max_y {
                max_y = bottom;
            }
            if !is_root && frag.scrollport {
                continue;
            }
            for child in frag.children.iter().rev() {
                stack.push((child, false));
            }
        }
        max_y
    }
}

pub(crate) fn translate(root: &mut Fragment, dx: f64, dy: f64) {
    if dx.abs() <= f64::EPSILON && dy.abs() <= f64::EPSILON {
        return;
    }
    let mut stack = vec![root];
    while let Some(fragment) = stack.pop() {
        fragment.rect.x += dx;
        fragment.rect.y += dy;
        if let Some((y, _)) = &mut fragment.inline_content_box {
            *y += dy;
        }
        for cx in &mut fragment.emphasis_marks {
            *cx += dx;
        }
        for glyph in &mut fragment.glyphs {
            glyph.x += dx;
            glyph.y += dy;
        }
        for child in &mut fragment.children {
            stack.push(child);
        }
    }
}
