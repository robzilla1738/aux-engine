//! Fragment-tree to display-list construction.
//!
//! [`build_display_list`] turns an immutable [`ae_layout::FragmentTree`] plus a
//! side table of computed styles into the ordered [`DisplayList`] consumed by
//! scene lowering, hit testing, and the compositor.
//!
//! # Style identity contract
//!
//! Layout fragments deliberately carry no DOM identity: `ae-layout` never sees
//! `ae-dom` slots. Paint therefore addresses a fragment by its **pre-order
//! index** in the fragment tree, encoded by [`fragment_slot`] as a
//! generation-zero [`NodeSlot`]. The caller must key [`StyleMap`] with exactly
//! that value for every fragment that originated from a styled element.
//!
//! Every fragment consumes one index, including line boxes, text runs, and
//! anonymous boxes. Those layout-generated fragments normally have no entry in
//! the style table. The builder never invents a style for them: a missing entry
//! paints no decoration of its own, which is exactly the CSS result for
//! anonymous boxes (CSS 2.2 §9.2.1.1) and line boxes. Generation numbers are
//! ignored by construction: a fragment tree is an immutable snapshot, so there
//! is no recycled-handle ABA problem to defend against.
//!
//! # Paint order
//!
//! Fragments are visited in tree pre-order, so every box paints its background,
//! border, and outline before its descendants paint theirs. That matches CSS 2.2
//! Appendix E for the in-flow, non-positioned, non-floating subset this phase
//! covers. Stacking contexts, positioned descendants, float and inline paint
//! phases, and fragmentation resumption are not reordered or approximated here;
//! those phases extend this traversal instead of bypassing it.
//!
//! # Implemented phases and extension points
//!
//! `box_decoration::emit_box` records one box's decoration: a solid
//! [`crate::display::DisplayItemKind::SolidRect`] for a resolved, transparent-or-opaque
//! `background-color` over the border box, path items for borders and
//! `border-radius`, and path items for `outline`. Glyph runs for text fragments,
//! background images and gradients, box and text shadows, and effect/opacity
//! attribution are not implemented in this phase. They extend
//! [`crate::display::DisplayItemKind`] and the per-fragment emission step in
//! [`DisplayListBuilder::build`]; none of them is stubbed with an approximate
//! item. A box whose decoration cannot be resolved or painted exactly is counted
//! in [`BuildDiagnostics`] rather than silently coerced. The root element's
//! background is recorded as its border box only; canvas propagation (CSS 2.2
//! §14.2) is not implemented in this phase.
//!
//! Spec: CSS 2.2 §14.2 (background painting area), §8.5 (borders), and
//! Appendix E (painting order), CSS Backgrounds 3 §3.1 (`background-color`),
//! §3.7 (`background-clip`), §5.5 (`border-radius`), CSS UI 4 §2 (outlines),
//! CSS 2.2 §11.2 (`visibility`).

mod box_decoration;

use std::collections::HashMap;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_layout::{Fragment, FragmentKind, FragmentTree};
use ae_style::ComputedStyle;

use crate::display::{DisplayItem, DisplayList};

/// Computed styles keyed by fragment identity.
///
/// Keys are produced by [`fragment_slot`]. The map is a plain side table so the
/// paint crate does not depend on the render tree that owns style resolution.
pub type StyleMap = HashMap<NodeSlot, Arc<ComputedStyle>>;

/// Style-table key for the fragment at `preorder_index`.
///
/// The generation is always zero: a fragment tree is an immutable snapshot, so
/// there is no recycled-handle ABA problem to defend against.
#[must_use]
pub fn fragment_slot(preorder_index: u32) -> NodeSlot {
    NodeSlot::new(preorder_index, 0)
}

/// Coverage counters for one display-list build.
///
/// The builder never fails: a malformed or unsupported per-fragment paint input
/// is skipped and counted here so callers can distinguish "painted nothing
/// because transparent" from "painted nothing because the value was not usable".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BuildDiagnostics {
    /// Fragments visited in paint order.
    pub fragments: usize,
    /// Fragments that resolved to an entry in [`StyleMap`].
    pub styled_fragments: usize,
    /// Fragments with no style entry (anonymous, line, text, or a caller gap).
    pub unstyled_fragments: usize,
    /// Solid background items emitted.
    pub background_items: usize,
    /// Box fragments whose `background-color` was not a resolved color value.
    pub unresolved_backgrounds: usize,
    /// Box fragments whose layout rect could not be represented exactly.
    pub invalid_rects: usize,
    /// Box fragments with a zero-area paint rectangle.
    pub empty_backgrounds: usize,
    /// Border paint items emitted.
    pub border_items: usize,
    /// Outline paint items emitted.
    pub outline_items: usize,
    /// Border sides whose width or color was present but not usable.
    pub unresolved_borders: usize,
    /// Border and outline styles this phase cannot paint exactly.
    ///
    /// Counted per side: `groove`, `ridge`, `inset`, `outset`, `auto`, and a
    /// non-solid style on a box whose four sides differ.
    pub unsupported_border_styles: usize,
    /// `border-radius` values that were not parseable or not resolvable here.
    pub unresolved_border_radii: usize,
    /// Rounded boxes whose four sides do not share one border decoration.
    pub unsupported_radius_borders: usize,
    /// Collapsing-model table edges the fragment tree does not expose.
    pub collapsed_table_borders: usize,
    /// Outline values that were present but not usable.
    pub unresolved_outlines: usize,
}

/// Stateful display-list builder over one fragment tree.
///
/// [`build_display_list`] is the frozen entry point. This type exists so tests
/// and later paint phases can inspect [`BuildDiagnostics`] and extend the
/// per-fragment emission step without changing the entry point.
#[derive(Debug)]
pub struct DisplayListBuilder<'a> {
    fragments: &'a FragmentTree,
    styles: &'a StyleMap,
    diagnostics: BuildDiagnostics,
}

impl<'a> DisplayListBuilder<'a> {
    /// Creates a builder for `fragments` and its style side table.
    #[must_use]
    pub fn new(fragments: &'a FragmentTree, styles: &'a StyleMap) -> Self {
        Self {
            fragments,
            styles,
            diagnostics: BuildDiagnostics::default(),
        }
    }

    /// Records the display list in paint order.
    ///
    /// Calling this again restarts from the beginning of the tree and resets the
    /// diagnostics counters.
    #[must_use]
    pub fn build(&mut self) -> DisplayList {
        self.diagnostics = BuildDiagnostics::default();
        let mut items = Vec::new();
        let mut index = 0_u32;
        walk(
            &self.fragments.root,
            &mut index,
            self.styles,
            &mut self.diagnostics,
            &mut items,
        );
        DisplayList { items }
    }

    /// Returns the counters from the most recent [`Self::build`].
    #[must_use]
    pub fn diagnostics(&self) -> &BuildDiagnostics {
        &self.diagnostics
    }
}

/// Builds a paint-order display list from a laid-out fragment tree.
///
/// This signature is the frozen paint entry point. Style input stays a decoupled
/// side table (see [`StyleMap`]); layout and paint never reach into `ae-dom` or a
/// render tree.
#[must_use]
pub fn build_display_list(fragments: &FragmentTree, styles: &StyleMap) -> DisplayList {
    let mut builder = DisplayListBuilder::new(fragments, styles);
    builder.build()
}

fn walk(
    fragment: &Fragment,
    index: &mut u32,
    styles: &StyleMap,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let slot = fragment_slot(*index);
    *index = index.saturating_add(1);
    diagnostics.fragments += 1;

    let style = styles.get(&slot);
    if style.is_some() {
        diagnostics.styled_fragments += 1;
    } else {
        diagnostics.unstyled_fragments += 1;
    }

    // Anonymous boxes are generated by layout and are not associated with an
    // element, so they have no decoration of their own even if a caller leaves a
    // style entry at their index (CSS 2.2 §9.2.1.1). The same holds for line
    // boxes and text runs, which paint glyphs, not box decoration.
    if is_box(&fragment.kind)
        && let Some(style) = style
    {
        box_decoration::emit_box(fragment, slot, style, diagnostics, items);
    }

    for child in &fragment.children {
        walk(child, index, styles, diagnostics, items);
    }
}

/// Box kinds that own a box decoration paint area.
///
/// `Line`, `Text`, `AnonymousBlock`, and `MathRule` are excluded: they are
/// layout-generated or rule geometry, never element decoration.
fn is_box(kind: &FragmentKind) -> bool {
    match kind {
        FragmentKind::Block
        | FragmentKind::Float { .. }
        | FragmentKind::InlineBlock
        | FragmentKind::Flex
        | FragmentKind::Grid
        | FragmentKind::Table
        | FragmentKind::TableRow
        | FragmentKind::TableCell
        | FragmentKind::Math => true,
        FragmentKind::AnonymousBlock
        | FragmentKind::Line
        | FragmentKind::Text
        | FragmentKind::MathRule => false,
    }
}
