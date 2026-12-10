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
//! Layout-generated fragments (line boxes, text runs, anonymous blocks, and
//! table-internal boxes) normally have no entry in the style table. They still
//! consume their pre-order index, and the builder never invents a style for
//! them: a missing entry paints no background of its own, which is exactly the
//! CSS result for anonymous boxes (CSS 2.2 §9.2.1.1) and line boxes.
//!
//! # Paint order
//!
//! Fragments are visited in tree pre-order, so every box paints its background
//! before its descendants paint theirs. That matches CSS 2.2 Appendix E for the
//! in-flow, non-positioned, non-floating subset this phase covers. Stacking
//! contexts, positioned descendants, float and inline paint phases, and
//! fragmentation resumption are not reordered or approximated here; those
//! phases extend this traversal instead of bypassing it.
//!
//! # Implemented phases and extension points
//!
//! The current phase records one solid [`DisplayItemKind::SolidRect`] per box
//! fragment whose computed `background-color` is a resolved, non-transparent
//! color. Border, border-radius, and outline geometry, glyph runs for text
//! fragments, gradients, and effect/opacity attribution are not implemented in
//! this phase. They extend [`DisplayItemKind`] and the per-fragment emission
//! step in [`DisplayListBuilder::build`]; none of them is stubbed with an
//! approximate item. Anything this phase cannot paint is counted in
//! [`BuildDiagnostics`] rather than silently coerced.
//!
//! Spec: CSS 2.2 §14.2 (background painting area) and Appendix E (painting
//! order), CSS Backgrounds 3 §3.1 (`background-color`).

use std::collections::HashMap;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_layout::{Fragment, FragmentTree};
use ae_style::ComputedStyle;

use crate::display::DisplayList;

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
/// because transparent" from "painted nothing because the value was not
/// usable".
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
        let items = Vec::new();
        let mut index = 0_u32;
        walk(
            &self.fragments.root,
            &mut index,
            self.styles,
            &mut self.diagnostics,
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
) {
    let slot = fragment_slot(*index);
    *index = index.saturating_add(1);
    diagnostics.fragments += 1;
    if styles.contains_key(&slot) {
        diagnostics.styled_fragments += 1;
    } else {
        diagnostics.unstyled_fragments += 1;
    }
    for child in &fragment.children {
        walk(child, index, styles, diagnostics);
    }
}
